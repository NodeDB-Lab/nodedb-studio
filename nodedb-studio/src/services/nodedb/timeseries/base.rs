//! Timeseries over NodeDB 0.7.0: the catalog and the chart read, Studio's
//! own dashboards, and the lifecycle of a collection. Backfill and refresh
//! history have no source on the server.

use async_trait::async_trait;

use crate::models::timeseries::backfill::{BackfillPreview, BackfillRun, BackfillSpec};
use crate::models::timeseries::dashboard::{Dashboard, DashboardSummary};
use crate::models::timeseries::lifecycle::{
    ChangeReview, Lifecycle, LifecycleChange, Receipt, RollupRun,
};
use crate::models::timeseries::{ExploreQuery, ExploreResult, TimeCatalog};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::timeseries_data::TimeseriesData;

fn no_source(what: &str) -> StudioError {
    StudioError::Unsupported {
        what: what.to_string(),
    }
}

fn no_backfill() -> StudioError {
    no_source(
        "backfill jobs: NodeDB 0.7.2 has no backfill statement, job, checkpoint or history. A new rollup folds the stored rows once, and REFRESH folds late ones",
    )
}

#[async_trait(?Send)]
impl TimeseriesData for NodeDbConnectionService {
    async fn time_sources(&self) -> Result<TimeCatalog, StudioError> {
        self.ts_sources().await
    }

    async fn explore(&self, query: &ExploreQuery) -> Result<ExploreResult, StudioError> {
        self.ts_explore(query).await
    }

    async fn dashboards(&self) -> Result<Vec<DashboardSummary>, StudioError> {
        self.read_shelf(|s, db| Ok(s.dashboards.list(db))).await
    }

    async fn dashboard(&self, id: &str) -> Result<Dashboard, StudioError> {
        let id = id.to_string();
        self.read_shelf(move |s, db| s.dashboards.get(db, &id))
            .await
    }

    async fn save_dashboard(&self, doc: &Dashboard) -> Result<Dashboard, StudioError> {
        let doc = doc.clone();
        self.change_shelf(move |s, db| s.dashboards.save(db, &doc))
            .await
    }

    async fn save_dashboard_as(
        &self,
        name: &str,
        doc: &Dashboard,
    ) -> Result<Dashboard, StudioError> {
        let (name, doc) = (name.to_string(), doc.clone());
        self.change_shelf(move |s, db| s.dashboards.save_as(db, &name, &doc))
            .await
    }

    async fn rename_dashboard(
        &self,
        id: &str,
        revision: u64,
        name: &str,
    ) -> Result<Dashboard, StudioError> {
        let (id, name) = (id.to_string(), name.to_string());
        self.change_shelf(move |s, db| s.dashboards.rename(db, &id, revision, &name))
            .await
    }

    async fn duplicate_dashboard(&self, id: &str) -> Result<Dashboard, StudioError> {
        let id = id.to_string();
        self.change_shelf(move |s, db| s.dashboards.duplicate(db, &id))
            .await
    }

    async fn delete_dashboard(&self, id: &str) -> Result<(), StudioError> {
        let id = id.to_string();
        self.change_shelf(move |s, db| s.dashboards.delete(db, &id))
            .await
    }

    async fn lifecycle(&self, collection: &str) -> Result<Lifecycle, StudioError> {
        self.ts_lifecycle(collection).await
    }

    async fn review_lifecycle(
        &self,
        collection: &str,
        changes: &[LifecycleChange],
    ) -> Result<ChangeReview, StudioError> {
        self.ts_review(collection, changes).await
    }

    async fn apply_lifecycle(
        &self,
        collection: &str,
        changes: &[LifecycleChange],
        reviewed: u64,
    ) -> Result<Receipt, StudioError> {
        self.ts_apply(collection, changes, reviewed).await
    }

    async fn rollup_runs(
        &self,
        _collection: &str,
        _rollup: &str,
    ) -> Result<Vec<RollupRun>, StudioError> {
        Err(no_source(
            "a rollup's refresh history: NodeDB 0.7.2 runs REFRESH to its end and keeps no record of it",
        ))
    }

    async fn refresh_rollup(&self, collection: &str, rollup: &str) -> Result<Receipt, StudioError> {
        self.ts_refresh(collection, rollup).await
    }

    async fn backfill_preview(&self, _spec: &BackfillSpec) -> Result<BackfillPreview, StudioError> {
        Err(no_backfill())
    }

    async fn start_backfill(
        &self,
        _spec: &BackfillSpec,
        _preview_revision: &str,
        _key: &str,
    ) -> Result<BackfillRun, StudioError> {
        Err(no_backfill())
    }

    async fn resume_backfill(&self, _id: &str) -> Result<BackfillRun, StudioError> {
        Err(no_backfill())
    }

    async fn backfill_runs(&self, _target: Option<&str>) -> Result<Vec<BackfillRun>, StudioError> {
        Err(no_backfill())
    }
}
