//! Live UI state: the active connection, the saved-connection registry,
//! notifications, preferences, and the workspace layout. Provided as
//! fine-grained Dioxus signals at the app root (see `crate::app`), never as
//! global statics.

pub mod admin;
pub mod auth_admin;
pub mod caps;
pub mod cluster;
pub mod connection;
pub mod connection_form;
pub mod connections_registry;
pub mod console;
pub mod dashboards;
pub mod designer;
pub mod events;
pub mod explorer;
pub mod gates;
pub mod graph;
pub mod library;
pub mod notifications;
pub mod palette;
pub mod panel_registry;
mod panel_registry_specs;
pub mod persist;
pub mod preferences;
pub mod query;
pub mod record_editor;
pub mod search;
pub mod spatial;
pub mod staged_changes;
pub mod sync;
pub mod timeseries;
pub mod ui;
pub mod vector;
pub mod workbench_records;
pub mod workspace;
