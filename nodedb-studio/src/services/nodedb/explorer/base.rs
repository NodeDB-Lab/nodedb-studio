use async_trait::async_trait;
use nodedb_types::Value;
use nodedb_types::columnar::ColumnType;

use crate::models::array_data::{ArraySchema, SliceRequest, SliceResult};
use crate::models::collection::{Attached, Collection, Profile};
use crate::models::graph::records::{EdgePage, EdgeQuery};
use crate::models::records::{CollectionAccess, Record, RecordPage, RecordQuery};
use crate::models::schema::{
    CellFormat, CollectionSchema, ColumnSpec, FieldType, IndexDef, IndexKind, SchemaField,
    TextIndex, VectorField,
};
use crate::services::decode::{Table, decode_rows};
use crate::services::error::StudioError;
use crate::services::explorer_data::ExplorerData;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::explorer::arrays::no_array_source;
use crate::services::nodedb::sql::quoted;

/// `SHOW COLLECTIONS` reports an array with this `partition_strategy`.
pub(in crate::services::nodedb) const ARRAY_STRATEGY: &str = "array";

fn malformed(reason: String) -> StudioError {
    StudioError::MalformedRows { reason }
}

/// The profile a `__storage` value names. `None` for a value Studio has no
/// profile for.
fn profile_of_storage(storage: &str) -> Option<Profile> {
    match storage {
        "document_schemaless" => Some(Profile::Document),
        "document_strict" => Some(Profile::DocumentStrict),
        "kv" => Some(Profile::KeyValue),
        "columnar" => Some(Profile::Columnar),
        "timeseries" => Some(Profile::Timeseries),
        "spatial" => Some(Profile::Spatial),
        "vector" => Some(Profile::Vector),
        _ => None,
    }
}

/// The `__storage` row of a `DESCRIBE`. A document collection may omit it.
pub(in crate::services::nodedb) fn profile_of_describe(
    collection: &str,
    describe: &Table,
) -> Result<Profile, StudioError> {
    let rows = decode_rows(describe, &["field", "type"], |r| {
        Ok((r.field("field")?.to_string(), r.field("type")?.to_string()))
    })?;
    match rows.iter().find(|(f, _)| f == "__storage") {
        None => Ok(Profile::Document),
        Some((_, storage)) => profile_of_storage(storage).ok_or_else(|| {
            malformed(format!(
                "collection {collection} has storage `{storage}`, which Studio has no profile for"
            ))
        }),
    }
}

/// One `SHOW INDEXES` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::nodedb) struct IndexRow {
    pub name: String,
    pub kind: String,
    pub collection: String,
    pub fields: Vec<String>,
}

pub(in crate::services::nodedb) fn decode_indexes(
    table: &Table,
) -> Result<Vec<IndexRow>, StudioError> {
    decode_rows(
        table,
        &["index_name", "type", "collection", "fields"],
        |r| {
            Ok(IndexRow {
                name: r.field("index_name")?.to_string(),
                kind: r.field("type")?.to_string(),
                collection: r.field("collection")?.to_string(),
                // btree fields read `$.name`: the document path, not the field.
                fields: r
                    .field("fields")?
                    .split(',')
                    .map(|f| f.trim().trim_start_matches("$.").to_string())
                    .filter(|f| !f.is_empty())
                    .collect(),
            })
        },
    )
}

/// The capabilities a collection's indexes attach.
pub(in crate::services::nodedb) fn attached_of(
    indexes: &[IndexRow],
    collection: &str,
) -> Vec<Attached> {
    let has = |kind: &str| {
        indexes
            .iter()
            .any(|i| i.collection == collection && i.kind == kind)
    };
    // Graph stays out: the server has no catalog statement that says a
    // collection carries edges (`GRAPH` statements name a collection, nothing lists them).
    [
        ("fulltext", Attached::FullText),
        ("vector", Attached::Vector),
    ]
    .into_iter()
    .filter(|(kind, _)| has(kind))
    .map(|(_, a)| a)
    .collect()
}

/// The declared type of a `DESCRIBE` type string such as `TEXT NOT NULL`,
/// `VECTOR(3)` or `TIMESTAMP TIME_KEY`, resolved by the server's own parser
/// (`ColumnType::from_declared_type`), so every spelling the server accepts
/// maps. A type with no Studio counterpart reads as `Json` (any value). The
/// server reports no geometry SRID, so it reads as `None`.
pub(in crate::services::nodedb) fn parse_type(raw: &str) -> FieldType {
    let Some(ty) = ColumnType::from_declared_type(raw) else {
        return FieldType::Json;
    };
    match ty {
        // The server stores every string unbounded: the length is the
        // declared one, read back from the text.
        ColumnType::String => FieldType::String {
            max: raw
                .trim_start()
                .to_ascii_uppercase()
                .strip_prefix("VARCHAR(")
                .and_then(|rest| rest.split_once(')'))
                .and_then(|(n, _)| n.trim().parse().ok()),
        },
        ColumnType::Int64 => FieldType::Int64,
        ColumnType::Float64 => FieldType::Float64,
        ColumnType::Decimal(Some(typmod)) => FieldType::Decimal {
            precision: Some(typmod.precision()),
            scale: Some(typmod.scale()),
        },
        // Checked live on 0.7.0: a bare DECIMAL or NUMERIC stores `3.14159`
        // as given, so it has no limit for the editor to enforce.
        ColumnType::Decimal(None) => FieldType::Decimal {
            precision: None,
            scale: None,
        },
        ColumnType::Bool => FieldType::Bool,
        ColumnType::Timestamp | ColumnType::Timestamptz | ColumnType::SystemTimestamp => {
            FieldType::Timestamp
        }
        ColumnType::Uuid => FieldType::Uuid,
        ColumnType::Ulid | ColumnType::Regex => FieldType::String { max: None },
        ColumnType::Array | ColumnType::Set => FieldType::Array,
        ColumnType::Bytes => FieldType::Bytes,
        ColumnType::Vector(dimensions) => FieldType::Vector { dimensions },
        ColumnType::Geometry => FieldType::Geometry { srid: None },
        ColumnType::Json
        | ColumnType::SparseVector
        | ColumnType::Duration
        | ColumnType::Range
        | ColumnType::Record => FieldType::Json,
        // ColumnType is foreign and non-exhaustive: the arm is required.
        _ => FieldType::Json,
    }
}

fn cell_format(ty: FieldType, is_id: bool) -> CellFormat {
    if is_id {
        return CellFormat::Id;
    }
    match ty {
        FieldType::Int64 | FieldType::Float64 | FieldType::Decimal { .. } => CellFormat::Number,
        FieldType::Timestamp | FieldType::Datetime => CellFormat::Timestamp,
        FieldType::Geometry { .. } => CellFormat::Geometry,
        FieldType::Vector { .. } => CellFormat::Embedding,
        FieldType::Bytes => CellFormat::Bytes,
        FieldType::Object | FieldType::Array | FieldType::Json => CellFormat::Preview,
        FieldType::String { .. } | FieldType::Bool | FieldType::Uuid => CellFormat::Text,
    }
}

pub(in crate::services::nodedb) fn index_kind(kind: &str) -> IndexKind {
    match kind {
        "vector" => IndexKind::Vector,
        "fulltext" => IndexKind::FullText,
        "spatial" => IndexKind::Spatial,
        // btree, sparse, sorted
        _ => IndexKind::Secondary,
    }
}

/// Build the schema from a `DESCRIBE` and the `SHOW INDEXES ON` of the same
/// collection.
///
/// The server does not report: references, the default sort, a page size,
/// the graph binding, the analyzer of a full-text field, index build state or
/// coverage, a vector's model, revision and normalization, or a geometry's
/// SRID. Each reads as its empty value, and build state and SRID as `None`.
pub(in crate::services::nodedb) fn schema_of(
    collection: &str,
    profile: Profile,
    describe: &Table,
    indexes: &[IndexRow],
) -> Result<CollectionSchema, StudioError> {
    let rows = decode_rows(
        describe,
        &["field", "type", "nullable", "primary_key"],
        |r| {
            Ok((
                r.field("field")?.to_string(),
                r.field("type")?.to_string(),
                r.field("nullable")? == "true",
                r.field("primary_key")? == "true",
            ))
        },
    )?;
    // A schemaless collection declares no fields. It reports `id`, then each
    // field that inserts wrote, as `any`, or `document` when it is empty.
    let declared = profile != Profile::Document;
    let synthetic_id = matches!(profile, Profile::KeyValue | Profile::Timeseries);
    let mut schema = CollectionSchema::new(collection);
    let mut seen: Vec<&String> = Vec::new();
    for (name, raw, nullable, pk) in &rows {
        if name.starts_with("__") || !declared {
            if *pk {
                schema.id_field = Some(name.clone());
            } else if raw == "any" {
                seen.push(name);
            }
            continue;
        }
        // KV and timeseries list a non-key `id` the server derives.
        if synthetic_id && name == "id" && !pk {
            continue;
        }
        if *pk {
            schema.id_field = Some(name.clone());
        }
        schema.fields.push(SchemaField {
            name: name.clone(),
            ty: parse_type(raw),
            // The server fills a field that has a default.
            required: !nullable && !raw.split_whitespace().any(|w| w == "DEFAULT"),
            reference: None,
            time_key: raw.split_whitespace().any(|w| w == "TIME_KEY"),
        });
    }
    schema.typed_headers = declared;
    schema.columns = if declared {
        schema
            .fields
            .iter()
            .map(|f| ColumnSpec {
                header: f.name.clone(),
                field: f.name.clone(),
                format: cell_format(f.ty, schema.id_field.as_deref() == Some(&f.name)),
            })
            .collect()
    } else {
        schema
            .id_field
            .iter()
            .map(|id| ColumnSpec {
                header: id.clone(),
                field: id.clone(),
                format: CellFormat::Id,
            })
            .chain(seen.iter().map(|name| ColumnSpec {
                header: name.to_string(),
                field: name.to_string(),
                format: CellFormat::Preview,
            }))
            .collect()
    };
    schema.filter_fields = schema
        .fields
        .iter()
        .filter(|f| !matches!(f.ty, FieldType::Vector { .. } | FieldType::Geometry { .. }))
        .map(|f| f.name.clone())
        .collect();
    if let Some(id) = &schema.id_field
        && declared
    {
        schema.indexes.push(IndexDef {
            name: "primary".to_string(),
            kind: IndexKind::Primary,
            fields: vec![id.clone()],
            ready: None,
        });
    }
    let mine: Vec<&IndexRow> = indexes
        .iter()
        .filter(|i| i.collection == collection)
        .collect();
    // The server lists an index once it exists. It has a building state but
    // `SHOW INDEXES` does not report it.
    schema.indexes.extend(mine.iter().map(|i| IndexDef {
        name: i.name.clone(),
        kind: index_kind(&i.kind),
        fields: i.fields.clone(),
        ready: None,
    }));
    schema.text_index = mine
        .iter()
        .find(|i| i.kind == "fulltext")
        .map(|i| TextIndex {
            name: i.name.clone(),
            fields: i
                .fields
                .iter()
                .map(|f| (f.clone(), String::new()))
                .collect(),
            ready: None,
            coverage_percent: None,
        });
    schema.vector = mine.iter().find(|i| i.kind == "vector").and_then(|i| {
        let field = i.fields.first()?;
        match schema.field(field)?.ty {
            FieldType::Vector { dimensions } => Some(VectorField {
                field: field.clone(),
                dimensions,
                model: String::new(),
                model_revision: 0,
                normalized: false,
                index: i.name.clone(),
            }),
            _ => None,
        }
    });
    Ok(schema)
}

#[async_trait(?Send)]
impl ExplorerData for NodeDbConnectionService {
    async fn catalog(&self) -> Result<Vec<Collection>, StudioError> {
        let listed = self.table("SHOW COLLECTIONS").await?;
        let names = decode_rows(&listed, &["name", "partition_strategy"], |r| {
            Ok((
                r.field("name")?.to_string(),
                r.field("partition_strategy")? == ARRAY_STRATEGY,
            ))
        })?;
        let indexes = decode_indexes(&self.table("SHOW INDEXES").await?)?;
        let mut out = Vec::with_capacity(names.len());
        // ponytail: one DESCRIBE per collection, because only DESCRIBE names the
        // storage engine. Add a batched source if the server grows one.
        for (name, is_array) in names {
            // An array has no DESCRIBE (42P01) and no index.
            let profile = if is_array {
                Profile::Array
            } else {
                profile_of_describe(
                    &name,
                    &self
                        .table(&format!("DESCRIBE {}", quoted(&name, "collection")?))
                        .await?,
                )?
            };
            out.push(Collection {
                attached: attached_of(&indexes, &name),
                name,
                profile,
                description: String::new(),
                // SHOW STORAGE FOR reports row_count only after ANALYZE and
                // answers 0 before: not a count, so none.
                rows: None,
            });
        }
        Ok(out)
    }
    async fn collection_schema(&self, collection: &str) -> Result<CollectionSchema, StudioError> {
        // An unknown collection fails here with the server's not-found error.
        // `SHOW INDEXES ON` would answer an empty list instead.
        // Quoted, a name the catalog listed reads as written. Writes keep
        // to bare names: see `meta`.
        let name = quoted(collection, "collection")?;
        let describe = self.table(&format!("DESCRIBE {name}")).await?;
        let profile = profile_of_describe(collection, &describe)?;
        let indexes = decode_indexes(&self.table(&format!("SHOW INDEXES ON {name}")).await?)?;
        schema_of(collection, profile, &describe, &indexes)
    }
    async fn collection_access(&self, collection: &str) -> Result<CollectionAccess, StudioError> {
        self.access_of(collection).await
    }
    async fn records(
        &self,
        collection: &str,
        query: &RecordQuery,
    ) -> Result<RecordPage, StudioError> {
        self.read_records(collection, query).await
    }
    async fn record(&self, collection: &str, id: &str) -> Result<Record, StudioError> {
        self.read_record(collection, id).await
    }
    async fn insert_record(
        &self,
        collection: &str,
        id: Option<&str>,
        value: Value,
    ) -> Result<Record, StudioError> {
        self.limited(self.write_record(collection, id, value)).await
    }
    async fn update_record(
        &self,
        collection: &str,
        id: &str,
        expected_revision: u64,
        value: Value,
    ) -> Result<Record, StudioError> {
        self.limited(self.replace_record(collection, id, expected_revision, value))
            .await
    }
    async fn delete_record(
        &self,
        collection: &str,
        id: &str,
        expected_revision: u64,
    ) -> Result<(), StudioError> {
        self.limited(self.remove_record(collection, id, expected_revision))
            .await
    }
    async fn edges(&self, graph: &str, query: &EdgeQuery) -> Result<EdgePage, StudioError> {
        self.read_edges(graph, query).await
    }
    async fn delete_edge(&self, graph: &str, id: &str) -> Result<(), StudioError> {
        self.limited(self.remove_edge(graph, id)).await
    }
    async fn array_schema(&self, array: &str) -> Result<ArraySchema, StudioError> {
        Err(no_array_source(array))
    }
    async fn array_slice(
        &self,
        array: &str,
        _request: &SliceRequest,
    ) -> Result<SliceResult, StudioError> {
        Err(no_array_source(array))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every Explorer write ends at its limit, with its outcome unknown.
    #[tokio::test]
    async fn every_explorer_write_ends_at_its_limit() {
        let (_server, svc) = crate::services::nodedb::service::silent();
        let v = || Value::Object(Default::default());
        let answers = [
            svc.insert_record("t", None, v()).await.map(|_| ()),
            svc.update_record("t", "a", 1, v()).await.map(|_| ()),
            svc.delete_record("t", "a", 1).await,
            svc.delete_edge("g", "e").await,
        ];
        for answer in answers {
            assert!(
                matches!(&answer, Err(e) if e.to_string().contains("can have run")),
                "{answer:?}"
            );
        }
        assert_eq!(svc.writes.get(), 0);
    }

    fn table(cols: &[&str], rows: &[&[&str]]) -> Table {
        Table {
            columns: cols.iter().map(|s| s.to_string()).collect(),
            rows: rows
                .iter()
                .map(|r| r.iter().map(|s| s.to_string()).collect())
                .collect(),
        }
    }

    const DESCRIBE: &[&str] = &["field", "type", "nullable", "primary_key"];
    const INDEXES: &[&str] = &["index_name", "type", "collection", "fields", "owner"];

    fn idx(name: &str, kind: &str, coll: &str, fields: &str) -> IndexRow {
        IndexRow {
            name: name.into(),
            kind: kind.into(),
            collection: coll.into(),
            fields: vec![fields.into()],
        }
    }

    #[test]
    fn types_parse_with_parameters_and_modifiers() {
        assert_eq!(parse_type("TEXT NOT NULL"), FieldType::String { max: None });
        assert_eq!(
            parse_type("VARCHAR(12)"),
            FieldType::String { max: Some(12) }
        );
        assert_eq!(parse_type("BIGINT"), FieldType::Int64);
        assert_eq!(
            parse_type("DECIMAL(10,2)"),
            FieldType::Decimal {
                precision: Some(10),
                scale: Some(2)
            }
        );
        assert_eq!(parse_type("VECTOR(3)"), FieldType::Vector { dimensions: 3 });
        assert_eq!(parse_type("TIMESTAMP TIME_KEY"), FieldType::Timestamp);
        assert_eq!(
            parse_type("GEOMETRY SPATIAL_INDEX"),
            FieldType::Geometry { srid: None },
            "the server reports no SRID"
        );
        assert_eq!(parse_type("SOMETHING_NEW"), FieldType::Json);
    }

    #[test]
    fn every_type_the_server_declares_maps() {
        use nodedb_types::columnar::{DECLARED_FLOAT_KEYWORDS, DECLARED_INT_KEYWORDS};
        for k in DECLARED_INT_KEYWORDS {
            assert_eq!(
                parse_type(&format!("{k} NOT NULL")),
                FieldType::Int64,
                "{k}"
            );
        }
        for k in DECLARED_FLOAT_KEYWORDS {
            assert_eq!(parse_type(k), FieldType::Float64, "{k}");
        }
        for (raw, ty) in [
            ("INT2 PRIMARY KEY", FieldType::Int64),
            ("SYSTEM_TIMESTAMP", FieldType::Timestamp),
            ("TIMESTAMPTZ", FieldType::Timestamp),
            ("JSONB", FieldType::Json),
            ("ULID", FieldType::String { max: None }),
            ("UUID", FieldType::Uuid),
            ("BYTEA", FieldType::Bytes),
            ("varchar(8)", FieldType::String { max: Some(8) }),
            (
                "NUMERIC(6, 3)",
                FieldType::Decimal {
                    precision: Some(6),
                    scale: Some(3),
                },
            ),
            // `DESCRIBE` prints a bare DECIMAL or NUMERIC as written (live,
            // 0.7.0): no limit.
            (
                "DECIMAL",
                FieldType::Decimal {
                    precision: None,
                    scale: None,
                },
            ),
            (
                "NUMERIC NOT NULL",
                FieldType::Decimal {
                    precision: None,
                    scale: None,
                },
            ),
        ] {
            assert_eq!(parse_type(raw), ty, "{raw}");
        }
    }

    #[test]
    fn storage_names_the_profile() {
        let d = table(DESCRIBE, &[&["__storage", "kv", "false", "false"]]);
        assert_eq!(profile_of_describe("c", &d).ok(), Some(Profile::KeyValue));
        let none = table(DESCRIBE, &[&["id", "TEXT", "false", "true"]]);
        assert_eq!(
            profile_of_describe("c", &none).ok(),
            Some(Profile::Document)
        );
        let vector = table(DESCRIBE, &[&["__storage", "vector", "false", "false"]]);
        assert_eq!(
            profile_of_describe("c", &vector).ok(),
            Some(Profile::Vector)
        );
        let unknown = table(DESCRIBE, &[&["__storage", "new_engine", "false", "false"]]);
        assert!(profile_of_describe("c", &unknown).is_err());
    }

    #[test]
    fn setting_fallback_is_an_error() {
        let t = table(&["setting"], &[&[""]]);
        assert!(matches!(
            profile_of_describe("c", &t),
            Err(StudioError::UnexpectedColumns { .. })
        ));
        assert!(matches!(
            decode_indexes(&t),
            Err(StudioError::UnexpectedColumns { .. })
        ));
    }

    #[test]
    fn strict_schema_carries_fields_and_indexes() {
        let d = table(
            DESCRIBE,
            &[
                &["id", "TEXT PRIMARY KEY", "false", "true"],
                &["body", "TEXT", "true", "false"],
                &["emb", "VECTOR(3)", "true", "false"],
                &["__storage", "document_strict", "false", "false"],
            ],
        );
        let ix = [
            idx("v", "vector", "c", "emb"),
            idx("f", "fulltext", "c", "body"),
            idx("other", "btree", "elsewhere", "x"),
        ];
        let s = schema_of("c", Profile::DocumentStrict, &d, &ix).expect("schema");
        assert_eq!(s.id_field.as_deref(), Some("id"));
        assert_eq!(s.fields.len(), 3);
        assert!(s.fields[0].required && !s.fields[1].required);
        assert_eq!(s.columns[0].format, CellFormat::Id);
        assert_eq!(s.filter_fields, ["id", "body"]);
        assert_eq!(s.indexes.len(), 3, "primary plus the two of `c`");
        assert_eq!(s.vector.as_ref().map(|v| v.dimensions), Some(3));
        assert_eq!(s.text_index.as_ref().map(|t| t.name.as_str()), Some("f"));
        assert!(
            s.indexes.iter().all(|i| i.ready.is_none())
                && s.text_index.as_ref().is_some_and(|t| t.ready.is_none()),
            "the server reports no build state"
        );
    }

    #[test]
    fn schemaless_declares_no_fields_and_ts_marks_its_time_key() {
        let d = table(
            DESCRIBE,
            &[
                &["id", "TEXT", "false", "true"],
                &["document", "JSON", "true", "false"],
                &["__storage", "document_schemaless", "false", "false"],
            ],
        );
        let s = schema_of("c", Profile::Document, &d, &[]).expect("schema");
        assert!(s.fields.is_empty() && !s.typed_headers);
        assert_eq!(s.columns.len(), 1);

        let d = table(
            DESCRIBE,
            &[
                &["id", "TEXT", "false", "true"],
                &["city", "any", "true", "false"],
                &["__storage", "document_schemaless", "false", "false"],
            ],
        );
        let s = schema_of("c", Profile::Document, &d, &[]).expect("schema");
        assert!(s.fields.is_empty());
        let shown: Vec<&str> = s.columns.iter().map(|c| c.field.as_str()).collect();
        assert_eq!(shown, ["id", "city"]);

        let d = table(
            DESCRIBE,
            &[
                &[
                    "id",
                    "TEXT PRIMARY KEY DEFAULT gen_uuid_v7()",
                    "false",
                    "true",
                ],
                &["n", "INT NOT NULL DEFAULT 5", "false", "false"],
                &["m", "INT NOT NULL", "false", "false"],
                &["__storage", "document_strict", "false", "false"],
            ],
        );
        let s = schema_of("c", Profile::DocumentStrict, &d, &[]).expect("schema");
        let asked: Vec<bool> = s.fields.iter().map(|f| f.required).collect();
        assert_eq!(asked, [false, false, true], "a default is not asked for");

        let t = table(
            DESCRIBE,
            &[
                &["id", "TEXT", "false", "false"],
                &["ts", "TIMESTAMP TIME_KEY", "true", "false"],
                &["cpu", "FLOAT", "true", "false"],
                &["__storage", "timeseries", "false", "false"],
            ],
        );
        let s = schema_of("c", Profile::Timeseries, &t, &[]).expect("schema");
        assert_eq!(s.time_key().map(|f| f.name.as_str()), Some("ts"));
        assert!(s.field("id").is_none(), "the derived id is not a field");
    }

    #[test]
    fn attached_reads_index_types_per_collection() {
        let ix = [idx("v", "vector", "a", "e"), idx("f", "fulltext", "b", "t")];
        assert_eq!(attached_of(&ix, "a"), [Attached::Vector]);
        assert_eq!(attached_of(&ix, "b"), [Attached::FullText]);
        assert!(attached_of(&ix, "c").is_empty());
    }

    #[test]
    fn index_fields_drop_the_document_path_prefix() {
        let t = table(INDEXES, &[&["i", "btree", "c", "$.name", "o"]]);
        assert_eq!(decode_indexes(&t).expect("rows")[0].fields, ["name"]);
    }

    #[tokio::test]
    async fn a_name_outside_the_identifier_set_is_refused_before_the_server() {
        let svc = NodeDbConnectionService::default();
        // Any other name goes quoted, where it cannot leave its quotes.
        for bad in ["", "a\"; DROP", "a\nb"] {
            assert!(
                matches!(
                    svc.collection_schema(bad).await,
                    Err(StudioError::Refused { .. })
                ),
                "{bad:?}"
            );
        }
    }

    /// Idempotent: a collection that exists already makes the DDL error, which is fine.
    async fn seed(svc: &NodeDbConnectionService) {
        let c = svc.client(None).expect("client");
        for sql in [
            "CREATE COLLECTION studio_probe_doc",
            "CREATE COLLECTION studio_probe_strict (id TEXT PRIMARY KEY, name TEXT NOT NULL, qty BIGINT) WITH (engine='document_strict')",
            "CREATE COLLECTION studio_probe_kv (key TEXT PRIMARY KEY, value TEXT) WITH (engine='kv')",
            "CREATE COLLECTION studio_probe_col (id BIGINT, name TEXT) WITH (engine='columnar')",
            "CREATE COLLECTION studio_probe_ts (ts TIMESTAMP TIME_KEY, cpu FLOAT) WITH (engine='timeseries')",
            "CREATE COLLECTION studio_probe_sp (id BIGINT, geom GEOMETRY SPATIAL_INDEX) WITH (engine='spatial')",
            "CREATE COLLECTION studio_probe_vec (id TEXT PRIMARY KEY, body TEXT, emb VECTOR(3)) WITH (engine='document_strict')",
            "CREATE VECTOR INDEX studio_probe_vidx ON studio_probe_vec (emb) METRIC cosine DIM 3",
            "CREATE SEARCH INDEX studio_probe_fidx ON studio_probe_vec FIELDS body",
            "CREATE ARRAY studio_probe_arr DIMS (x INT64 [0..100]) ATTRS (a FLOAT64) TILE_EXTENTS (10)",
        ] {
            let _ = c.query(sql).await;
        }
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_catalog_has_each_profile() {
        let svc = crate::services::nodedb::service::live().await;
        seed(&svc).await;
        let all = svc.catalog().await.expect("catalog reads");
        let of = |n: &str| {
            all.iter()
                .find(|c| c.name == n)
                .unwrap_or_else(|| panic!("{n} listed"))
        };
        for (name, profile) in [
            ("studio_probe_doc", Profile::Document),
            ("studio_probe_strict", Profile::DocumentStrict),
            ("studio_probe_kv", Profile::KeyValue),
            ("studio_probe_col", Profile::Columnar),
            ("studio_probe_ts", Profile::Timeseries),
            ("studio_probe_sp", Profile::Spatial),
            ("studio_probe_arr", Profile::Array),
        ] {
            assert_eq!(of(name).profile, profile, "{name}");
            assert_eq!(of(name).rows, None, "{name} reports no cheap count");
        }
        assert_eq!(
            of("studio_probe_vec").attached,
            [Attached::FullText, Attached::Vector]
        );
        assert!(of("studio_probe_doc").attached.is_empty());
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_vector_storage_reads_as_the_vector_profile() {
        let svc = crate::services::nodedb::service::live().await;
        svc.client(None)
            .expect("a session")
            .query(
                "CREATE COLLECTION IF NOT EXISTS studio_probe_vprim \
                 (id TEXT PRIMARY KEY, emb VECTOR(3)) \
                 WITH (engine='vector', vector_field='emb', dim=3)",
            )
            .await
            .expect("the vector collection creates");
        let all = svc.catalog().await.expect("catalog reads");
        let found = all.iter().find(|c| c.name == "studio_probe_vprim");
        assert_eq!(found.map(|c| c.profile), Some(Profile::Vector));
        let schema = svc
            .collection_schema("studio_probe_vprim")
            .await
            .expect("schema reads");
        assert_eq!(
            schema.field("emb").map(|f| f.ty),
            Some(FieldType::Vector { dimensions: 3 })
        );
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_schema_maps_describe_and_indexes() {
        let svc = crate::services::nodedb::service::live().await;
        seed(&svc).await;
        let s = svc
            .collection_schema("studio_probe_vec")
            .await
            .expect("schema");
        assert_eq!(s.id_field.as_deref(), Some("id"));
        assert_eq!(
            s.field("emb").map(|f| f.ty),
            Some(FieldType::Vector { dimensions: 3 })
        );
        assert_eq!(
            s.vector.as_ref().map(|v| v.index.as_str()),
            Some("studio_probe_vidx")
        );
        assert_eq!(
            s.text_index.as_ref().map(|t| t.name.as_str()),
            Some("studio_probe_fidx")
        );

        let strict = svc
            .collection_schema("studio_probe_strict")
            .await
            .expect("schema");
        assert!(strict.field("name").is_some_and(|f| f.required));
        assert!(
            strict
                .field("qty")
                .is_some_and(|f| !f.required && f.ty == FieldType::Int64)
        );

        let ts = svc
            .collection_schema("studio_probe_ts")
            .await
            .expect("schema");
        assert_eq!(ts.time_key().map(|f| f.name.as_str()), Some("ts"));
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_unknown_collection_is_not_found() {
        let svc = crate::services::nodedb::service::live().await;
        assert!(matches!(
            svc.collection_schema("studio_probe_no_such").await,
            Err(StudioError::NotFound(_))
        ));
    }
}
