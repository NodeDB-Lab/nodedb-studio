//! The catalog the Designer draws.
//!
//! NodeDB 0.7.0, checked live over native:
//! - `DESCRIBE` echoes each column as it was declared. A flexible
//!   collection with no column lists `id TEXT` and `document JSON`.
//! - `SHOW TYPEGUARD ON c` lists the fields a typeguard enforces.
//! - `SHOW INDEXES` lists a unique index as `btree`, like any other, and a
//!   vector index without its metric and dimension.
//! - A superuser's `SHOW COLLECTIONS` holds the collections of every
//!   tenant, and NodeDB lets an array and a collection share a name.
//! - It lists a materialized view too, and `DESCRIBE` calls it schemaless.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::models::collection::{Collection, Profile};
use crate::models::designer::change::PendingChange;
use crate::models::designer::{
    DesignCollection, DesignField, DesignIndex, DesignSchema, FieldsHeading, ObjectState,
};
use crate::models::schema::FieldType;
use crate::services::decode::{Table, decode_rows};
use crate::services::error::StudioError;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::designer::base::DesignKey;
use crate::services::nodedb::explorer::records::{table, view_names};
use crate::services::nodedb::explorer::{
    ARRAY_STRATEGY, IndexRow, attached_of, decode_indexes, index_kind, parse_type,
    profile_of_describe, schema_of,
};
use crate::services::nodedb::sql::quoted;

/// The columns `DESCRIBE` lists, one per name: a columnar collection can
/// hold a name twice (0.7.0 takes it).
fn columns(name: &str, describe: &Table) -> Result<Vec<DesignField>, StudioError> {
    // Read as a strict one, `schema_of` keeps every listed column.
    let schema = schema_of(name, Profile::DocumentStrict, describe, &[])?;
    let declared = decode_rows(describe, &["field", "type"], |r| {
        Ok((r.field("field")?.to_string(), r.field("type")?.to_string()))
    })?;
    let mut seen = HashSet::new();
    Ok(schema
        .fields
        .into_iter()
        .filter(|f| seen.insert(f.name.clone()))
        .map(|schema_field| DesignField {
            primary: schema.id_field.as_ref() == Some(&schema_field.name),
            declared: (declared.iter().find(|(name, _)| *name == schema_field.name))
                .and_then(|(_, text)| own_word(type_word(text), schema_field.ty)),
            schema: schema_field,
        })
        .collect())
}

/// The type at the start of a `DESCRIBE` text, without the column options
/// that follow it.
fn type_word(text: &str) -> &str {
    let mut depth = 0u32;
    let end = text.find(|c: char| {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && c.is_whitespace()
    });
    &text[..end.unwrap_or(text.len())]
}

/// The server's word for a type, where Studio's word for `ty` is another.
fn own_word(word: &str, ty: FieldType) -> Option<String> {
    let same = word.eq_ignore_ascii_case(&ty.ddl())
        || (word.eq_ignore_ascii_case("STRING") && ty.ddl() == "TEXT");
    (!same).then(|| word.to_string())
}

/// What a flexible collection with no declared column lists.
fn lists_no_column(fields: &[DesignField]) -> bool {
    matches!(fields, [id, document]
        if id.name() == "id" && document.name() == "document"
            && document.ty() == FieldType::Json && !document.schema.required)
}

/// The fields `SHOW TYPEGUARD ON` lists.
pub(super) fn guarded(t: &Table) -> Result<Vec<DesignField>, StudioError> {
    decode_rows(t, &["field", "type", "required"], |r| {
        let word = r.field("type")?;
        // `T|NULL` is a T that can be null. REQUIRED refuses a null all the
        // same. Two types in one field have no Studio counterpart.
        let mut types = word.split('|').filter(|t| !t.eq_ignore_ascii_case("NULL"));
        let ty = match (types.next(), types.next()) {
            (Some(one), None) => parse_type(one),
            (Some(_), Some(_)) | (None, _) => FieldType::Json,
        };
        let mut f = DesignField::new(r.field("field")?, ty);
        f.schema.required = r.field("required")? == "true";
        f.declared = own_word(word, ty);
        Ok(f)
    })
}

/// One collection from its `DESCRIBE`, its typeguard, and the
/// `SHOW INDEXES` rows of the database.
pub(super) fn collection(
    name: &str,
    describe: &Table,
    mut guard: Vec<DesignField>,
    indexes: &[IndexRow],
) -> Result<DesignCollection, StudioError> {
    let profile = profile_of_describe(name, describe)?;
    let columns = columns(name, describe)?;
    let (heading, fields) = if profile != Profile::Document {
        (None, columns)
    } else if !guard.is_empty() {
        for f in &mut guard {
            f.primary =
                f.schema.required && columns.iter().any(|c| c.primary && c.name() == f.name());
        }
        (Some(FieldsHeading::Declared), guard)
    } else if lists_no_column(&columns) {
        (Some(FieldsHeading::Declared), Vec::new())
    } else {
        (None, columns)
    };
    Ok(DesignCollection {
        collection: Collection {
            name: name.to_string(),
            profile,
            attached: attached_of(indexes, name),
            description: String::new(),
            rows: None,
        },
        heading,
        fields,
        indexes: indexes
            .iter()
            .filter(|i| i.collection == name)
            .map(|i| DesignIndex {
                name: i.name.clone(),
                collection: name.to_string(),
                kind: index_kind(&i.kind),
                unique: None,
                fields: i.fields.clone(),
                vector: None,
                declared: (!matches!(i.kind.as_str(), "btree" | "fulltext" | "vector"))
                    .then(|| i.kind.clone()),
                state: ObjectState::Applied,
            })
            .collect(),
        settings: None,
        state: ObjectState::Applied,
    })
}

/// `name` as the catalog holds it now. `NotFound` when it holds none.
pub(super) async fn read_one(
    c: &NativeClient,
    name: &str,
    indexes: &[IndexRow],
) -> Result<DesignCollection, StudioError> {
    let quoted = quoted(name, "collection")?;
    let describe = table(c, &format!("DESCRIBE {quoted}")).await?;
    let guard = if profile_of_describe(name, &describe)? == Profile::Document {
        guarded(&table(c, &format!("SHOW TYPEGUARD ON {quoted}")).await?)?
    } else {
        Vec::new()
    };
    collection(name, &describe, guard, indexes)
}

/// The catalog of `database`, the one `c` is on.
pub(super) async fn read(c: &NativeClient, database: &str) -> Result<DesignSchema, StudioError> {
    let listed = table(c, "SHOW COLLECTIONS").await?;
    let names = decode_rows(&listed, &["name", "partition_strategy"], |r| {
        Ok((
            r.field("name")?.to_string(),
            r.field("partition_strategy")? == ARRAY_STRATEGY,
        ))
    })?;
    let indexes = decode_indexes(&table(c, "SHOW INDEXES").await?)?;
    let views = view_names(c).await?;
    let mut seen: HashSet<String> = views.iter().cloned().collect();
    let off_canvas = |name, profile| Collection {
        name,
        profile,
        attached: Vec::new(),
        description: String::new(),
        rows: None,
    };
    let mut schema = DesignSchema {
        database: database.to_string(),
        off_canvas: (views.into_iter())
            .map(|v| off_canvas(v, Profile::Document))
            .collect(),
        ..DesignSchema::default()
    };
    // ponytail: one DESCRIBE per collection, as the Explorer catalog reads
    // it. Use a batched source if the server grows one.
    for (name, is_array) in names {
        if is_array {
            schema.off_canvas.push(off_canvas(name, Profile::Array));
        } else if seen.insert(name.clone()) {
            match read_one(c, &name, &indexes).await {
                Ok(found) => schema.collections.push(found),
                // Dropped since the list, or a collection of another tenant.
                Err(StudioError::NotFound(_)) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(schema)
}

/// Changes when the catalog, the staged set, or whose it is does.
pub(super) fn revision(key: &DesignKey, schema: &DesignSchema, pending: &[PendingChange]) -> u64 {
    let mut h = DefaultHasher::new();
    // Debug text holds every field of both, and neither has a Hash.
    format!("{key:?}{schema:?}{pending:?}").hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::designer::ddl;
    use crate::models::schema::IndexKind;

    fn t(columns: &[&str], rows: &[&[&str]]) -> Table {
        let own = |r: &[&str]| r.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        Table {
            columns: own(columns),
            rows: rows.iter().map(|r| own(r)).collect(),
        }
    }

    const DESCRIBE: [&str; 4] = ["field", "type", "nullable", "primary_key"];
    const GUARD: [&str; 4] = ["field", "type", "required", "check"];
    const INDEXES: [&str; 5] = ["index_name", "type", "collection", "fields", "owner"];

    fn drawn(describe: &[&[&str]], guard: Vec<DesignField>) -> DesignCollection {
        let indexes = decode_indexes(&t(
            &INDEXES,
            &[
                &["ix", "btree", "a", "body", "nodedb"],
                &["ft", "fulltext", "a", "body", "nodedb"],
                &["so", "sorted", "a", "body", "nodedb"],
                &["other", "btree", "b", "body", "nodedb"],
            ],
        ))
        .expect("indexes");
        collection("a", &t(&DESCRIBE, describe), guard, &indexes).expect("drawn")
    }

    /// A strict collection as 0.7.0 describes it.
    #[test]
    fn a_collection_is_drawn_from_its_describe() {
        let c = drawn(
            &[
                &["id", "TEXT PRIMARY KEY", "false", "true"],
                &["body", "TEXT NOT NULL", "false", "false"],
                &["v", "VECTOR(3)", "true", "false"],
                &["v", "INT", "true", "false"],
                &["__storage", "document_strict", "false", "false"],
            ],
            Vec::new(),
        );
        assert_eq!((c.profile(), c.heading), (Profile::DocumentStrict, None));
        let fields: Vec<_> = c
            .fields
            .iter()
            .map(|f| (f.name(), f.ty(), f.schema.required, f.primary))
            .collect();
        let text = FieldType::String { max: None };
        assert_eq!(
            fields,
            [
                ("id", text, true, true),
                ("body", text, true, false),
                // A columnar collection can hold a name twice.
                ("v", FieldType::Vector { dimensions: 3 }, false, false),
            ]
        );
        let indexes: Vec<_> = c
            .indexes
            .iter()
            .map(|i| (i.name.as_str(), i.kind))
            .collect();
        assert_eq!(
            indexes,
            [
                ("ix", IndexKind::Secondary),
                ("ft", IndexKind::FullText),
                ("so", IndexKind::Secondary),
            ]
        );
        // SHOW INDEXES reports neither.
        assert!(
            c.indexes
                .iter()
                .all(|i| i.unique.is_none() && i.vector.is_none())
        );
    }

    #[test]
    fn a_flexible_collection_shows_what_it_declares() {
        let bare: &[&[&str]] = &[
            &["id", "TEXT", "false", "true"],
            &["document", "JSON", "true", "false"],
            &["__storage", "document_schemaless", "false", "false"],
        ];
        let c = drawn(bare, Vec::new());
        assert_eq!(c.heading, Some(FieldsHeading::Declared));
        assert!(c.fields.is_empty(), "nothing is declared");

        let guard = guarded(&t(
            &GUARD,
            &[
                &["id", "UUID", "true", ""],
                &["body", "STRING", "false", ""],
            ],
        ))
        .expect("typeguard");
        let c = drawn(bare, guard);
        assert_eq!(c.heading, Some(FieldsHeading::Declared));
        assert!(c.fields[0].primary && c.fields[0].schema.required);
        assert!(!c.fields[1].primary && !c.fields[1].schema.required);

        let c = drawn(
            &[
                &["id", "TEXT PRIMARY KEY", "false", "true"],
                &["body", "TEXT", "true", "false"],
                &["__storage", "document_schemaless", "false", "false"],
            ],
            Vec::new(),
        );
        assert_eq!((c.heading, c.fields.len()), (None, 2));
    }

    /// Each text is what 0.7.0 lists, checked live.
    #[test]
    fn the_ddl_of_a_collection_invents_nothing() {
        let strict = drawn(
            &[
                &["id", "TEXT PRIMARY KEY", "false", "true"],
                &["n", "BIGINT DEFAULT 7", "true", "false"],
                &["p", "DECIMAL(10, 2) NOT NULL", "false", "false"],
                &["d", "DURATION", "true", "false"],
                &["__storage", "document_strict", "false", "false"],
            ],
            Vec::new(),
        );
        let lines = ddl::describe(&strict);
        assert!(lines[0].starts_with("-- Not shown: column defaults"));
        let text = lines.join("\n");
        assert!(
            text.contains(
                "CREATE COLLECTION a (\n  id TEXT PRIMARY KEY,\n  n BIGINT,\n  p DECIMAL(10, 2) NOT NULL\n)"
            ),
            "{text}"
        );
        assert!(text.contains("\n-- Field d is DURATION."), "{text}");
        assert_eq!(text.matches("CREATE INDEX").count(), 1, "{text}");
        assert!(text.contains("\n-- Index so on body is sorted."), "{text}");

        let guard = guarded(&t(
            &GUARD,
            &[
                &["id", "STRING", "true", ""],
                &["body", "STRING|NULL", "false", ""],
                &["tags", "ARRAY<STRING>", "false", ""],
                &["age", "INT|STRING", "false", "age > 0"],
            ],
        ))
        .expect("typeguard");
        // A nullable string takes a full-text index.
        assert_eq!(guard[1].ty(), FieldType::String { max: None });
        let bare: &[&[&str]] = &[
            &["id", "TEXT", "false", "true"],
            &["document", "JSON", "true", "false"],
            &["__storage", "document_schemaless", "false", "false"],
        ];
        let text = ddl::describe(&drawn(bare, guard)).join("\n");
        assert!(
            text.contains("CREATE TYPEGUARD ON a (\n  id STRING REQUIRED,\n  body STRING|NULL\n)"),
            "{text}"
        );
        for said in [
            "-- Field tags is ARRAY<STRING>.",
            "-- Field age is INT|STRING.",
        ] {
            assert!(text.contains(said), "{text}");
        }
        assert!(!text.contains("JSON"), "{text}");
    }

    #[test]
    fn a_decoder_names_the_columns_it_reads() {
        assert!(matches!(
            guarded(&t(&["setting"], &[&["x"]])),
            Err(StudioError::UnexpectedColumns { .. })
        ));
        assert!(guarded(&t(&GUARD, &[])).expect("no typeguard").is_empty());
    }
}
