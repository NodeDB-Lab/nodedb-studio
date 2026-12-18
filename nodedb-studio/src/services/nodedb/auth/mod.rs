//! Real HTTP client and `AuthData` impl for the optional `nodedb-auth` service.

pub mod client;
pub mod dto;
pub mod dto_ops;
pub mod impl_trait;
pub mod metrics;

pub use client::AuthApiClient;
