//! Materialized views against a NodeDB 0.7.0 server.
//!
//! Wired: the list, a page of rows, and a manual refresh. NodeDB keeps no
//! refresh history, and has no read path and no REFRESH for a streaming
//! view: those return `Unsupported`.
//!
//! A non-streaming view is also a plain collection of the same name, and
//! `SHOW COLLECTIONS` lists it as one. Its rows are read like any
//! collection's. REFRESH empties that collection and inserts every row
//! again, so a reader can see it empty or part filled meanwhile. A refresh
//! is refused while a Query transaction is open. The server runs the view's
//! query as the caller, so Studio sends a refresh only for a superuser, a
//! tenant administrator, or the view's owner.

use async_trait::async_trait;
use nodedb_client::{NativeClient, NodeDb};
use nodedb_types::Value;

use crate::models::format::{date_second, thousands};
use crate::models::matviews::{
    MaterializedView, RefreshPolicy, RefreshRun, RefreshStatus, Trigger, ViewRows,
};
use crate::services::error::StudioError;
use crate::services::matview_data::MatViewData;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::admin::access;
use crate::services::nodedb::explorer::records::table;
use crate::services::nodedb::jobs::write::{listed_in, unanswered};
use crate::services::nodedb::matviews::decode;
use crate::services::nodedb::sql::ident;

fn unavailable(what: &str) -> StudioError {
    StudioError::Unsupported {
        what: format!("NodeDB 0.7.0 {what}"),
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

fn int(n: usize) -> Value {
    Value::Integer(i64::try_from(n).unwrap_or(i64::MAX))
}

async fn listed_views(
    c: &NativeClient,
    database: &str,
) -> Result<Vec<MaterializedView>, StudioError> {
    decode::views(&table(c, "SHOW MATERIALIZED VIEWS").await?, database)
}

/// The view `name`, or `UnknownObject` when the server lists none.
async fn listed_view(
    c: &NativeClient,
    database: &str,
    name: &str,
) -> Result<MaterializedView, StudioError> {
    listed_views(c, database)
        .await?
        .into_iter()
        .find(|v| v.name == name)
        .ok_or_else(|| StudioError::UnknownObject {
            kind: "materialized view",
            id: name.to_string(),
        })
}

async fn view_count(c: &NativeClient, name: &str) -> Result<u64, StudioError> {
    let sql = format!("SELECT count(*) AS n FROM {}", ident(name, "view")?);
    decode::count(&c.query(&sql).await?)
}

/// Refuse a refresh unless the caller is a superuser, a tenant
/// administrator, or the owner of view `name`.
fn may_refresh(admin: bool, user: &str, owner: &str, name: &str) -> Result<(), StudioError> {
    if admin || user == owner {
        return Ok(());
    }
    Err(StudioError::Refused {
        reason: format!(
            "Only a superuser, a tenant administrator or the owner of {name} ({owner}) can refresh it from Studio. NodeDB runs the view's query as you, so row-level security on its source can leave the view holding only the rows you can see, for every reader."
        ),
    })
}

/// Refresh `name` on `c`, after Studio's checks.
async fn refresh(c: &NativeClient, database: &str, name: &str) -> Result<RefreshRun, StudioError> {
    let shown = table(c, "SHOW MATERIALIZED VIEWS").await?;
    let view = decode::views(&shown, database)?
        .into_iter()
        .find(|v| v.name == name)
        .ok_or_else(|| StudioError::UnknownObject {
            kind: "materialized view",
            id: name.to_string(),
        })?;
    if view.policy == RefreshPolicy::Streaming {
        return Err(unavailable(
            "has no REFRESH for a streaming view: the server keeps it current",
        ));
    }
    let session = table(c, "SHOW SESSION").await?;
    may_refresh(
        access::session(&session)?.admin,
        &decode::user(&session)?,
        &decode::owner(&shown, name)?,
        name,
    )?;
    let at = now();
    let sent = c.query(&format!("REFRESH MATERIALIZED VIEW {name}")).await;
    match sent.map_err(StudioError::from) {
        Err(e) if unanswered(&e) => {
            return Err(StudioError::Refused {
                reason: format!(
                    "The outcome of refreshing {name} is unknown: {e}. The refresh can have finished, stopped part way, or still be running, so the view can be empty or part filled. Read its rows before you refresh again."
                ),
            });
        }
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    // The refresh returns no count: read what the view holds now.
    let detail = match view_count(c, name).await {
        Ok(n) => format!("The view holds {} rows", thousands(n)),
        Err(e) => format!("Studio could not count the rows afterwards: {e}"),
    };
    Ok(RefreshRun {
        id: format!("{name}@{at}"),
        at: date_second(at, 0),
        status: RefreshStatus::Completed,
        detail,
        started_by: Trigger::Manual,
        error: None,
    })
}

#[async_trait(?Send)]
impl MatViewData for NodeDbConnectionService {
    async fn materialized_views(&self) -> Result<Vec<MaterializedView>, StudioError> {
        let (c, database) = self.here()?;
        listed_views(&c, &database).await
    }

    async fn view_rows(
        &self,
        view: &str,
        page: usize,
        page_size: usize,
    ) -> Result<ViewRows, StudioError> {
        let (c, database) = self.here()?;
        let name = ident(listed_in(view, &database)?, "view")?;
        if !listed_view(&c, &database, name).await?.rows_reported {
            return Err(unavailable("has no way to read a streaming view's rows"));
        }
        // ponytail: the count and the page are two reads, so a refresh in
        // between can make them disagree. One statement cannot return both.
        let total = view_count(&c, name).await?;
        let size = page_size.max(1);
        let sql = format!("SELECT * FROM {name} ORDER BY \"id\" ASC LIMIT $1 OFFSET $2");
        let result = c
            .execute_sql(&sql, &[int(size), int(page.saturating_mul(size))])
            .await?;
        decode::rows(&result, total, page, size)
    }

    async fn refresh_history(&self, _view: &str) -> Result<Vec<RefreshRun>, StudioError> {
        Err(unavailable("keeps no refresh history"))
    }

    /// Holds the write guard from start to end: no BEGIN, connect or
    /// database switch runs meanwhile. Refused while a Query transaction is
    /// open, and ends at the answer limit.
    async fn refresh_view(&self, view: &str) -> Result<RefreshRun, StudioError> {
        let _write = self.outside_tx()?;
        let (c, database) = self.here()?;
        let name = ident(listed_in(view, &database)?, "view")?;
        self.limited(refresh(&c, &database, name)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::workbench::TxAccess;
    use crate::services::nodedb::service::{live, live_as};
    use crate::services::workbench_data::WorkbenchData;

    /// NodeDB runs a view's query as the caller, so row-level security on
    /// its source can fill a shared view with one user's rows.
    #[test]
    fn only_an_admin_or_the_owner_may_refresh() {
        assert!(may_refresh(true, "bob", "alice", "v").is_ok());
        assert!(may_refresh(false, "alice", "alice", "v").is_ok());
        let refused = may_refresh(false, "bob", "alice", "v");
        assert!(
            matches!(&refused, Err(StudioError::Refused { reason }) if reason.contains("owner of v (alice)") && reason.contains("row-level security")),
            "{refused:?}"
        );
    }

    #[tokio::test]
    async fn refresh_history_is_unsupported_without_a_session() {
        let svc = NodeDbConnectionService::default();
        assert!(matches!(
            svc.refresh_history("v").await,
            Err(StudioError::Unsupported { .. })
        ));
        assert!(matches!(
            svc.materialized_views().await,
            Err(StudioError::NotConnected)
        ));
    }

    async fn run(svc: &NodeDbConnectionService, sql: &str) {
        // Fails when the object exists from an earlier run: that is fine.
        let _ = svc.client(None).expect("a session").query(sql).await;
    }

    /// A source with three rows, a view over it, an aggregate view, and a
    /// streaming view over a change stream of the source.
    async fn seed(svc: &NodeDbConnectionService) {
        run(svc, "CREATE COLLECTION jb7_src").await;
        run(
            svc,
            "UPSERT INTO jb7_src (id, n, s) VALUES ('a1', 1, 'x'), ('a2', 2, 'y'), ('a3', 3, 'z')",
        )
        .await;
        run(
            svc,
            "CREATE MATERIALIZED VIEW jb7_mv ON jb7_src AS SELECT id, n FROM jb7_src",
        )
        .await;
        run(svc, "CREATE CHANGE STREAM jb7_cs ON jb7_src").await;
        run(svc, "CREATE MATERIALIZED VIEW jb7_smv STREAMING AS SELECT n, count(*) AS c FROM jb7_cs GROUP BY n").await;
    }

    #[tokio::test]
    #[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
    async fn live_matviews_list_refresh_and_read_rows() {
        let svc = live().await;
        seed(&svc).await;
        let views = svc.materialized_views().await.expect("lists");
        let names: Vec<_> = views.iter().map(|v| v.name.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted, "sorted by name");
        let mv = views.iter().find(|v| v.name == "jb7_mv").expect("the view");
        assert_eq!(mv.policy, RefreshPolicy::Full);
        assert_eq!(mv.definition.as_deref(), Some("SELECT id, n FROM jb7_src"));
        assert!(mv.rows_reported);
        assert_eq!(
            (&mv.watermark, mv.lag_secs, &mv.dependencies),
            (&None, None, &None)
        );
        let smv = views
            .iter()
            .find(|v| v.name == "jb7_smv")
            .expect("the streaming view");
        assert_eq!(smv.policy, RefreshPolicy::Streaming);
        assert_eq!(smv.definition, None);
        assert!(!smv.rows_reported);

        let run = svc.refresh_view("default/jb7_mv").await.expect("refreshes");
        assert_eq!(run.detail, "The view holds 3 rows");
        assert_eq!(run.started_by, Trigger::Manual);
        let first = svc.view_rows("default/jb7_mv", 0, 2).await.expect("reads");
        assert_eq!(first.total, 3);
        let keys: Vec<_> = first.rows.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(keys, ["a1", "a2"]);
        let cols: Vec<_> = first
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.numeric))
            .collect();
        assert_eq!(cols, [("id", false), ("n", true)]);
        let last = svc.view_rows("default/jb7_mv", 1, 2).await.expect("reads");
        assert_eq!(last.rows.len(), 1);
        assert_eq!(last.rows[0].1, ["a3", "3"]);

        assert!(matches!(
            svc.view_rows("default/jb7_smv", 0, 10).await,
            Err(StudioError::Unsupported { .. })
        ));
        assert!(matches!(
            svc.refresh_view("default/jb7_smv").await,
            Err(StudioError::Unsupported { .. })
        ));
        assert!(matches!(
            svc.refresh_view("default/jb7_nosuch").await,
            Err(StudioError::UnknownObject { .. })
        ));
        assert!(matches!(
            svc.view_rows("default/jb7_nosuch", 0, 10).await,
            Err(StudioError::UnknownObject { .. })
        ));
    }

    /// A reader's refresh stops at Studio's access check, a writer's goes
    /// through, and none runs inside a Query transaction.
    #[tokio::test]
    #[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
    async fn live_matviews_refresh_needs_an_admin_or_the_owner_and_no_transaction() {
        let admin = live().await;
        seed(&admin).await;
        run(
            &admin,
            "CREATE USER jb7_ro WITH PASSWORD 'jro12345' ROLE readonly",
        )
        .await;
        run(
            &admin,
            "CREATE USER jb7_rw WITH PASSWORD 'jrw12345' ROLE readwrite",
        )
        .await;
        // A writer that does not own the view is refused too.
        for (user, password) in [("jb7_ro", "jro12345"), ("jb7_rw", "jrw12345")] {
            let (svc, _) = live_as(user, password).await;
            let refused = svc.refresh_view("default/jb7_mv").await;
            assert!(
                matches!(&refused, Err(StudioError::Refused { reason }) if reason.contains("owner of jb7_mv")),
                "{user}: refused before it is sent: {refused:?}"
            );
        }

        admin
            .begin_transaction(TxAccess::ReadWrite)
            .await
            .expect("begins");
        let inside = admin.refresh_view("default/jb7_mv").await;
        admin.rollback_transaction().await.expect("rolls back");
        assert!(
            matches!(inside, Err(StudioError::TransactionOpen)),
            "{inside:?}"
        );
    }
}
