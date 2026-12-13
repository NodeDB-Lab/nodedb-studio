//! The two Search writes: create a full-text index, and rebuild a
//! collection's indexes.
//!
//! NodeDB 0.7.0, checked live over native:
//! - `CREATE FULLTEXT INDEX ON c (field)` builds the index before it
//!   answers. Unnamed, the index is `fts_<c>`. A quoted field keeps its
//!   case.
//! - The server takes a full-text index on a field the collection does
//!   not declare, and on a field that holds numbers. A search on either
//!   fails later. So on a collection with declared fields Studio offers
//!   and takes only a declared text field. A schemaless collection
//!   declares none: Studio takes a field only when a record holds text
//!   in it (`held_sql`), as Studio has no way to drop an index. The index
//!   reads only a record's top-level string values. `typeof` is `string`
//!   for those alone: a number, an array or no value reads otherwise.
//! - `REINDEX c` rebuilds every index of `c`: vector, full-text and
//!   graph. It answers after the rebuild, or `DeadlineExceeded` at 30 s
//!   while the rebuild goes on. `REINDEX INDEX fts CONCURRENTLY c`
//!   rebuilds only the full-text indexes and answers once the rebuild
//!   starts (68 ms against 17.7 s on 20,000 records). Searches keep
//!   answering meanwhile, and another REINDEX of `c` is refused until the
//!   rebuild ends. `fts` names a kind of index, never an index.
//!
//! A statement whose answer is lost has an unknown outcome: the screen
//! reads the collection again and says so.

use crate::models::schema::FieldType;
use crate::services::decode::decode_rows;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::explorer::records::{meta, table};
use crate::services::nodedb::explorer::sql::{Meta, refused};
use crate::services::nodedb::jobs::write::unanswered;
use crate::services::nodedb::search::catalog::overview;
use crate::services::nodedb::sql::quoted;

/// The statement that creates a full-text index on `field` of `meta`.
fn create_sql(meta: &Meta, field: &str) -> Result<String, StudioError> {
    let field = meta.field(field)?;
    if meta.schema.typed_headers
        && !matches!(
            meta.schema.field(field).map(|f| f.ty),
            Some(FieldType::String { .. })
        )
    {
        return Err(refused(format!(
            "`{field}` does not hold text. A full-text index covers a text field of {}.",
            meta.collection
        )));
    }
    Ok(format!(
        "CREATE FULLTEXT INDEX ON {} ({})",
        meta.collection,
        quoted(field, "field")?
    ))
}

/// On a collection that declares no field, the statement that finds a
/// record holding text in `field`: no row, no such record. `None`: the
/// fields are declared, so `create_sql` checked it.
fn held_sql(meta: &Meta, field: &str) -> Result<Option<String>, StudioError> {
    if meta.schema.typed_headers {
        return Ok(None);
    }
    let f = quoted(field, "field")?;
    Ok(Some(format!(
        "SELECT {f} FROM {} WHERE typeof({f}) = 'string' LIMIT 1",
        meta.collection
    )))
}

/// The statement that starts a rebuild of the full-text indexes of
/// `meta`. Its collection name passed `sql::ident` in `meta`.
fn reindex_sql(meta: &Meta) -> String {
    format!("REINDEX INDEX fts CONCURRENTLY {}", meta.collection)
}

/// What a lost answer to `what` means.
fn outcome_unknown(what: &str, cause: &StudioError) -> StudioError {
    refused(format!(
        "The outcome of {what} is unknown: {cause}. Read the collection's indexes before you try again."
    ))
}

/// `sql` on `c`. A lost answer is an unknown outcome.
async fn send(c: &NativeClient, sql: &str, what: &str) -> Result<(), StudioError> {
    match c.query(sql).await {
        Ok(_) => Ok(()),
        Err(e) => {
            let e = StudioError::from(e);
            Err(if unanswered(&e) {
                outcome_unknown(what, &e)
            } else {
                e
            })
        }
    }
}

impl NodeDbConnectionService {
    pub(super) async fn create_index(
        &self,
        collection: &str,
        field: &str,
    ) -> Result<(), StudioError> {
        let _write = self.outside_tx()?;
        let c = self.client(None)?;
        self.limited(async {
            let meta = meta(&c, collection).await?;
            let sql = create_sql(&meta, field)?;
            if let Some(held) = held_sql(&meta, field)?
                && decode_rows(&table(&c, &held).await?, &[field], |_| Ok(()))?.is_empty()
            {
                return Err(refused(format!(
                    "No record of {} holds text in `{field}`. Add a record with text in it first.",
                    meta.collection
                )));
            }
            let what = format!("creating a full-text index on {}", meta.collection);
            send(&c, &sql, &what).await?;
            let o = overview(&c, &meta.collection).await.map_err(|e| {
                refused(format!(
                    "The server accepted {what}, but reading its indexes back failed: {e}. Read them again before you try again."
                ))
            })?;
            if o.indexes.iter().any(|i| i.fields.iter().any(|f| f == field)) {
                Ok(())
            } else {
                Err(refused(format!(
                    "The server accepted {what}, but its index list does not show one on `{field}`. Read the indexes again before you try again."
                )))
            }
        })
        .await
    }

    pub(super) async fn reindex(&self, collection: &str) -> Result<(), StudioError> {
        let _write = self.outside_tx()?;
        let c = self.client(None)?;
        self.limited(async {
            let meta = meta(&c, collection).await?;
            let what = format!(
                "starting a rebuild of the full-text indexes of {}",
                meta.collection
            );
            send(&c, &reindex_sql(&meta), &what).await
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::nodedb::explorer::sql::tests::{field, schemaless, strict};

    #[test]
    fn a_declared_text_field_or_any_schemaless_name_gets_one_quoted_statement() {
        let mut m = strict();
        m.schema
            .fields
            .push(field("Body", FieldType::String { max: None }));
        assert_eq!(
            create_sql(&m, "Body").expect("text"),
            "CREATE FULLTEXT INDEX ON c (\"Body\")"
        );
        assert_eq!(
            create_sql(&schemaless(), "body").expect("any"),
            "CREATE FULLTEXT INDEX ON d (\"body\")"
        );
    }

    #[test]
    fn a_field_that_is_not_declared_text_or_cannot_be_quoted_is_refused() {
        let mut m = strict();
        m.schema.fields.push(field("views", FieldType::Int64));
        for f in ["views", "nope", "a\"b); DROP COLLECTION c; --", ""] {
            assert!(
                matches!(create_sql(&m, f), Err(StudioError::Refused { .. })),
                "{f}"
            );
        }
        assert!(create_sql(&schemaless(), "a\"b").is_err());
    }

    #[test]
    fn a_rebuild_starts_on_the_full_text_indexes_only() {
        assert_eq!(reindex_sql(&strict()), "REINDEX INDEX fts CONCURRENTLY c");
    }

    #[test]
    fn only_a_schemaless_field_is_looked_for_in_the_records() {
        assert_eq!(held_sql(&strict(), "name").expect("strict"), None);
        assert_eq!(
            held_sql(&schemaless(), "Body")
                .expect("schemaless")
                .as_deref(),
            Some("SELECT \"Body\" FROM d WHERE typeof(\"Body\") = 'string' LIMIT 1")
        );
        assert!(held_sql(&schemaless(), "a\"b").is_err());
    }
}
