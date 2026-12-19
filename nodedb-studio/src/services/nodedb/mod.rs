//! The real-client backend, one file per domain trait.

pub mod admin;
pub mod auth;
pub mod client;
pub mod cluster;
pub mod connection;
pub mod designer;
pub mod explorer;
pub mod feeds;
pub mod graph;
pub mod jobs;
pub mod library;
pub mod listen;
pub mod matviews;
pub mod push;
pub mod saved;
pub mod search;
pub mod service;
pub mod spatial;
pub mod sql;
pub mod sync;
pub mod timeseries;
pub mod topics;
pub mod transfer;
pub mod vector;
pub mod workbench;

pub use service::NodeDbConnectionService;
