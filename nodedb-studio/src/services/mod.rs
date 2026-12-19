//! Service traits at the backend seam. Two impls: `nodedb` (the NodeDB client,
//! the default) and `mock` (sample data, chosen with
//! `NODEDB_STUDIO_BACKEND=mock`, and the only one screenshots use).

pub mod admin_data;
pub mod async_state;
pub mod auth_data;
pub mod backend;
pub mod cluster_data;
pub mod connection_service;
pub mod decode;
pub mod designer_data;
pub mod error;
pub mod explorer_data;
pub mod feed_data;
pub mod graph_data;
pub mod is_empty;
pub mod job_data;
pub mod listen_data;
pub mod matview_data;
pub mod mock;
pub mod mock_behavior;
pub mod nodedb;
pub mod push_data;
pub mod search_data;
pub mod spatial_data;
pub mod sync_data;
pub mod timeseries_data;
pub mod topic_data;
pub mod transfer_data;
pub mod vector_data;
pub mod workbench_data;

pub use mock::MockConnectionService;
