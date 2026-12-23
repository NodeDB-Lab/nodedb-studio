//! Real HTTP client and `AuthData` impl for the optional `nodedb-auth` service.

pub mod client;
pub mod client_sso;
pub mod dto;
pub mod dto_ops;
pub mod http_error;
pub mod impersonation;
pub mod impl_trait;
pub mod jwt;
pub mod metrics;
pub mod tokens;

pub use client::AuthApiClient;
#[cfg(test)]
mod tests;
