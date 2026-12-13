//! What Vector reads from the catalog: the vector fields of each
//! collection, and the status of one field's index.
//!
//! NodeDB 0.7.0, checked live over native:
//! - `SHOW INDEXES` lists an index `CREATE VECTOR INDEX` made (type
//!   `vector`, `fields` its column). It has no dimension or metric column.
//! - A `VECTOR(n)` column of a strict collection has an index of its own
//!   that `SHOW INDEXES` does not list. Its status reports the metric
//!   `cosine` while a search ranks it by squared L2: its metric reads Not
//!   reported.
//! - A columnar `VECTOR(n)` column has no index. Its status is the error
//!   `no vector index found`, and a search scans every row.
//! - An index that holds no vector yet answers the same error, so its
//!   dimension and metric read Not reported.
//! - The status is 22 `property, value` rows, plus 7 `ivf_*` rows for an
//!   IVF index (`maintenance/vector_index.rs`). It names no shard and no
//!   storage precision.

use std::collections::HashMap;
use std::str::FromStr;

use crate::models::schema::{CollectionSchema, FieldType};
use crate::models::vector::index::{
    BuildCounters, BuildState, HnswParams, IndexDefinition, IndexKind, IndexStatus, IvfState,
    Quantization, Reported, VectorCounts,
};
use crate::models::vector::{Metric, VectorSetup, VectorTarget};
use crate::services::decode::{Table, decode_rows};
use crate::services::error::StudioError;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::explorer::records::table;
use crate::services::nodedb::explorer::{IndexRow, decode_indexes, profile_of_describe, schema_of};
use crate::services::nodedb::sql::quoted;

/// `SHOW INDEXES` names a vector index this way.
const VECTOR: &str = "vector";

/// `SHOW COLLECTIONS` reports an array with this `partition_strategy`.
const ARRAY_STRATEGY: &str = "array";

fn malformed(reason: String) -> StudioError {
    StudioError::MalformedRows { reason }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

/// One `SHOW VECTOR INDEX status` answer, by property.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Status(HashMap<String, String>);

impl Status {
    pub(super) fn of(table: &Table) -> Result<Self, StudioError> {
        let rows = decode_rows(table, &["property", "value"], |r| {
            Ok((
                r.field("property")?.to_string(),
                r.field("value")?.to_string(),
            ))
        })?;
        Ok(Status(rows.into_iter().collect()))
    }

    fn text(&self, name: &str) -> Result<&str, StudioError> {
        self.0
            .get(name)
            .map(String::as_str)
            .ok_or_else(|| malformed(format!("the vector index status has no `{name}` row")))
    }

    /// The value of `name`, parsed strictly: a number, or `true`/`false`.
    fn num<T: FromStr>(&self, name: &str) -> Result<T, StudioError> {
        let text = self.text(name)?;
        text.parse().map_err(|_| {
            malformed(format!(
                "the vector index status reports `{name}` as `{text}`, which Studio cannot read"
            ))
        })
    }

    /// A size the server reports in MiB with one decimal, in bytes.
    fn bytes(&self, name: &str) -> Result<u64, StudioError> {
        let mib: f64 = self.num(name)?;
        Ok((mib * 1024.0 * 1024.0).round() as u64)
    }

    /// `None` for a name Studio does not know: the server's metric list
    /// can grow.
    fn metric(&self) -> Result<Option<Metric>, StudioError> {
        Ok(Metric::from_name(self.text("metric")?))
    }
}

/// The snapshot `s` gives of the index on `collection.field`. `index` is
/// its name, when `SHOW INDEXES` lists it.
pub(super) fn index_status(
    collection: &str,
    field: &str,
    index: Option<String>,
    s: &Status,
    snapshot_at: i64,
) -> Result<IndexStatus, StudioError> {
    let kind = IndexKind::from_name(s.text("index_type")?);
    // The server reports HNSW parameters for every index. They describe
    // only an HNSW graph.
    let hnsw = match kind {
        IndexKind::Hnsw | IndexKind::HnswPq => Some(HnswParams {
            m: s.num("hnsw_m")?,
            m0: s.num("hnsw_m0")?,
            ef_construction: s.num("hnsw_ef_construction")?,
        }),
        IndexKind::IvfPq | IndexKind::Flat | IndexKind::Other(_) => None,
    };
    // Only an IVF index has `ivf_*` rows.
    let ivf = if s.0.contains_key("ivf_trained") {
        Some(IvfState {
            trained: s.num("ivf_trained")?,
            training_threshold: s.num("ivf_training_threshold")?,
            cells: s.num("ivf_cells")?,
            nprobe: s.num("ivf_nprobe")?,
        })
    } else {
        None
    };
    let queued = s.num("builds_queued")?;
    Ok(IndexStatus {
        collection: collection.to_string(),
        field: field.to_string(),
        index,
        snapshot_at,
        coverage: None,
        counts: VectorCounts {
            live: s.num("live_count")?,
            sealed: s.num("sealed_vectors")?,
            growing: s.num("growing_vectors")?,
            tombstoned: s.num("tombstone_count")?,
            tombstone_ratio: s.num("tombstone_ratio")?,
        },
        sealed_segments: Reported::Value(s.num("sealed_segments")?),
        memory_bytes: Reported::Value(s.bytes("memory_mb")?),
        disk_bytes: Reported::Value(s.bytes("disk_mb")?),
        build: BuildState::from_counts(queued, s.num("build_in_progress")?),
        builds: BuildCounters {
            queued,
            completed: s.num("builds_completed")?,
            failed: s.num("builds_failed")?,
        },
        definition: IndexDefinition {
            kind,
            quantization: Quantization::from_name(s.text("quantization")?),
            raw_precision: Reported::Unavailable,
            hnsw,
            ivf,
            seal_threshold: s.num("seal_threshold")?,
        },
    })
}

/// The vector indexes `table` lists.
fn vector_rows(table: &Table) -> Result<Vec<IndexRow>, StudioError> {
    Ok(decode_indexes(table)?
        .into_iter()
        .filter(|r| r.kind == VECTOR)
        .collect())
}

/// The name of the listed index on `collection.field`.
fn index_on(rows: &[IndexRow], collection: &str, field: &str) -> Option<String> {
    rows.iter()
        .find(|r| r.collection == collection && r.fields.iter().any(|f| f == field))
        .map(|r| r.name.clone())
}

/// The vector fields of `collection`, each with its declared dimension:
/// declared `VECTOR(n)` columns first, then indexed fields the schema does
/// not declare. ponytail: an index made without a column names no field a
/// search can rank by, so it is left out.
fn fields_of(
    schema: &CollectionSchema,
    collection: &str,
    rows: &[IndexRow],
) -> Vec<(String, Option<u32>)> {
    let mut out: Vec<(String, Option<u32>)> = schema
        .fields
        .iter()
        .filter_map(|f| match f.ty {
            FieldType::Vector { dimensions } => Some((f.name.clone(), Some(dimensions))),
            _ => None,
        })
        .collect();
    for r in rows.iter().filter(|r| r.collection == collection) {
        for f in &r.fields {
            if !out.iter().any(|(name, _)| name == f) {
                out.push((f.clone(), None));
            }
        }
    }
    out
}

/// The target a field makes. Only a listed index's metric is shown: the
/// status of a column's own index names one the search does not use.
fn target_of(
    collection: &str,
    schema: &CollectionSchema,
    id_field: &str,
    (field, declared): (String, Option<u32>),
    index: Option<String>,
    status: Option<&Status>,
) -> Result<VectorTarget, StudioError> {
    let dimensions = match status {
        Some(s) => Some(s.num("dimensions")?),
        None => declared,
    };
    let metric = match (status, &index) {
        (Some(s), Some(_)) => s.metric()?,
        (Some(_), None) | (None, _) => None,
    };
    let population = status.map(|s| s.num("live_count")).transpose()?;
    Ok(VectorTarget {
        collection: collection.to_string(),
        field,
        index,
        id_field: id_field.to_string(),
        dimensions,
        metric,
        model: None,
        population,
        filter_fields: schema.filter_fields.clone(),
        color_fields: schema.filter_fields.clone(),
    })
}

/// The status of the index on `collection.field`, or `None` when the
/// server reports none: no index on the field, or one with no vector yet.
async fn read_status(
    c: &NativeClient,
    collection: &str,
    field: &str,
) -> Result<Option<Status>, StudioError> {
    match table(c, &status_sql(collection, field)?).await {
        Ok(t) => Status::of(&t).map(Some),
        Err(StudioError::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Each part quoted: a listed name reads as written.
fn status_sql(collection: &str, field: &str) -> Result<String, StudioError> {
    Ok(format!(
        "SHOW VECTOR INDEX status ON {}.{}",
        quoted(collection, "collection")?,
        quoted(field, "field")?
    ))
}

/// Every vector field of the session's database, read on one client.
pub(super) async fn setup(c: &NativeClient) -> Result<VectorSetup, StudioError> {
    let listed = table(c, "SHOW COLLECTIONS").await?;
    let names = decode_rows(&listed, &["name", "partition_strategy"], |r| {
        Ok((
            r.field("name")?.to_string(),
            r.field("partition_strategy")? == ARRAY_STRATEGY,
        ))
    })?;
    let rows = vector_rows(&table(c, "SHOW INDEXES").await?)?;
    let mut targets = Vec::new();
    // ponytail: one DESCRIBE per collection and one status per vector
    // field: no catalog statement lists vector columns or their metrics.
    for (name, is_array) in names {
        // An array has no DESCRIBE.
        if is_array {
            continue;
        }
        let describe = table(c, &format!("DESCRIBE {}", quoted(&name, "collection")?)).await?;
        let profile = profile_of_describe(&name, &describe)?;
        let schema = schema_of(&name, profile, &describe, &[])?;
        // ponytail: a collection without a key (timeseries) is left out:
        // Studio cannot address one of its records.
        let Some(id_field) = schema.id_field.clone() else {
            continue;
        };
        for field in fields_of(&schema, &name, &rows) {
            let status = read_status(c, &name, &field.0).await?;
            let index = index_on(&rows, &name, &field.0);
            targets.push(target_of(
                &name,
                &schema,
                &id_field,
                field,
                index,
                status.as_ref(),
            )?);
        }
    }
    Ok(VectorSetup {
        targets,
        provider: None,
    })
}

/// One snapshot of the index on `collection.field`. A field with no
/// index, or one with no vector yet, is the server's error.
pub(super) async fn status(
    c: &NativeClient,
    collection: &str,
    field: &str,
) -> Result<IndexStatus, StudioError> {
    let rows = vector_rows(&table(c, "SHOW INDEXES").await?)?;
    let index = index_on(&rows, collection, field);
    // A listed index with no vector yet has no status. Without a listed
    // index, the server's error says there is none.
    let t = match (table(c, &status_sql(collection, field)?).await, &index) {
        (Err(StudioError::NotFound(_)), Some(x)) => {
            return Err(StudioError::Refused {
                reason: format!(
                    "Index {x} holds no vector yet. NodeDB reports its status once it holds one."
                ),
            });
        }
        (t, _) => t?,
    };
    index_status(collection, field, index, &Status::of(&t)?, now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::vector::index::BuildState;
    use crate::services::nodedb::explorer::sql::tests::field;

    /// The 22 rows `handle_show_vector_index` emits on 0.7.0, in order,
    /// with values read live from an HNSW index.
    const HNSW: [(&str, &str); 22] = [
        ("dimensions", "3"),
        ("metric", "cosine"),
        ("index_type", "hnsw"),
        ("sealed_segments", "1"),
        ("building_segments", "0"),
        ("growing_vectors", "4"),
        ("sealed_vectors", "10"),
        ("live_count", "13"),
        ("tombstone_count", "1"),
        ("tombstone_ratio", "0.0714"),
        ("quantization", "sq8"),
        ("memory_mb", "1.5"),
        ("disk_mb", "0.0"),
        ("build_in_progress", "false"),
        ("builds_queued", "2"),
        ("builds_completed", "1"),
        ("builds_failed", "0"),
        ("hnsw_m", "16"),
        ("hnsw_m0", "32"),
        ("hnsw_ef_construction", "200"),
        ("seal_threshold", "65536"),
        ("mmap_segments", "0"),
    ];

    /// The rows an IVF index adds.
    const IVF: [(&str, &str); 7] = [
        ("ivf_training_threshold", "1024"),
        ("ivf_trained", "true"),
        ("ivf_trained_on", "1024"),
        ("ivf_trained_at_ms", "1797147217000"),
        ("ivf_indexed_vectors", "2000"),
        ("ivf_cells", "64"),
        ("ivf_nprobe", "8"),
    ];

    fn status(rows: &[(&str, &str)]) -> Status {
        let t = Table {
            columns: vec!["property".into(), "value".into()],
            rows: rows
                .iter()
                .map(|(p, v)| vec![p.to_string(), v.to_string()])
                .collect(),
        };
        Status::of(&t).expect("decodes")
    }

    fn with(name: &str, value: &str) -> Vec<(&'static str, String)> {
        HNSW.iter()
            .map(|(p, v)| (*p, if *p == name { value } else { v }.to_string()))
            .collect()
    }

    #[test]
    fn every_status_row_reaches_the_snapshot() {
        let s = index_status("c", "emb", Some("ix".into()), &status(&HNSW), 7).expect("status");
        assert_eq!(s.index.as_deref(), Some("ix"));
        assert_eq!(s.coverage, None, "the status names no shard");
        assert_eq!(
            s.counts,
            VectorCounts {
                live: 13,
                sealed: 10,
                growing: 4,
                tombstoned: 1,
                tombstone_ratio: 0.0714,
            }
        );
        assert_eq!(s.sealed_segments, Reported::Value(1));
        assert_eq!(s.memory_bytes, Reported::Value(1_572_864));
        assert_eq!(s.disk_bytes, Reported::Value(0));
        assert_eq!(s.build, BuildState::Queued(2));
        assert_eq!(
            s.builds,
            BuildCounters {
                queued: 2,
                completed: 1,
                failed: 0
            }
        );
        let d = &s.definition;
        assert_eq!(d.kind, IndexKind::Hnsw);
        assert_eq!(d.quantization, Quantization::Sq8);
        assert_eq!(d.raw_precision, Reported::Unavailable);
        assert_eq!(
            d.hnsw,
            Some(HnswParams {
                m: 16,
                m0: 32,
                ef_construction: 200
            })
        );
        assert_eq!((d.ivf, d.seal_threshold), (None, 65_536));
    }

    #[test]
    fn an_ivf_index_reads_its_training_and_no_hnsw_graph() {
        let mut rows = with("index_type", "ivf_pq");
        rows.extend(IVF.iter().map(|(p, v)| (*p, v.to_string())));
        let rows: Vec<(&str, &str)> = rows.iter().map(|(p, v)| (*p, v.as_str())).collect();
        let s = index_status("c", "emb", None, &status(&rows), 0).expect("status");
        assert_eq!(s.definition.kind, IndexKind::IvfPq);
        assert_eq!(s.definition.hnsw, None);
        assert_eq!(
            s.definition.ivf,
            Some(IvfState {
                trained: true,
                training_threshold: 1024,
                cells: 64,
                nprobe: 8
            })
        );
    }

    #[test]
    fn a_missing_row_or_a_loose_number_is_an_error() {
        let short: Vec<(&str, &str)> = HNSW
            .iter()
            .copied()
            .filter(|(p, _)| *p != "seal_threshold")
            .collect();
        let e = index_status("c", "emb", None, &status(&short), 0).expect_err("short");
        assert!(e.to_string().contains("`seal_threshold`"), "{e}");
        for (name, bad) in [
            ("live_count", "-1"),
            ("live_count", "1.0"),
            ("build_in_progress", "yes"),
            ("memory_mb", "n/a"),
        ] {
            let rows = with(name, bad);
            let rows: Vec<(&str, &str)> = rows.iter().map(|(p, v)| (*p, v.as_str())).collect();
            assert!(
                index_status("c", "emb", None, &status(&rows), 0).is_err(),
                "{name} = {bad}"
            );
        }
    }

    #[test]
    fn a_status_needs_its_two_columns() {
        let t = Table {
            columns: vec!["setting".into()],
            rows: vec![vec![String::new()]],
        };
        assert!(Status::of(&t).is_err());
    }

    fn schema(fields: &[(&str, FieldType)]) -> CollectionSchema {
        let mut s = CollectionSchema::new("c");
        s.id_field = Some("id".into());
        s.fields = fields.iter().map(|(n, t)| field(n, *t)).collect();
        s.filter_fields = vec!["lang".into()];
        s
    }

    fn row(name: &str, collection: &str, fields: &[&str]) -> IndexRow {
        IndexRow {
            name: name.into(),
            kind: VECTOR.into(),
            collection: collection.into(),
            fields: fields.iter().map(|f| f.to_string()).collect(),
        }
    }

    #[test]
    fn declared_columns_come_first_then_indexed_fields() {
        let s = schema(&[
            ("lang", FieldType::String { max: None }),
            ("emb", FieldType::Vector { dimensions: 3 }),
        ]);
        let rows = [
            row("a", "c", &["emb"]),
            row("b", "c", &["loose"]),
            row("n", "c", &[]),
            row("o", "other", &["x"]),
        ];
        assert_eq!(
            fields_of(&s, "c", &rows),
            [("emb".to_string(), Some(3)), ("loose".to_string(), None)]
        );
        assert_eq!(index_on(&rows, "c", "loose").as_deref(), Some("b"));
        assert_eq!(index_on(&rows, "c", "lang"), None);
    }

    #[test]
    fn only_a_listed_index_shows_its_metric() {
        let s = schema(&[]);
        let st = status(&HNSW);
        let listed = target_of(
            "c",
            &s,
            "id",
            ("emb".into(), Some(3)),
            Some("ix".into()),
            Some(&st),
        )
        .expect("target");
        assert_eq!(listed.metric, Some(Metric::Cosine));
        assert_eq!((listed.dimensions, listed.population), (Some(3), Some(13)));
        assert_eq!(listed.filter_fields, ["lang"]);
        // A column's own index: the status names cosine, the search ranks
        // by squared L2 (checked live).
        let own =
            target_of("c", &s, "id", ("emb".into(), Some(3)), None, Some(&st)).expect("target");
        assert_eq!((own.metric, own.index), (None, None));
        // No status: the declared dimension, nothing else.
        let bare = target_of("c", &s, "id", ("emb".into(), Some(3)), None, None).expect("bare");
        assert_eq!(
            (bare.dimensions, bare.metric, bare.population),
            (Some(3), None, None)
        );
        let none =
            target_of("c", &s, "id", ("emb".into(), None), Some("ix".into()), None).expect("bare");
        assert_eq!((none.dimensions, none.metric), (None, None));
    }

    #[test]
    /// The server's metric list can grow: a name Studio does not know
    /// leaves the metric unreported and the rest of the list intact.
    fn an_unknown_metric_is_not_reported() {
        let rows = with("metric", "warp");
        let rows: Vec<(&str, &str)> = rows.iter().map(|(p, v)| (*p, v.as_str())).collect();
        let t = target_of(
            "c",
            &schema(&[]),
            "id",
            ("emb".into(), None),
            Some("ix".into()),
            Some(&status(&rows)),
        )
        .expect("unknown metric");
        assert_eq!((t.metric, t.dimensions), (None, Some(3)));
    }

    #[test]
    fn the_status_statement_quotes_each_name() {
        assert_eq!(
            status_sql("My Docs", "emb").expect("quotes"),
            "SHOW VECTOR INDEX status ON \"My Docs\".\"emb\""
        );
        assert!(status_sql("a\"b", "emb").is_err());
    }
}
