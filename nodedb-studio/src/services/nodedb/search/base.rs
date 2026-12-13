//! Search on a NodeDB 0.7 server: keyword search over full-text indexes
//! (`search::run`), the index list (`search::catalog`), and the writes
//! that create and rebuild them (`search::write`).
//!
//! The server has no analyzer output, no index build history or state, and
//! no rebuild plan: those methods return `Unsupported`, and
//! `state::caps::search` hides what would show them.

use async_trait::async_trait;

use crate::models::search::analyze::{Analysis, AnalyzeRequest};
use crate::models::search::index::{BuildRun, IndexOverview, RebuildPlan, RunHistory};
use crate::models::search::{SearchRequest, SearchResult, SearchSetup};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::search::{catalog, run};
use crate::services::search_data::SearchData;

fn unsupported(what: &str) -> StudioError {
    StudioError::Unsupported {
        what: format!("NodeDB 0.7.0 {what}"),
    }
}

#[async_trait(?Send)]
impl SearchData for NodeDbConnectionService {
    async fn search_setup(&self) -> Result<SearchSetup, StudioError> {
        let c = self.client(None)?;
        catalog::setup(&c).await
    }

    async fn search_run(&self, request: &SearchRequest) -> Result<SearchResult, StudioError> {
        let c = self.client(None)?;
        run::search(&c, request).await
    }

    async fn search_analyze(&self, _request: &AnalyzeRequest) -> Result<Analysis, StudioError> {
        Err(unsupported(
            "has no statement that shows an analyzer's tokens",
        ))
    }

    async fn search_indexes(&self, collection: &str) -> Result<IndexOverview, StudioError> {
        let c = self.client(None)?;
        catalog::overview(&c, collection).await
    }

    async fn search_build_history(&self, _index: &str) -> Result<RunHistory, StudioError> {
        Err(unsupported("keeps no index build history"))
    }

    async fn search_build_run(&self, _id: &str) -> Result<BuildRun, StudioError> {
        Err(unsupported("keeps no index build history"))
    }

    async fn search_rebuild_plan(&self, _index: &str) -> Result<RebuildPlan, StudioError> {
        Err(unsupported("has no rebuild plan"))
    }

    async fn search_start_rebuild(
        &self,
        _index: &str,
        _target_revision: u32,
    ) -> Result<BuildRun, StudioError> {
        Err(unsupported("runs no rebuild job"))
    }

    async fn search_create_index(
        &self,
        collection: &str,
        field: &str,
    ) -> Result<IndexOverview, StudioError> {
        self.create_index(collection, field).await
    }

    async fn search_reindex(&self, collection: &str) -> Result<IndexOverview, StudioError> {
        self.reindex(collection).await
    }
}
