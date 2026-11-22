//! Materialized views against a NodeDB 0.6.2 server.
//!
//! Wired: the list, a page of rows, and a manual refresh. NodeDB keeps no
//! refresh history, and has no read path and no REFRESH for a streaming
//! view: those return `Unsupported`.
//!
//! A non-streaming view is also a plain collection of the same name, and
//! `SHOW COLLECTIONS` lists it as one. Its rows are read like any
//! collection's. REFRESH empties that collection and inserts every row
//! again, so a reader can see it empty or part filled meanwhile. A refresh
//! is refused while a Query transaction is open, and needs a write right
//! on the view's collection, which Studio checks before it sends one.

use async_trait::async_trait;
use nodedb_client::NodeDb;
use nodedb_types::Value;

use crate::models::format::{date_second, thousands};
use crate::models::matviews::{
    MaterializedView, RefreshPolicy, RefreshRun, RefreshStatus, Trigger, ViewRows,
};
use crate::services::error::StudioError;
use crate::services::matview_data::MatViewData;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::jobs::write::unanswered;
use crate::services::nodedb::matviews::decode;
use crate::services::nodedb::sql::ident;

fn unavailable(what: &str) -> StudioError {
    StudioError::Unsupported {
        what: format!("NodeDB 0.6.2 {what}"),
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

impl NodeDbConnectionService {
    async fn listed_views(&self) -> Result<Vec<MaterializedView>, StudioError> {
        let database = {
            let session = self.session.borrow();
            let s = session.as_ref().ok_or(StudioError::NotConnected)?;
            s.database.clone()
        };
        decode::views(&self.table("SHOW MATERIALIZED VIEWS").await?, &database)
    }

    /// The view `name`, or `UnknownObject` when the server lists none.
    async fn listed_view(&self, name: &str) -> Result<MaterializedView, StudioError> {
        self.listed_views()
            .await?
            .into_iter()
            .find(|v| v.name == name)
            .ok_or_else(|| StudioError::UnknownObject {
                kind: "materialized view",
                id: name.to_string(),
            })
    }

    async fn view_count(&self, name: &str) -> Result<u64, StudioError> {
        let sql = format!("SELECT count(*) AS n FROM {}", ident(name, "view")?);
        decode::count(&self.client(None)?.query(&sql).await?)
    }
}

#[async_trait(?Send)]
impl MatViewData for NodeDbConnectionService {
    async fn materialized_views(&self) -> Result<Vec<MaterializedView>, StudioError> {
        self.listed_views().await
    }

    async fn view_rows(
        &self,
        view: &str,
        page: usize,
        page_size: usize,
    ) -> Result<ViewRows, StudioError> {
        let name = ident(view, "view")?;
        if !self.listed_view(name).await?.rows_reported {
            return Err(unavailable("has no way to read a streaming view's rows"));
        }
        // ponytail: the count and the page are two reads, so a refresh in
        // between can make them disagree. One statement cannot return both.
        let total = self.view_count(name).await?;
        let size = page_size.max(1);
        let sql = format!("SELECT * FROM {name} ORDER BY \"id\" ASC LIMIT $1 OFFSET $2");
        let result = self
            .client(None)?
            .execute_sql(&sql, &[int(size), int(page.saturating_mul(size))])
            .await?;
        decode::rows(&result, total, page, size)
    }

    async fn refresh_history(&self, _view: &str) -> Result<Vec<RefreshRun>, StudioError> {
        Err(unavailable("keeps no refresh history"))
    }

    async fn refresh_view(&self, view: &str) -> Result<RefreshRun, StudioError> {
        self.outside_tx()?;
        let name = ident(view, "view")?;
        if self.listed_view(name).await?.policy == RefreshPolicy::Streaming {
            return Err(unavailable(
                "has no REFRESH for a streaming view: the server keeps it current",
            ));
        }
        let access = self.access_of(name).await?;
        if !access.create.allowed() {
            return Err(StudioError::PermissionDenied {
                privilege: "Write",
                collection: name.to_string(),
            });
        }
        let at = now();
        let sent = self
            .client(None)?
            .query(&format!("REFRESH MATERIALIZED VIEW {name}"))
            .await
            .map_err(StudioError::from);
        match sent {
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
        let detail = match self.view_count(name).await {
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
}
