//! The mock backend, one file per domain trait.

pub mod admin;
pub mod auth;
pub mod cluster;
pub mod connection;
pub mod designer;
pub mod explorer;
pub mod feeds;
pub mod graph;
pub mod jobs;
pub mod listen;
pub mod matviews;
pub mod push;
pub mod search;
pub mod service;
pub mod spatial;
pub mod sync;
pub mod timeseries;
pub mod topics;
pub mod transfer;
pub mod vector;
pub mod workbench;

pub use service::MockConnectionService;
