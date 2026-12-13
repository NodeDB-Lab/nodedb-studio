//! What Search reads from the catalog: the collections a keyword search
//! can use, and their full-text indexes.
//!
//! NodeDB 0.7.0, checked live over native:
//! - `text_match` needs a full-text index on the field. Without one the
//!   server answers `UndefinedColumn` and names `CREATE SEARCH INDEX`. A
//!   collection without one is listed, so the screen can offer to create
//!   it, never an empty result.
//! - A document (strict or schemaless), columnar or key-value collection
//!   takes a full-text index. Timeseries and arrays refuse one (`0A000`).
//! - `SHOW INDEXES` reports `index_name, type, collection, fields, owner`.
//!   It reports no state, analyzer, count or defining statement: those
//!   read Not reported.
//! - `SHOW INDEXES` keeps listing an index created on a collection that
//!   does not exist, so collections come from `SHOW COLLECTIONS` only.

use crate::models::collection::Profile;
use crate::models::schema::FieldType;
use crate::models::search::index::{Definition, IndexKind, IndexOverview, Observed, SearchIndex};
use crate::models::search::{SearchCollection, SearchSetup, SearchText};
use crate::services::decode::decode_rows;
use crate::services::error::StudioError;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::explorer::records::{meta, table};
use crate::services::nodedb::explorer::sql::Meta;
use crate::services::nodedb::explorer::{IndexRow, decode_indexes, profile_of_describe, schema_of};
use crate::services::nodedb::sql::quoted;

/// `SHOW INDEXES` names a full-text index this way.
const FULLTEXT: &str = "fulltext";

/// `SHOW COLLECTIONS` reports an array with this `partition_strategy`.
const ARRAY_STRATEGY: &str = "array";

pub(super) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

/// Whether the engine takes a full-text index (see the module comment).
fn takes_index(profile: Profile) -> bool {
    match profile {
        Profile::Document | Profile::DocumentStrict | Profile::Columnar | Profile::KeyValue => true,
        Profile::Timeseries | Profile::Spatial | Profile::Vector | Profile::Array => false,
    }
}

/// The full-text indexes `rows` list on `collection`, in listed order.
fn fulltext_of<'a>(rows: &'a [IndexRow], collection: &str) -> Vec<&'a IndexRow> {
    rows.iter()
        .filter(|r| r.collection == collection && r.kind == FULLTEXT)
        .collect()
}

/// What Search offers on one collection, or `None` when it cannot take a
/// full-text index and has none.
pub(super) fn collection_of(meta: &Meta, rows: &[IndexRow]) -> Option<SearchCollection> {
    let mine = fulltext_of(rows, &meta.collection);
    if !takes_index(meta.profile) && mine.is_empty() {
        return None;
    }
    // ponytail: every engine listed here has a key (a columnar collection
    // without one gets `id`, checked live). One without is left out.
    let id_field = meta.schema.id_field.clone()?;
    let mut fields: Vec<String> = Vec::new();
    for f in mine.iter().flat_map(|i| &i.fields) {
        if !fields.contains(f) {
            fields.push(f.clone());
        }
    }
    let text = mine.first().map(|first| SearchText {
        index: first.name.clone(),
        fields,
        analyzer: None,
        binding_revision: None,
    });
    Some(SearchCollection {
        name: meta.collection.clone(),
        text,
        vector: None,
        filter_fields: meta.schema.filter_fields.clone(),
        // The key is left out: the first entry is the one offered.
        text_columns: meta
            .schema
            .fields
            .iter()
            .filter(|f| matches!(f.ty, FieldType::String { .. }) && f.name != id_field)
            .map(|f| f.name.clone())
            .collect(),
        id_field,
    })
}

/// The full-text indexes of `collection`, as `rows` list them.
pub(super) fn overview_of(collection: &str, rows: &[IndexRow], observed_at: i64) -> IndexOverview {
    IndexOverview {
        collection: collection.to_string(),
        indexes: fulltext_of(rows, collection)
            .into_iter()
            .map(|r| SearchIndex {
                name: r.name.clone(),
                collection: collection.to_string(),
                kind: IndexKind::FullText,
                fields: r.fields.clone(),
                state: Observed::NotReported,
                definition: Definition::FullText {
                    analyzer: None,
                    binding_revision: None,
                },
                ddl: None,
                observed_at,
                indexed_documents: Observed::NotReported,
                eligible_documents: Observed::NotReported,
            })
            .collect(),
    }
}

/// Every collection Search can offer, read on one client.
pub(super) async fn setup(c: &NativeClient) -> Result<SearchSetup, StudioError> {
    let listed = table(c, "SHOW COLLECTIONS").await?;
    let names = decode_rows(&listed, &["name", "partition_strategy"], |r| {
        Ok((
            r.field("name")?.to_string(),
            r.field("partition_strategy")? == ARRAY_STRATEGY,
        ))
    })?;
    let rows = decode_indexes(&table(c, "SHOW INDEXES").await?)?;
    let mut collections = Vec::new();
    // ponytail: one DESCRIBE per collection, as the Explorer catalog does:
    // only DESCRIBE names the engine and the fields.
    for (name, is_array) in names {
        // An array has no DESCRIBE and takes no full-text index.
        if is_array {
            continue;
        }
        // Quoted, a listed name reads as written. A search of a name Studio
        // cannot write bare is refused with a reason (`meta`).
        let describe = table(c, &format!("DESCRIBE {}", quoted(&name, "collection")?)).await?;
        let profile = profile_of_describe(&name, &describe)?;
        let schema = schema_of(&name, profile, &describe, &[])?;
        let m = Meta {
            collection: name,
            profile,
            schema,
        };
        collections.extend(collection_of(&m, &rows));
    }
    Ok(SearchSetup {
        collections,
        provider: None,
    })
}

/// The full-text indexes of `collection`. A missing collection is the
/// server's error, never an empty list: `SHOW INDEXES ON` answers one.
pub(super) async fn overview(
    c: &NativeClient,
    collection: &str,
) -> Result<IndexOverview, StudioError> {
    let meta = meta(c, collection).await?;
    let sql = format!("SHOW INDEXES ON {}", meta.collection);
    let rows = decode_indexes(&table(c, &sql).await?)?;
    Ok(overview_of(&meta.collection, &rows, now()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::schema::CollectionSchema;
    use crate::services::nodedb::explorer::sql::tests::field;

    fn meta(profile: Profile, fields: &[(&str, FieldType)]) -> Meta {
        let mut schema = CollectionSchema::new("art");
        schema.id_field = Some("sku".into());
        schema.fields = fields.iter().map(|(n, t)| field(n, *t)).collect();
        schema.filter_fields = fields.iter().map(|(n, _)| n.to_string()).collect();
        Meta {
            collection: "art".into(),
            profile,
            schema,
        }
    }

    fn row(name: &str, kind: &str, collection: &str, fields: &[&str]) -> IndexRow {
        IndexRow {
            name: name.into(),
            kind: kind.into(),
            collection: collection.into(),
            fields: fields.iter().map(|f| f.to_string()).collect(),
        }
    }

    const TEXT: FieldType = FieldType::String { max: None };

    /// The `type` values `show_indexes.rs` emits on 0.7.0.
    const KINDS: [&str; 6] = ["btree", "vector", "fulltext", "spatial", "sparse", "sorted"];

    #[test]
    fn only_full_text_rows_make_the_text_and_the_list() {
        let rows: Vec<IndexRow> = KINDS
            .iter()
            .map(|k| row(&format!("ix_{k}"), k, "art", &["body"]))
            .chain([
                row("ft_title", FULLTEXT, "art", &["title", "body"]),
                row("ft_other", FULLTEXT, "other", &["x"]),
            ])
            .collect();
        let m = meta(
            Profile::DocumentStrict,
            &[("sku", TEXT), ("title", TEXT), ("body", TEXT)],
        );
        let c = collection_of(&m, &rows).expect("listed");
        let text = c.text.expect("an index");
        assert_eq!(text.index, "ix_fulltext");
        assert_eq!(text.fields, ["body", "title"], "each field once, in order");
        assert_eq!((text.analyzer, text.binding_revision), (None, None));
        assert!(c.vector.is_none());
        let o = overview_of("art", &rows, 7);
        let names: Vec<&str> = o.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["ix_fulltext", "ft_title"]);
        assert!(o.indexes.iter().all(|i| i.state == Observed::NotReported
            && i.ddl.is_none()
            && i.observed_at == 7
            && i.definition
                == Definition::FullText {
                    analyzer: None,
                    binding_revision: None
                }));
    }

    #[test]
    fn a_collection_without_an_index_is_listed_with_its_text_columns() {
        let m = meta(
            Profile::Columnar,
            &[("sku", TEXT), ("body", TEXT), ("views", FieldType::Int64)],
        );
        let c = collection_of(&m, &[]).expect("listed");
        assert_eq!(c.text, None, "needs an index");
        assert_eq!(c.text_columns, ["body"], "the key is left out");
        assert_eq!(c.filter_fields, ["sku", "body", "views"]);
        assert_eq!(c.id_field, "sku");
    }

    #[test]
    fn engines_without_full_text_are_left_out_unless_one_exists() {
        for p in [
            Profile::Document,
            Profile::DocumentStrict,
            Profile::Columnar,
            Profile::KeyValue,
        ] {
            assert!(collection_of(&meta(p, &[]), &[]).is_some(), "{p:?}");
        }
        for p in [
            Profile::Timeseries,
            Profile::Spatial,
            Profile::Vector,
            Profile::Array,
        ] {
            assert!(collection_of(&meta(p, &[]), &[]).is_none(), "{p:?}");
            let rows = [row("ft", FULLTEXT, "art", &["body"])];
            assert!(collection_of(&meta(p, &[]), &rows).is_some(), "{p:?}");
        }
    }
}
