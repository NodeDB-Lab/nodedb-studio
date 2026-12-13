//! Vector on a NodeDB 0.7 server: the vector fields and an index's status
//! (`vector::catalog`), and the search and its record reads
//! (`vector::search`). Each read runs on one client from start to end.
//!
//! The server offers no sample of an index, so a projection returns
//! `Unsupported` and `state::caps::vector` hides the Projection tab.

use async_trait::async_trait;

use crate::models::vector::index::IndexStatus;
use crate::models::vector::projection::{Projection, ProjectionRequest};
use crate::models::vector::{NeighborRequest, NeighborResult, VectorRecord, VectorSetup};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::vector::{catalog, search};
use crate::services::vector_data::VectorData;

#[async_trait(?Send)]
impl VectorData for NodeDbConnectionService {
    async fn vector_setup(&self) -> Result<VectorSetup, StudioError> {
        let c = self.client(None)?;
        catalog::setup(&c).await
    }

    async fn vector_record(
        &self,
        collection: &str,
        field: &str,
        id: &str,
    ) -> Result<VectorRecord, StudioError> {
        let c = self.client(None)?;
        search::record(&c, collection, field, id).await
    }

    async fn vector_search(
        &self,
        request: &NeighborRequest,
    ) -> Result<NeighborResult, StudioError> {
        let c = self.client(None)?;
        search::search(&c, request).await
    }

    async fn vector_project(
        &self,
        _request: &ProjectionRequest,
    ) -> Result<Projection, StudioError> {
        Err(StudioError::Unsupported {
            what: "NodeDB 0.7.0 has no statement that samples a vector index".to_string(),
        })
    }

    async fn vector_index_status(
        &self,
        collection: &str,
        field: &str,
    ) -> Result<IndexStatus, StudioError> {
        let c = self.client(None)?;
        catalog::status(&c, collection, field).await
    }
}
