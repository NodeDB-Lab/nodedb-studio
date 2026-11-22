//! Timeseries over NodeDB 0.6.2: the catalog and the chart read, Studio's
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
        "backfill jobs: NodeDB 0.6.2 has no backfill statement, job, checkpoint or history. A new rollup folds the stored rows once, and REFRESH folds late ones",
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
        self.dash(|d, db| Ok(d.list(db)))
    }

    async fn dashboard(&self, id: &str) -> Result<Dashboard, StudioError> {
        self.dash(|d, db| d.get(db, id))
    }

    async fn save_dashboard(&self, doc: &Dashboard) -> Result<Dashboard, StudioError> {
        self.dash(|d, db| d.save(db, doc))
    }

    async fn save_dashboard_as(
        &self,
        name: &str,
        doc: &Dashboard,
    ) -> Result<Dashboard, StudioError> {
        self.dash(|d, db| d.save_as(db, name, doc))
    }

    async fn rename_dashboard(
        &self,
        id: &str,
        revision: u64,
        name: &str,
    ) -> Result<Dashboard, StudioError> {
        self.dash(|d, db| d.rename(db, id, revision, name))
    }

    async fn duplicate_dashboard(&self, id: &str) -> Result<Dashboard, StudioError> {
        self.dash(|d, db| d.duplicate(db, id))
    }

    async fn delete_dashboard(&self, id: &str) -> Result<(), StudioError> {
        self.dash(|d, db| d.delete(db, id))
    }

    async fn lifecycle(&self, _collection: &str) -> Result<Lifecycle, StudioError> {
        Err(StudioError::NotConnected)
    }

    async fn review_lifecycle(
        &self,
        _collection: &str,
        _changes: &[LifecycleChange],
    ) -> Result<ChangeReview, StudioError> {
        Err(StudioError::NotConnected)
    }

    async fn apply_lifecycle(
        &self,
        _collection: &str,
        _changes: &[LifecycleChange],
        _reviewed: u64,
    ) -> Result<Receipt, StudioError> {
        Err(StudioError::NotConnected)
    }

    async fn rollup_runs(
        &self,
        _collection: &str,
        _rollup: &str,
    ) -> Result<Vec<RollupRun>, StudioError> {
        Err(no_source(
            "a rollup's refresh history: NodeDB 0.6.2 runs REFRESH to its end and keeps no record of it",
        ))
    }

    async fn refresh_rollup(
        &self,
        _collection: &str,
        _rollup: &str,
    ) -> Result<Receipt, StudioError> {
        Err(StudioError::NotConnected)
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
