//! Record reads and writes against a live server.
//!
//! 0.7.0 exposes no per-record revision. `Record.revision` is a fingerprint of
//! the record's content (`explorer::sql::revision`). A write reads the record
//! again, compares fingerprints, and refuses a stale one with
//! `StudioError::RevisionConflict`. The write itself then names, in its
//! `WHERE`, the stored value of each field it depends on
//! (`explorer::write`): a change another writer lands in between makes it
//! match no row, read as a conflict. A field whose value the server cannot
//! compare exactly, and a bare key-value entry (`UPSERT` takes no `WHERE`),
//! keep only the fingerprint check. A write that matches no row while the
//! record still reads as the caller read it met a guard the server does not
//! match: that is a refusal, not a conflict.
//!
//! Writes run on the pool. While the workbench holds a transaction open,
//! they are refused: run outside it, a write would survive its ROLLBACK.
//! While a write runs, a BEGIN is refused (`WriteGuard`).

use std::cell::Cell;
use std::time::{SystemTime, UNIX_EPOCH};

use nodedb_client::{NodeDbError, QueryResult};
use nodedb_types::Value;
use nodedb_types::error::ErrorDetails;

use crate::models::collection::Profile;
use crate::models::records::{Record, RecordPage, RecordQuery};
use crate::services::decode::{Table, decode_rows};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::client::{NativeClient, answer_lost};
use crate::services::nodedb::explorer::sql::{
    Meta, Statement, count_of, page_statements, records_of, select_one,
};
use crate::services::nodedb::explorer::write::{
    Guarded, delete_statement, insert_statement, update_statement,
};
use crate::services::nodedb::explorer::{profile_of_describe, schema_of};
use crate::services::nodedb::service::to_table;
use crate::services::nodedb::sql::ident;
use crate::services::nodedb::workbench::conn::{STATEMENT_LIMIT, no_answer};

/// A server error from a write, as the seam names it. A refusal of the data
/// reads as `Rejected`. A missing privilege reads as `PermissionDenied`.
pub(in crate::services::nodedb) fn write_error(
    e: NodeDbError,
    privilege: &'static str,
    collection: &str,
) -> StudioError {
    match e.details() {
        ErrorDetails::AuthorizationDenied { .. } => StudioError::PermissionDenied {
            privilege,
            collection: collection.to_string(),
        },
        ErrorDetails::ConstraintViolation { .. }
        | ErrorDetails::TypeMismatch { .. }
        | ErrorDetails::BadRequest
        | ErrorDetails::UndefinedColumn { .. }
        | ErrorDetails::PlanError { .. } => StudioError::Rejected {
            reason: e.message().to_string(),
        },
        // ErrorDetails is foreign and non-exhaustive: the arm is required.
        _ => StudioError::from(e),
    }
}

/// An insert ran, but the server returned no row for it and the id is the
/// server's: Studio cannot read the record back. A retry would insert a
/// second record, so the error says the first one landed.
fn inserted_unseen(collection: &str) -> StudioError {
    StudioError::MalformedRows {
        reason: format!(
            "INSERT ... RETURNING * returned no row, but the record was inserted into \
             {collection} under an id the server assigned. Refresh the list to see it: \
             saving again inserts a second record."
        ),
    }
}

/// A guarded write matched no row, yet the record reads as the caller read
/// it: the server did not match a guard, so a retry fails the same way.
fn unmatched(collection: &str, id: &str, guards: &[String]) -> StudioError {
    let what = if guards.is_empty() {
        "its key".to_string()
    } else {
        let names: Vec<String> = guards.iter().map(|g| format!("`{g}`")).collect();
        format!(
            "the stored value of {}, which the write compares",
            names.join(", ")
        )
    };
    StudioError::Rejected {
        reason: format!(
            "the server matched no row for record {id} of {collection}, although the record \
             still reads as you opened it: the server did not match {what}. Nothing was \
             written. Edit or remove the record in the Query workbench instead."
        ),
    }
}

fn now_micros() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX))
}

/// An Explorer write in flight, counted on the service until dropped.
///
/// A write and a transaction exclude each other. `outside_tx` takes the
/// guard only while no transaction is open, and `begin_tx` records a new
/// transaction only while no guard lives. Each check and its change run
/// in one synchronous step, and Dioxus runs every task on one thread, so
/// no other task runs between them: whichever step comes first, the other
/// sees it. A dropped write future drops its guard.
pub(in crate::services::nodedb) struct WriteGuard<'a>(&'a Cell<u32>);

impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

/// `sql` on `c`, its rows as strings.
pub(in crate::services::nodedb) async fn table(
    c: &NativeClient,
    sql: &str,
) -> Result<Table, StudioError> {
    Ok(to_table(&c.query(sql).await?))
}

/// The names of the materialized views of the database.
pub(in crate::services::nodedb) async fn view_names(
    c: &NativeClient,
) -> Result<Vec<String>, StudioError> {
    let listed = table(c, "SHOW MATERIALIZED VIEWS").await?;
    decode_rows(&listed, &["name"], |r| Ok(r.field("name")?.to_string()))
}

/// Refused when `collection` is a materialized view. 0.7.0 stores a view
/// that is not streaming as a collection and takes record writes to it,
/// and the next REFRESH MATERIALIZED VIEW replaces its records (checked
/// live): a record written there is lost.
pub(in crate::services::nodedb) async fn not_a_view(
    c: &NativeClient,
    collection: &str,
) -> Result<(), StudioError> {
    if view_names(c).await?.iter().any(|v| v == collection) {
        return Err(StudioError::Refused {
            reason: format!(
                "{collection} is a materialized view: REFRESH MATERIALIZED VIEW replaces its \
                 records, and a record written here is lost then. Write to its source \
                 collection instead."
            ),
        });
    }
    Ok(())
}

/// The profile and declared shape of `collection`. An unknown collection
/// is the server's not-found error.
pub(in crate::services::nodedb) async fn meta(
    c: &NativeClient,
    collection: &str,
) -> Result<Meta, StudioError> {
    let name = ident(collection, "collection")?;
    let describe = table(c, &format!("DESCRIBE {name}")).await?;
    let profile = profile_of_describe(name, &describe)?;
    let schema = schema_of(name, profile, &describe, &[])?;
    Ok(Meta {
        collection: name.to_string(),
        profile,
        schema,
    })
}

/// Run `statement` on `c`. `on_error` names a server error the way the
/// caller's seam method does.
async fn run(
    c: &NativeClient,
    statement: &Statement,
    on_error: impl FnOnce(NodeDbError) -> StudioError,
) -> Result<QueryResult, StudioError> {
    c.execute_sql(&statement.sql, &statement.params)
        .await
        .map_err(on_error)
}

async fn read(c: &NativeClient, statement: &Statement) -> Result<QueryResult, StudioError> {
    run(c, statement, StudioError::from).await
}

impl NodeDbConnectionService {
    pub(in crate::services::nodedb) async fn read_records(
        &self,
        collection: &str,
        query: &RecordQuery,
    ) -> Result<RecordPage, StudioError> {
        let c = self.client(None)?;
        let meta = meta(&c, collection).await?;
        let observed = now_micros();
        let (page, count) = page_statements(&meta, query, observed)?;
        let total = count_of(&read(&c, &count).await?)?;
        let result = read(&c, &page).await?;
        Ok(RecordPage {
            rows: records_of(&meta, &result)?,
            total,
            observed_at: observed / 1_000_000,
        })
    }

    pub(in crate::services::nodedb) async fn stored(
        c: &NativeClient,
        meta: &Meta,
        id: &str,
    ) -> Result<Record, StudioError> {
        let mut result = read(c, &select_one(meta, id)?).await?;
        // 0.7.0 answers a keyed read of a document whose id it generated
        // without the key column. The one row it matched by key is that
        // record.
        if let Some(key) = meta.schema.id_field.as_deref()
            && !result.columns.iter().any(|c| c == key)
            && let [row] = result.rows.as_mut_slice()
        {
            row.push(meta.id_value(id)?);
            result.columns.push(key.to_string());
        }
        // A keyed read returns the one row. A keyless read returns every row
        // at the id's time: the one `records_of` names `id` is the record.
        let keyed = meta.schema.id_field.is_some();
        records_of(meta, &result)?
            .into_iter()
            .find(|r| keyed || r.id == id)
            .ok_or_else(|| StudioError::RecordMissing {
                collection: meta.collection.clone(),
                id: id.to_string(),
            })
    }

    pub(in crate::services::nodedb) async fn read_record(
        &self,
        collection: &str,
        id: &str,
    ) -> Result<Record, StudioError> {
        let c = self.client(None)?;
        let meta = meta(&c, collection).await?;
        Self::stored(&c, &meta, id).await
    }

    /// Starts an Explorer write, refused while the workbench holds a
    /// transaction open: it would run on the pool and survive the
    /// transaction's ROLLBACK. Hold the guard until the write is done.
    pub(in crate::services::nodedb) fn outside_tx(&self) -> Result<WriteGuard<'_>, StudioError> {
        if self.tx_open() {
            return Err(StudioError::TransactionOpen);
        }
        Ok(self.writing())
    }

    /// `write` for at most `answer_limit`. The pool has no request time limit, and
    /// a write that never returns would hold its guard, and refuse every
    /// BEGIN, until Studio restarts. Past the limit the write is dropped with
    /// its guard, and its outcome is unknown: it can have landed. Its
    /// database's client goes too: the pool's ping before it reuses a
    /// connection has no time limit, so the next read would wait behind the
    /// stuck call. No switch ran meanwhile, so the session's database is the
    /// one the write started on.
    pub(in crate::services::nodedb) async fn limited<T>(
        &self,
        write: impl Future<Output = Result<T, StudioError>>,
    ) -> Result<T, StudioError> {
        let limit = self.answer_limit.get().unwrap_or(STATEMENT_LIMIT);
        let answer = tokio::time::timeout(limit, write).await;
        if let Ok(Err(StudioError::Connection(e))) = &answer
            && answer_lost(e)
        {
            return Err(no_answer(e.message()));
        }
        answer.unwrap_or_else(|_| {
            if let Some(session) = self.session.borrow_mut().as_mut() {
                let database = session.database.clone();
                session.drop_client(&database);
            }
            Err(no_answer(format!("no answer within {limit:?}")))
        })
    }

    /// Counts a write in flight until the guard drops. While one runs, a
    /// connect and a database switch are refused, so the session the write
    /// started in stays until it ends.
    pub(in crate::services::nodedb) fn writing(&self) -> WriteGuard<'_> {
        self.writes.set(self.writes.get() + 1);
        WriteGuard(&self.writes)
    }

    /// Counts a workbench statement or plan in flight until the guard
    /// drops. While one runs, a connect and a database switch are refused,
    /// so its answer shows under the session it ran in.
    pub(in crate::services::nodedb) fn running_statement(&self) -> WriteGuard<'_> {
        self.running.set(self.running.get() + 1);
        WriteGuard(&self.running)
    }

    pub(in crate::services::nodedb) async fn write_record(
        &self,
        collection: &str,
        id: Option<&str>,
        value: Value,
    ) -> Result<Record, StudioError> {
        let _write = self.outside_tx()?;
        // Every step runs on the client the write started with, whatever
        // happens to the session meanwhile.
        let c = self.client(None)?;
        not_a_view(&c, collection).await?;
        let meta = meta(&c, collection).await?;
        let statement = insert_statement(&meta, id, &value)?;
        let result = run(&c, &statement, |e| {
            write_error(e, "INSERT", &meta.collection)
        })
        .await?;
        let id = match records_of(&meta, &result)?.into_iter().next() {
            Some(record) => record.id,
            // A server that returns no row for RETURNING.
            None => id
                .map(str::to_string)
                .ok_or_else(|| inserted_unseen(&meta.collection))?,
        };
        // 0.7.0 types a RETURNING row apart from a SELECT row: a UUID comes
        // back as text. The record and its fingerprint come from a read, as
        // every later write compares them with one.
        Self::stored(&c, &meta, &id).await
    }

    /// The stored record, after a check that nobody changed it since the
    /// caller read revision `expected`.
    async fn current(
        c: &NativeClient,
        meta: &Meta,
        id: &str,
        expected: u64,
    ) -> Result<Record, StudioError> {
        let stored = Self::stored(c, meta, id).await?;
        if stored.revision == expected {
            Ok(stored)
        } else {
            Err(StudioError::RevisionConflict {
                collection: meta.collection.clone(),
                id: id.to_string(),
                expected,
                stored: stored.revision,
            })
        }
    }

    pub(in crate::services::nodedb) async fn replace_record(
        &self,
        collection: &str,
        id: &str,
        expected_revision: u64,
        value: Value,
    ) -> Result<Record, StudioError> {
        let _write = self.outside_tx()?;
        let c = self.client(None)?;
        not_a_view(&c, collection).await?;
        let meta = meta(&c, collection).await?;
        if meta.profile == Profile::Timeseries {
            return Err(StudioError::Refused {
                reason: "Timeseries data is append-only, so a record cannot change. Insert a new point instead."
                    .to_string(),
            });
        }
        let stored = Self::current(&c, &meta, id, expected_revision).await?;
        Self::apply_update(&c, &meta, &stored, &value).await
    }

    /// Writes `value` over `stored`, read just before. A write that matches
    /// no row met a change made since that read, or a removal.
    async fn apply_update(
        c: &NativeClient,
        meta: &Meta,
        stored: &Record,
        value: &Value,
    ) -> Result<Record, StudioError> {
        let Some(write) = update_statement(meta, &stored.id, &stored.value, value)? else {
            return Ok(stored.clone());
        };
        let result = run(c, &write.statement, |e| {
            write_error(e, "UPDATE", &meta.collection)
        })
        .await?;
        if result.rows_affected == 0 {
            return Err(Self::lost(c, meta, stored, &write).await);
        }
        Self::stored(c, meta, &stored.id).await
    }

    /// Why `write`, guarded by `stored`, matched no row: the record changed
    /// since that read, or it is gone, or it reads unchanged and the server
    /// did not match a guard.
    async fn lost(c: &NativeClient, meta: &Meta, stored: &Record, write: &Guarded) -> StudioError {
        match Self::stored(c, meta, &stored.id).await {
            Ok(now) if now.revision == stored.revision => {
                unmatched(&meta.collection, &stored.id, &write.guards)
            }
            Ok(now) => StudioError::RevisionConflict {
                collection: meta.collection.clone(),
                id: stored.id.clone(),
                expected: stored.revision,
                stored: now.revision,
            },
            Err(e) => e,
        }
    }

    pub(in crate::services::nodedb) async fn remove_record(
        &self,
        collection: &str,
        id: &str,
        expected_revision: u64,
    ) -> Result<(), StudioError> {
        let _write = self.outside_tx()?;
        let c = self.client(None)?;
        not_a_view(&c, collection).await?;
        let meta = meta(&c, collection).await?;
        if meta.profile == Profile::Timeseries {
            return Err(StudioError::Refused {
                reason: "Timeseries data is append-only, so a record cannot be removed. Expire old points with a retention policy."
                    .to_string(),
            });
        }
        let stored = Self::current(&c, &meta, id, expected_revision).await?;
        Self::apply_delete(&c, &meta, &stored).await
    }

    /// Removes `stored`, read just before, while it still reads that way.
    async fn apply_delete(
        c: &NativeClient,
        meta: &Meta,
        stored: &Record,
    ) -> Result<(), StudioError> {
        let write = delete_statement(meta, &stored.id, &stored.value)?;
        let result = run(c, &write.statement, |e| {
            write_error(e, "DELETE", &meta.collection)
        })
        .await?;
        if result.rows_affected == 0 {
            return Err(Self::lost(c, meta, stored, &write).await);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;
    use crate::models::records::{Bbox, Denial, Filter, Grant};
    use crate::services::explorer_data::ExplorerData;
    use crate::services::nodedb::service::live;

    /// A write with no answer ends at its limit as outcome unknown. Its
    /// guard goes with it, and so does its database's client: the next
    /// read opens a fresh one instead of waiting behind the stuck call.
    #[tokio::test]
    async fn a_write_with_no_answer_ends_and_lets_go_of_its_guard() {
        let (_server, svc) = crate::services::nodedb::service::silent();
        let stuck = svc.client(None).expect("a client");
        let answer = svc
            .limited(async {
                let _write = svc.outside_tx()?;
                std::future::pending::<Result<(), StudioError>>().await
            })
            .await;
        assert!(
            matches!(&answer, Err(e @ StudioError::Connection(_)) if e.to_string().contains("can have run")),
            "{answer:?}"
        );
        assert_eq!(svc.writes.get(), 0);
        let next = svc.client(None).expect("a client");
        assert!(!Rc::ptr_eq(&stuck, &next), "a fresh client");
    }

    fn obj(fields: &[(&str, Value)]) -> Value {
        Value::Object(
            fields
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        )
    }

    fn s(text: &str) -> Value {
        Value::String(text.into())
    }

    /// Drop and create `name`, so a second run starts from the same state.
    async fn fresh(svc: &NodeDbConnectionService, name: &str, create: &str) {
        let c = svc.client(None).expect("a client");
        c.query(&format!("DROP COLLECTION IF EXISTS {name}"))
            .await
            .expect("drops");
        c.query(create).await.expect("creates");
    }

    fn ids(page: &RecordPage) -> Vec<&str> {
        page.rows.iter().map(|r| r.id.as_str()).collect()
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_records_page_sort_filter_and_search() {
        let svc = live().await;
        let name = "studio_probe_x_rec_strict";
        fresh(
            &svc,
            name,
            &format!("CREATE COLLECTION {name} (id TEXT PRIMARY KEY, name TEXT NOT NULL, qty BIGINT) WITH (engine='document_strict')"),
        )
        .await;
        for (id, n, q) in [
            ("a", "alpha", 1),
            ("b", "50% off", 2),
            ("c", "gamma", 2),
            ("d", "delta_x", 3),
            ("e", "echo", 3),
        ] {
            svc.insert_record(
                name,
                None,
                obj(&[("id", s(id)), ("name", s(n)), ("qty", Value::Integer(q))]),
            )
            .await
            .expect("inserts");
        }
        let mut q = RecordQuery::new(2);
        let first = svc.records(name, &q).await.expect("page 0");
        assert_eq!((first.total, ids(&first)), (5, vec!["a", "b"]));
        q.page = 2;
        assert_eq!(ids(&svc.records(name, &q).await.expect("page 2")), ["e"]);
        q.page = 0;
        q.sort = Some(("qty".into(), true));
        assert_eq!(
            ids(&svc.records(name, &q).await.expect("sorted")),
            ["d", "e"]
        );
        q.sort = None;
        q.filter = Some(Filter {
            field: "qty".into(),
            value: "2".into(),
        });
        let filtered = svc.records(name, &q).await.expect("filtered");
        assert_eq!((filtered.total, ids(&filtered)), (2, vec!["b", "c"]));
        q.filter = None;
        q.text = "50%".into();
        let hit = svc.records(name, &q).await.expect("text");
        assert_eq!(
            (hit.total, ids(&hit)),
            (1, vec!["b"]),
            "a percent sign matches itself"
        );
        q.text = "elta_".into();
        assert_eq!(svc.records(name, &q).await.expect("text").total, 1);
        q.text = "elta?".into();
        assert_eq!(svc.records(name, &q).await.expect("text").total, 0);
        q.text = String::new();
        q.sort = Some(("nope".into(), false));
        assert!(matches!(
            svc.records(name, &q).await,
            Err(StudioError::Refused { .. })
        ));
        assert!(matches!(
            svc.records("studio_probe_x_no_such", &RecordQuery::new(2))
                .await,
            Err(StudioError::NotFound(_))
        ));
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_strict_record_writes_check_the_revision() {
        let svc = live().await;
        let name = "studio_probe_x_rec_rev";
        fresh(
            &svc,
            name,
            &format!("CREATE COLLECTION {name} (id TEXT PRIMARY KEY, name TEXT NOT NULL, qty BIGINT, meta JSON) WITH (engine='document_strict')"),
        )
        .await;
        let made = svc
            .insert_record(
                name,
                Some("r1"),
                obj(&[
                    ("name", s("one")),
                    ("qty", Value::Integer(1)),
                    ("meta", obj(&[("k", Value::Integer(7))])),
                ]),
            )
            .await
            .expect("insert");
        assert_eq!(made.id, "r1");
        assert_eq!(
            made.get("meta"),
            Some(&obj(&[("k", Value::Integer(7))])),
            "a JSON column reads back structured"
        );
        let read = svc.record(name, "r1").await.expect("record");
        assert_eq!(read, made, "insert and read agree, revision included");

        let mut next = read.value.clone();
        if let Value::Object(m) = &mut next {
            m.insert("name".into(), s("uno"));
            m.insert("qty".into(), Value::Null);
        }
        let saved = svc
            .update_record(name, "r1", read.revision, next.clone())
            .await
            .expect("update");
        assert_eq!(saved.get("name"), Some(&s("uno")));
        assert_eq!(saved.get("qty"), Some(&Value::Null));
        assert_ne!(saved.revision, read.revision);
        // unchanged content writes nothing and keeps the revision
        let same = svc
            .update_record(name, "r1", saved.revision, saved.value.clone())
            .await
            .expect("no-op");
        assert_eq!(same.revision, saved.revision);

        match svc.update_record(name, "r1", read.revision, next).await {
            Err(StudioError::RevisionConflict {
                expected, stored, ..
            }) => {
                assert_eq!((expected, stored), (read.revision, saved.revision));
            }
            other => panic!("expected a conflict, got {other:?}"),
        }
        assert!(matches!(
            svc.delete_record(name, "r1", read.revision).await,
            Err(StudioError::RevisionConflict { .. })
        ));
        assert!(matches!(
            svc.insert_record(name, Some("r1"), obj(&[("name", s("dup"))]))
                .await,
            Err(StudioError::Rejected { .. })
        ));
        assert!(
            matches!(
                svc.insert_record(name, Some("r2"), obj(&[("qty", Value::Integer(1))]))
                    .await,
                Err(StudioError::Rejected { .. })
            ),
            "a NOT NULL column without a value is refused"
        );
        assert!(matches!(
            svc.update_record(
                name,
                "r1",
                saved.revision,
                obj(&[("id", s("r1")), ("zzz", s("x"))])
            )
            .await,
            Err(StudioError::Refused { .. })
        ));
        svc.delete_record(name, "r1", saved.revision)
            .await
            .expect("delete");
        assert!(matches!(
            svc.record(name, "r1").await,
            Err(StudioError::RecordMissing { .. })
        ));
        assert!(matches!(
            svc.delete_record(name, "r1", saved.revision).await,
            Err(StudioError::RecordMissing { .. })
        ));
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_schemaless_update_drops_a_removed_field() {
        let svc = live().await;
        let name = "studio_probe_x_rec_doc";
        fresh(&svc, name, &format!("CREATE COLLECTION {name}")).await;
        let made = svc
            .insert_record(
                name,
                None,
                obj(&[
                    ("id", s("d1")),
                    ("name", s("dee")),
                    ("n", Value::Integer(1)),
                    ("tags", Value::Array(vec![s("x")])),
                    ("o", obj(&[("k", Value::Integer(1))])),
                ]),
            )
            .await
            .expect("insert");
        assert_eq!(made.get("tags"), Some(&Value::Array(vec![s("x")])));
        assert_eq!(
            made.get("o"),
            Some(&s("{\"k\": 1}")),
            "the server stores an object as JSON text"
        );
        let auto = svc
            .insert_record(name, None, obj(&[("name", s("auto"))]))
            .await
            .expect("server id");
        assert!(!auto.id.is_empty());
        // 0.7.0 reads it back by key without its id column.
        let again = svc.record(name, &auto.id).await.expect("read by its id");
        assert_eq!(again, auto);
        let next = obj(&[("id", s("d1")), ("name", s("dee2"))]);
        let saved = svc
            .update_record(name, "d1", made.revision, next)
            .await
            .expect("update");
        assert_eq!(saved.get("n"), None, "a removed field reads as absent");
        assert_eq!(saved.get("name"), Some(&s("dee2")));
        let page = svc
            .records(name, &RecordQuery::new(10))
            .await
            .expect("page");
        let row = page.rows.iter().find(|r| r.id == "d1").expect("d1 listed");
        assert_eq!(row, &saved, "a list read and a single read agree");
        let search = RecordQuery {
            text: "dee".into(),
            ..RecordQuery::new(10)
        };
        match svc.records(name, &search).await {
            Err(StudioError::Unsupported { what }) => assert!(what.contains("0.7.0"), "{what}"),
            other => panic!("text search on a schemaless collection must refuse, got {other:?}"),
        }
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_kv_and_columnar_records() {
        let svc = live().await;
        let kv = "studio_probe_x_rec_kv";
        fresh(
            &svc,
            kv,
            &format!(
                "CREATE COLLECTION {kv} (key TEXT PRIMARY KEY, value TEXT) WITH (engine='kv')"
            ),
        )
        .await;
        let made = svc
            .insert_record(kv, None, obj(&[("key", s("k1")), ("value", s("v1"))]))
            .await
            .expect("insert");
        let saved = svc
            .update_record(
                kv,
                "k1",
                made.revision,
                obj(&[("key", s("k1")), ("value", s("v2"))]),
            )
            .await
            .expect("upsert");
        assert_eq!(saved.get("value"), Some(&s("v2")));
        svc.delete_record(kv, "k1", saved.revision)
            .await
            .expect("delete");
        assert_eq!(
            svc.records(kv, &RecordQuery::new(5))
                .await
                .expect("page")
                .total,
            0
        );

        let col = "studio_probe_x_rec_col";
        fresh(&svc, col, &format!("CREATE COLLECTION {col} (id BIGINT PRIMARY KEY, name TEXT) WITH (engine='columnar')")).await;
        let row = svc
            .insert_record(col, Some("20"), obj(&[("name", s("n"))]))
            .await
            .expect("insert");
        assert_eq!(row.id, "20");
        assert_eq!(
            svc.record(col, "20").await.expect("record").get("id"),
            Some(&Value::Integer(20))
        );
        assert!(matches!(
            svc.record(col, "x").await,
            Err(StudioError::Refused { .. })
        ));
        svc.delete_record(col, "20", row.revision)
            .await
            .expect("delete");
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_timeseries_reads_inside_a_range_and_refuses_changes() {
        let svc = live().await;
        let name = "studio_probe_x_rec_ts";
        fresh(&svc, name, &format!("CREATE COLLECTION {name} (ts TIMESTAMP TIME_KEY, cpu FLOAT) WITH (engine='timeseries')")).await;
        let now = chrono_free_now();
        for (at, cpu) in [
            (now - 3_600, 1.0),
            (now - 3 * 86_400, 2.0),
            (now - 40 * 86_400, 3.0),
        ] {
            svc.insert_record(
                name,
                None,
                obj(&[
                    (
                        "ts",
                        Value::DateTime(nodedb_types::NdbDateTime::from_micros(at * 1_000_000)),
                    ),
                    ("cpu", Value::Float(cpu)),
                ]),
            )
            .await
            .expect("insert");
        }
        let mut q = RecordQuery::new(10);
        q.range = crate::models::records::TimeRange::Last24Hours;
        assert_eq!(svc.records(name, &q).await.expect("24h").total, 1);
        q.range = crate::models::records::TimeRange::Last7Days;
        let week = svc.records(name, &q).await.expect("7d");
        assert_eq!(week.total, 2);
        assert_eq!(
            week.rows[0].get("cpu"),
            Some(&Value::Float(1.0)),
            "newest first"
        );
        q.range = crate::models::records::TimeRange::Last30Days;
        assert_eq!(svc.records(name, &q).await.expect("30d").total, 2);

        // The inspector opens the first row: it reads back by its id.
        let first = &week.rows[0];
        assert_eq!(
            &svc.record(name, &first.id).await.expect("first row"),
            first
        );
        // An identical point gets its own id. A newer point renames nothing.
        let point = |at: i64, cpu: f64| {
            obj(&[
                (
                    "ts",
                    Value::DateTime(nodedb_types::NdbDateTime::from_micros(at * 1_000_000)),
                ),
                ("cpu", Value::Float(cpu)),
            ])
        };
        svc.insert_record(name, None, point(now - 3_600, 1.0))
            .await
            .expect("insert a repeat");
        q.range = crate::models::records::TimeRange::Last7Days;
        let before = svc.records(name, &q).await.expect("7d").rows;
        svc.insert_record(name, None, point(now - 60, 9.0))
            .await
            .expect("insert a newer point");
        let after = svc.records(name, &q).await.expect("7d").rows;
        let ids = |rows: &[Record]| rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&after[1..]), ids(&before), "{:?}", ids(&after));
        assert_ne!(before[0].id, before[1].id, "a repeat has its own id");
        assert_eq!(
            &svc.record(name, &before[1].id).await.expect("repeat"),
            &before[1]
        );

        assert!(matches!(
            svc.record(name, "row:0").await,
            Err(StudioError::Refused { .. })
        ));
        assert!(matches!(
            svc.update_record(
                name,
                &first.id,
                first.revision,
                obj(&[("cpu", Value::Float(9.0))])
            )
            .await,
            Err(StudioError::Refused { .. })
        ));
        assert!(matches!(
            svc.delete_record(name, &first.id, first.revision).await,
            Err(StudioError::Refused { .. })
        ));
    }

    fn chrono_free_now() -> i64 {
        i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("after the epoch")
                .as_secs(),
        )
        .expect("fits")
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_kv_edit_keeps_the_fields_it_does_not_change() {
        let svc = live().await;
        let kv = "studio_probe_x_rec_kv2";
        fresh(
            &svc,
            kv,
            &format!(
                "CREATE COLLECTION {kv} (key TEXT PRIMARY KEY, name TEXT, email TEXT) WITH (engine='kv')"
            ),
        )
        .await;
        let made = svc
            .insert_record(
                kv,
                None,
                obj(&[("key", s("k1")), ("name", s("n1")), ("email", s("e1"))]),
            )
            .await
            .expect("insert");
        let saved = svc
            .update_record(
                kv,
                "k1",
                made.revision,
                obj(&[("key", s("k1")), ("name", s("n2")), ("email", s("e1"))]),
            )
            .await
            .expect("update");
        assert_eq!(saved.get("name"), Some(&s("n2")));
        assert_eq!(
            saved.get("email"),
            Some(&s("e1")),
            "an edit of name keeps email"
        );
        let cleared = svc
            .update_record(
                kv,
                "k1",
                saved.revision,
                obj(&[("key", s("k1")), ("name", s("n2"))]),
            )
            .await
            .expect("update");
        assert!(matches!(cleared.get("email"), None | Some(Value::Null)));
        assert_eq!(cleared.get("name"), Some(&s("n2")));
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_an_edit_leaves_untouched_fields_byte_identical() {
        use crate::models::records::check::set_field;
        use crate::state::record_editor::RecordEditor;
        let svc = live().await;
        let name = "studio_probe_x_rec_bytes";
        fresh(
            &svc,
            name,
            &format!(
                "CREATE COLLECTION {name} (id TEXT PRIMARY KEY, name TEXT, b BYTES, v VECTOR(5), \
                 at TIMESTAMP) WITH (engine='document_strict')"
            ),
        )
        .await;
        svc.client(None)
            .expect("a client")
            .execute_sql(
                &format!("INSERT INTO {name} (id, name, b, v, at) VALUES ($1, $2, $3, $4, $5)"),
                &[
                    s("r1"),
                    s("one"),
                    Value::Bytes((0u8..16).collect()),
                    Value::Vector(vec![0.1, 0.2, 0.3, 0.4, 0.5].into()),
                    Value::DateTime(nodedb_types::NdbDateTime::from_micros(
                        1_781_356_860_000_001,
                    )),
                ],
            )
            .await
            .expect("seeds");
        let before = svc.record(name, "r1").await.expect("record");
        assert!(
            matches!(before.get("b"), Some(Value::Bytes(_))),
            "{before:?}"
        );
        let schema = svc.collection_schema(name).await.expect("schema");
        let mut editor = RecordEditor::edit(
            name,
            Profile::DocumentStrict,
            schema.clone(),
            before.clone(),
        );
        assert!(editor.text.contains(" bytes>\""), "{}", editor.text);
        editor.text = set_field(&editor.text, &schema.fields, "name", "uno").expect("edits");
        assert_eq!(editor.changes().len(), 1, "the review shows one change");
        let saved = svc
            .update_record(name, "r1", before.revision, editor.draft().expect("parses"))
            .await
            .expect("update");
        assert_eq!(saved.get("name"), Some(&s("uno")));
        for f in ["b", "v", "at"] {
            assert_eq!(saved.get(f), before.get(f), "{f} is untouched");
        }
        let mut placeholder = saved.value.clone();
        if let Value::Object(m) = &mut placeholder {
            m.insert("b".into(), s("<3 bytes>"));
        }
        assert!(matches!(
            svc.update_record(name, "r1", saved.revision, placeholder)
                .await,
            Err(StudioError::Refused { .. })
        ));
    }

    /// Each profile, with every scalar type 0.6.2 has: DATE is not one of
    /// them (`unknown column type: 'DATE'`).
    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_a_write_after_another_writer_conflicts() {
        use crate::services::nodedb::explorer::write::delete_statement;
        let svc = live().await;
        let typed = "d DECIMAL(10,2), dn DECIMAL, u UUID, tz TIMESTAMPTZ, s TEXT";
        for (name, columns, key) in [
            (
                "studio_probe_x_rec_g_st",
                format!("(id TEXT PRIMARY KEY, name TEXT, at TIMESTAMP, f FLOAT, {typed}) WITH (engine='document_strict')"),
                "id",
            ),
            ("studio_probe_x_rec_g_doc", String::new(), "id"),
            (
                "studio_probe_x_rec_g_kv",
                format!("(key TEXT PRIMARY KEY, name TEXT, f FLOAT, {typed}) WITH (engine='kv')"),
                "key",
            ),
            (
                "studio_probe_x_rec_g_col",
                format!("(id BIGINT PRIMARY KEY, name TEXT, at TIMESTAMP, f FLOAT, {typed}) WITH (engine='columnar')"),
                "id",
            ),
            (
                "studio_probe_x_rec_g_sp",
                "(id BIGINT PRIMARY KEY, name TEXT, geom GEOMETRY SPATIAL_INDEX) WITH (engine='spatial')".to_string(),
                "id",
            ),
        ] {
            fresh(&svc, name, &format!("CREATE COLLECTION {name} {columns}")).await;
            let mut fields = vec![("name", s("a")), ("f", Value::Float(0.1))];
            if columns.contains("at TIMESTAMP") || columns.is_empty() {
                fields.push((
                    "at",
                    Value::DateTime(nodedb_types::NdbDateTime::from_micros(
                        1_781_356_860_000_001,
                    )),
                ));
            }
            if columns.contains("UUID") || columns.is_empty() {
                fields.extend([
                    ("d", s("89.5")),
                    ("dn", s("3.14159")),
                    ("u", s("6f1c2a3e-1b2c-4d5e-8f90-1234567890ab")),
                    (
                        "tz",
                        Value::DateTime(nodedb_types::NdbDateTime::from_micros(
                            1_781_356_860_000_002,
                        )),
                    ),
                    ("s", s("it's \"q\" é 漢字 🙂")),
                ]);
            }
            if columns.contains("GEOMETRY") {
                fields.retain(|(f, _)| *f == "name");
            }
            let read = svc
                .insert_record(name, Some("1"), obj(&fields))
                .await
                .unwrap_or_else(|e| panic!("{name}: insert: {e}"));
            let c = svc.client(None).expect("a client");
            let meta = meta(&c, name).await.expect("meta");
            if columns.contains("dn DECIMAL") {
                // A bare DECIMAL keeps its places and the editor sets no
                // limit. 0.7.0 sends it as a decimal, not as text.
                assert!(
                    matches!(read.get("dn"), Some(Value::Decimal(d)) if d.to_string() == "3.14159"),
                    "{name}: {:?}",
                    read.get("dn")
                );
                assert_eq!(
                    meta.schema.field("dn").map(|f| f.ty),
                    Some(crate::models::schema::FieldType::Decimal {
                        precision: None,
                        scale: None
                    }),
                    "{name}"
                );
                let found =
                    crate::models::records::check::violations(true, &meta.schema.fields, &read.value);
                assert!(found.iter().all(|v| v.field != "dn"), "{name}: {found:?}");
            }
            // A guard the server does not match on an unchanged record is a
            // refusal that names it, never a conflict.
            let write = delete_statement(&meta, &read.id, &read.value).expect("builds");
            // A UUID guards, declared or schemaless text.
            assert_eq!(
                write.guards.iter().any(|g| g == "u"),
                read.get("u").is_some(),
                "{name}: {:?}",
                write.guards
            );
            match NodeDbConnectionService::lost(&c, &meta, &read, &write).await {
                StudioError::Rejected { reason } => {
                    assert!(reason.contains("`name`"), "{name}: {reason}")
                }
                other => panic!("{name}: expected a refusal, got {other:?}"),
            }
            let mut edit = read.value.clone();
            if let Value::Object(m) = &mut edit {
                m.insert("name".into(), s("mine"));
            }
            // An unchanged record takes the guarded write.
            let mine = NodeDbConnectionService::apply_update(&c, &meta, &read, &edit)
                .await
                .unwrap_or_else(|e| panic!("{name}: guarded update: {e}"));
            assert_eq!(mine.get("name"), Some(&s("mine")), "{name}");
            // Another writer lands after the read: the write matches no row.
            svc.client(None)
                .expect("a client")
                .execute_sql(
                    &format!("UPDATE {name} SET \"name\" = 'theirs' WHERE \"{key}\" = $1"),
                    &[meta.id_value("1").expect("id")],
                )
                .await
                .expect("their write");
            let mut again = mine.value.clone();
            if let Value::Object(m) = &mut again {
                m.insert("name".into(), s("mine again"));
            }
            match NodeDbConnectionService::apply_update(&c, &meta, &mine, &again).await {
                Err(StudioError::RevisionConflict {
                    expected, stored, ..
                }) => {
                    assert_eq!(expected, mine.revision, "{name}");
                    assert_ne!(stored, mine.revision, "{name}");
                }
                other => panic!("{name}: expected a conflict, got {other:?}"),
            }
            assert!(
                matches!(
                    NodeDbConnectionService::apply_delete(&c, &meta, &mine).await,
                    Err(StudioError::RevisionConflict { .. })
                ),
                "{name}"
            );
            let theirs = svc.record(name, "1").await.expect("their record");
            assert_eq!(
                theirs.get("name"),
                Some(&s("theirs")),
                "{name}: nothing overwritten"
            );
            // Every guarded field matches its stored value, so the record
            // can go.
            NodeDbConnectionService::apply_delete(&c, &meta, &theirs)
                .await
                .unwrap_or_else(|e| panic!("{name}: guarded delete: {e}"));
            assert!(
                matches!(
                    NodeDbConnectionService::apply_update(&c, &meta, &theirs, &again).await,
                    Err(StudioError::RecordMissing { .. })
                ),
                "{name}"
            );
        }
    }

    /// 0.7.0 stores bytes written over the native protocol as written in a
    /// strict or schemaless collection, so Studio writes them there. A
    /// key-value entry still reads them back as text: when that part fails,
    /// lift `NO_KV_BYTES` in `explorer::write`.
    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_bytes_round_trip_outside_key_value() {
        let svc = live().await;
        let written = Value::Bytes((0u8..16).collect());
        let st = "studio_probe_x_rec_bin_st";
        let doc = "studio_probe_x_rec_bin_doc";
        let kv = "studio_probe_x_rec_bin_kv";
        fresh(&svc, st, &format!("CREATE COLLECTION {st} (id TEXT PRIMARY KEY, name TEXT, b BYTES) WITH (engine='document_strict')")).await;
        fresh(&svc, doc, &format!("CREATE COLLECTION {doc}")).await;
        fresh(
            &svc,
            kv,
            &format!(
                "CREATE COLLECTION {kv} (key TEXT PRIMARY KEY, value BYTES) WITH (engine='kv')"
            ),
        )
        .await;
        let refused = |r: Result<Record, StudioError>, why: &str| match r {
            Err(StudioError::Refused { reason }) => assert!(reason.contains(why), "{reason}"),
            other => panic!("expected a refusal naming {why}, got {other:?}"),
        };
        // 0.7.0 keeps bytes in a strict or schemaless collection, and reads
        // them back as text from a key-value entry.
        for (name, key, field, kept) in [
            (st, "id", "b", true),
            (doc, "id", "b", true),
            (kv, "key", "value", false),
        ] {
            svc.client(None)
                .expect("a client")
                .execute_sql(
                    &format!("INSERT INTO {name} (\"{key}\", \"{field}\") VALUES ($1, $2)"),
                    &[s("r1"), written.clone()],
                )
                .await
                .expect("seeds");
            let back = svc.record(name, "r1").await.expect("reads");
            assert_eq!(back.get(field) == Some(&written), kept, "{name}: {back:?}");
            let insert = svc
                .insert_record(name, Some("r2"), obj(&[(field, written.clone())]))
                .await;
            if kept {
                let made = insert.unwrap_or_else(|e| panic!("{name}: {e}"));
                assert_eq!(made.get(field), Some(&written), "{name}");
            } else {
                refused(insert, "key-value");
            }
            refused(
                svc.insert_record(name, Some("r3"), obj(&[(field, s("<16 bytes>"))]))
                    .await,
                &format!("`{field}`"),
            );
        }
        // Text into a BYTES field would be read as base64.
        refused(
            svc.insert_record(st, Some("r4"), obj(&[("b", s("abc"))]))
                .await,
            "base64",
        );
        // An edit that leaves the bytes alone still saves.
        let back = svc.record(st, "r1").await.expect("reads");
        let mut edit = back.value.clone();
        if let Value::Object(m) = &mut edit {
            m.insert("name".into(), s("n"));
        }
        let saved = svc
            .update_record(st, "r1", back.revision, edit)
            .await
            .expect("an edit of name");
        assert_eq!(saved.get("b"), back.get("b"));
    }

    /// A field name 0.6.2 takes in double quotes is written like any other.
    /// One holding `"` (another client can insert it) blocks only an edit of
    /// that field.
    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_field_names_outside_bare_identifiers() {
        let svc = live().await;
        let doc = "studio_probe_x_rec_names_doc";
        fresh(&svc, doc, &format!("CREATE COLLECTION {doc}")).await;
        svc.client(None)
            .expect("a client")
            .execute_sql(
                &format!("INSERT INTO {doc} (\"id\", \"name\", \"e-mail\", \"a\"\"q\") VALUES ($1, $2, $3, $4)"),
                &[s("d1"), s("n"), s("x@y"), s("q")],
            )
            .await
            .expect("seeds");
        let read = svc.record(doc, "d1").await.expect("reads");
        let with = |r: &Record, field: &str, value: &str| {
            let mut v = r.value.clone();
            if let Value::Object(m) = &mut v {
                m.insert(field.into(), s(value));
            }
            v
        };
        let saved = svc
            .update_record(doc, "d1", read.revision, with(&read, "name", "n2"))
            .await
            .expect("an edit of name");
        assert_eq!(saved.get("name"), Some(&s("n2")));
        assert_eq!(saved.get("a\"q"), Some(&s("q")), "kept");
        let saved = svc
            .update_record(doc, "d1", saved.revision, with(&saved, "e-mail", "z@y"))
            .await
            .expect("an edit of e-mail");
        assert_eq!(saved.get("e-mail"), Some(&s("z@y")));
        match svc
            .update_record(doc, "d1", saved.revision, with(&saved, "a\"q", "q2"))
            .await
        {
            Err(StudioError::Refused { reason }) => assert!(reason.contains("a\"q"), "{reason}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
        let odd = obj(&[
            ("id", s("d2")),
            ("first name", s("f")),
            ("o'k", s("o")),
            ("名前", s("m")),
        ]);
        let made = svc
            .insert_record(doc, None, odd.clone())
            .await
            .expect("inserts");
        assert_eq!(made.value, odd);
        for r in [saved, made] {
            svc.delete_record(doc, &r.id, r.revision)
                .await
                .expect("deletes");
        }

        let st = "studio_probe_x_rec_names_st";
        fresh(&svc, st, &format!("CREATE COLLECTION {st} (id TEXT PRIMARY KEY, \"e-mail\" TEXT) WITH (engine='document_strict')")).await;
        let made = svc
            .insert_record(st, Some("s1"), obj(&[("e-mail", s("a@b"))]))
            .await
            .expect("inserts");
        let saved = svc
            .update_record(st, "s1", made.revision, with(&made, "e-mail", "c@d"))
            .await
            .expect("updates");
        assert_eq!(saved.get("e-mail"), Some(&s("c@d")));
        svc.delete_record(st, "s1", saved.revision)
            .await
            .expect("deletes");
    }

    /// While the workbench holds a transaction open, Explorer writes would
    /// run outside it and survive its ROLLBACK, so they are refused.
    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_writes_wait_for_an_open_transaction() {
        use crate::models::workbench::TxAccess;
        use crate::services::workbench_data::WorkbenchData;
        let svc = live().await;
        let name = "studio_probe_x_rec_tx";
        fresh(&svc, name, &format!("CREATE COLLECTION {name}")).await;
        let made = svc
            .insert_record(name, None, obj(&[("id", s("x1")), ("name", s("a"))]))
            .await
            .expect("inserts");
        svc.begin_transaction(TxAccess::ReadWrite)
            .await
            .expect("begins");
        let open = |e: Result<(), StudioError>| {
            assert!(matches!(e, Err(StudioError::TransactionOpen)), "{e:?}");
        };
        open(
            svc.insert_record(name, None, obj(&[("id", s("x2"))]))
                .await
                .map(|_| ()),
        );
        open(
            svc.update_record(
                name,
                "x1",
                made.revision,
                obj(&[("id", s("x1")), ("name", s("b"))]),
            )
            .await
            .map(|_| ()),
        );
        open(svc.delete_record(name, "x1", made.revision).await);
        let text = StudioError::TransactionOpen.to_string();
        assert!(text.contains("commit") && text.contains("roll"), "{text}");
        svc.rollback_transaction().await.expect("rolls back");
        assert_eq!(svc.record(name, "x1").await.expect("reads"), made);
        svc.delete_record(name, "x1", made.revision)
            .await
            .expect("deletes");
    }

    /// A switch that waits on the server when a save starts is refused,
    /// and the save lands in the database it started on. A switch while a
    /// statement runs is refused too.
    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_a_save_keeps_its_database_through_a_switch() {
        use crate::services::connection_service::ConnectionService;
        use crate::services::workbench_data::WorkbenchData;
        use std::future::Future;
        use std::task::Poll;
        let svc = live().await;
        let (t, db2) = ("hd7_switch", "hd7_db2");
        let here = svc.client(None).expect("a client");
        let _ = here.query(&format!("CREATE DATABASE {db2}")).await;
        fresh(&svc, t, &format!("CREATE COLLECTION {t}")).await;
        let there = svc.client(Some(db2)).expect("a client");
        for sql in [
            format!("CREATE COLLECTION IF NOT EXISTS {t}"),
            format!("DELETE FROM {t}"),
        ] {
            there.query(&sql).await.expect("seeds the other database");
        }
        let mut switch = std::pin::pin!(svc.select_database(db2));
        let polled = std::future::poll_fn(|cx| Poll::Ready(switch.as_mut().poll(cx))).await;
        assert!(polled.is_pending(), "the switch waits on the server");
        let row = obj(&[("id", s("a")), ("n", Value::Integer(1))]);
        let mut save = std::pin::pin!(svc.insert_record(t, Some("a"), row));
        let polled = std::future::poll_fn(|cx| Poll::Ready(save.as_mut().poll(cx))).await;
        assert!(polled.is_pending(), "the save waits on the server");
        let switched = switch.await;
        assert!(
            matches!(&switched, Err(StudioError::Refused { reason }) if reason.contains("save")),
            "{switched:?}"
        );
        save.await.expect("saves");
        let database = svc.session.borrow().as_ref().map(|s| s.database.clone());
        assert_eq!(database.as_deref(), Some("default"));
        svc.record(t, "a")
            .await
            .expect("in the database it started on");
        let elsewhere = there
            .query(&format!("SELECT id FROM {t}"))
            .await
            .expect("reads");
        assert!(elsewhere.rows.is_empty(), "{:?}", elsewhere.rows);
        // A statement the Query view sent holds the session the same way.
        let query = crate::models::workbench::QueryRequest {
            sql: format!("SELECT id FROM {t}"),
            params: Vec::new(),
            database: String::new(),
            page: 0,
            page_size: 10,
        };
        let mut run = std::pin::pin!(svc.run_query(&query));
        let polled = std::future::poll_fn(|cx| Poll::Ready(run.as_mut().poll(cx))).await;
        assert!(polled.is_pending(), "the statement waits on the server");
        let switched = svc.select_database(db2).await;
        assert!(
            matches!(&switched, Err(StudioError::Refused { reason }) if reason.contains("statement")),
            "{switched:?}"
        );
        let page = run.await.expect("runs");
        assert_eq!(
            page.result.total_rows, 1,
            "the row of the database it ran on"
        );
        let database = svc.session.borrow().as_ref().map(|s| s.database.clone());
        assert_eq!(database.as_deref(), Some("default"));
    }

    /// The access read runs every step on the client it started with: a
    /// switch while it waits does not change the database it reads.
    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_access_reads_on_the_client_it_started_with() {
        use std::future::Future;
        use std::task::Poll;
        let svc = live().await;
        let t = "hd7_access";
        fresh(&svc, t, &format!("CREATE COLLECTION {t}")).await;
        let mut access = std::pin::pin!(svc.collection_access(t));
        let polled = std::future::poll_fn(|cx| Poll::Ready(access.as_mut().poll(cx))).await;
        assert!(polled.is_pending(), "the read waits on the server");
        // A switch the read did not see, to a database that does not exist.
        if let Some(s) = svc.session.borrow_mut().as_mut() {
            s.database = "hd7_nowhere".into();
        }
        let read = access.await;
        assert!(read.is_ok(), "{read:?}");
    }

    /// 0.7.0 takes record writes to a materialized view, and the next
    /// REFRESH replaces them (checked live). The Explorer writes none.
    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_a_materialized_view_is_read_only() {
        let svc = live().await;
        let c = svc.client(None).expect("a client");
        let (src, mv) = ("hd7_mvsrc", "hd7_mv");
        c.query(&format!("DROP MATERIALIZED VIEW IF EXISTS {mv}"))
            .await
            .expect("drops");
        fresh(&svc, src, &format!("CREATE COLLECTION {src}")).await;
        for sql in [
            format!("INSERT INTO {src} (id, n) VALUES ('a', 1)"),
            format!("CREATE MATERIALIZED VIEW {mv} ON {src} AS SELECT id, n FROM {src}"),
            format!("REFRESH MATERIALIZED VIEW {mv}"),
        ] {
            c.query(&sql).await.expect("seeds");
        }
        let access = svc.collection_access(mv).await.expect("access");
        assert!(access.read.allowed());
        for g in [&access.create, &access.update, &access.delete] {
            assert!(
                matches!(g, Grant::Denied(Denial::Policy(why)) if why.contains("REFRESH")),
                "{g:?}"
            );
        }
        let read = svc.record(mv, "a").await.expect("reads");
        let refused = |r: Result<(), StudioError>| {
            assert!(
                matches!(&r, Err(StudioError::Refused { reason }) if reason.contains("materialized view")),
                "{r:?}"
            );
        };
        let row = obj(&[("id", s("b")), ("n", Value::Integer(2))]);
        refused(svc.insert_record(mv, None, row).await.map(|_| ()));
        let edit = obj(&[("id", s("a")), ("n", Value::Integer(5))]);
        refused(
            svc.update_record(mv, "a", read.revision, edit)
                .await
                .map(|_| ()),
        );
        refused(svc.delete_record(mv, "a", read.revision).await);
        assert_eq!(svc.record(mv, "a").await.expect("reads"), read);
        let source = svc.collection_access(src).await.expect("access");
        assert!(source.create.allowed() && source.update.allowed());
    }

    #[test]
    fn a_guard_the_server_does_not_match_is_named() {
        let text = unmatched("c", "r1", &["u".into(), "name".into()]).to_string();
        assert!(
            text.contains("`u`, `name`") && text.contains("Nothing was written"),
            "{text}"
        );
        assert!(unmatched("c", "r1", &[]).to_string().contains("its key"));
    }

    #[test]
    fn an_insert_the_server_does_not_return_says_it_landed() {
        let text = inserted_unseen("c").to_string();
        assert!(
            text.contains("was inserted") && text.contains("Refresh"),
            "{text}"
        );
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_explorer_spatial_bbox_filters_and_counts() {
        let svc = live().await;
        let name = "studio_probe_x_rec_sp";
        fresh(&svc, name, &format!("CREATE COLLECTION {name} (id BIGINT PRIMARY KEY, geom GEOMETRY SPATIAL_INDEX) WITH (engine='spatial')")).await;
        for (id, lon, lat) in [(1, -73.98, 40.74), (2, -74.0, 40.7), (3, 2.35, 48.85)] {
            let geo = format!("{{\"type\":\"Point\",\"coordinates\":[{lon},{lat}]}}");
            svc.insert_record(
                name,
                None,
                obj(&[("id", Value::Integer(id)), ("geom", s(&geo))]),
            )
            .await
            .expect("insert");
        }
        let mut q = RecordQuery::new(10);
        assert_eq!(svc.records(name, &q).await.expect("all").total, 3);
        q.bbox = Bbox::parse("-74.5, 40, -73.5, 41").ok();
        let hit = svc.records(name, &q).await.expect("bbox");
        assert_eq!(hit.total, 2);
        assert_eq!(hit.rows.len(), 2);
    }
}
