//! The active connection and its capabilities.
//!
//! Identity in NodeDB-Studio is per-connection, NOT global. There is no
//! "Studio account": switching connections swaps the person, NodeDB user,
//! role, avatar letter, and the capability flags that reshape the shell.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::services::error::StudioError;
use crate::state::caps::timeseries::TimeseriesCaps;

/// A single capability flag, used both as the struct fields below and as a
/// key for the mockup's `data-cap` hide/show behavior and notification gating.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Capability {
    Graph,
    Vector,
    Events,
    Timeseries,
    Spatial,
    Search,
    Sync,
    Cluster,
    Readonly,
}

/// What the active connection's credentials can see and do. Sidebar entries
/// render conditionally on these flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub graph: bool,
    pub vector: bool,
    /// Change feeds, topics, notifications, and scheduled jobs.
    pub events: bool,
    pub timeseries: bool,
    pub spatial: bool,
    /// Full-text and hybrid search.
    pub search: bool,
    /// Lite devices synchronize with this Origin.
    pub sync: bool,
    /// The Cluster page: the login can read the cluster views.
    pub cluster: bool,
    /// Current credentials cannot write.
    pub readonly: bool,
    // The flags below default to true on load: a saved profile written before
    // they existed came from the mock, which offers everything.
    /// The server numbers each record's revisions, so a user can read them.
    #[serde(default = "yes")]
    pub record_revisions: bool,
    /// `BEGIN READ ONLY` really refuses writes.
    #[serde(default = "yes")]
    pub read_only_transactions: bool,
    /// The server can describe and slice an array.
    #[serde(default = "yes")]
    pub arrays: bool,
    /// The server lists backups: the Admin Backups tab.
    #[serde(default = "yes")]
    pub backups: bool,
    /// The server lists its config: the Admin Config tab.
    #[serde(default = "yes")]
    pub config: bool,
    /// The server lists credentials: the Admin Credentials tab.
    #[serde(default = "yes")]
    pub credentials: bool,
    /// The server runs EXPLAIN ANALYZE: the Plan view's Analyze mode.
    #[serde(default = "yes")]
    pub explain_analyze: bool,
    /// The parts of the Timeseries pages the server can serve.
    #[serde(default = "TimeseriesCaps::all")]
    pub timeseries_caps: TimeseriesCaps,
    /// What the Vector screen can offer. `vector` turns the screen on.
    #[serde(default = "crate::state::caps::vector::VectorCaps::all")]
    pub vector_caps: crate::state::caps::vector::VectorCaps,
    /// What the Scheduled jobs and Materialized views tabs can offer.
    #[serde(default = "crate::state::caps::jobs::JobsCaps::all")]
    pub jobs: crate::state::caps::jobs::JobsCaps,
    /// Change feeds, topics and notifications: the parts of each the
    /// server can serve.
    #[serde(default = "crate::state::caps::streams::StreamsCaps::all")]
    pub streams: crate::state::caps::streams::StreamsCaps,
    /// What the Search screen can offer. `search` turns the screen on.
    #[serde(default = "crate::state::caps::search::SearchCaps::all")]
    pub search_caps: crate::state::caps::search::SearchCaps,
    /// The parts of the Cluster page the server can serve.
    #[serde(default = "crate::state::caps::cluster::ClusterCaps::all")]
    pub cluster_caps: crate::state::caps::cluster::ClusterCaps,
    /// The parts of Graph Explorer the server can serve.
    #[serde(default = "crate::state::caps::graph::GraphCaps::all")]
    pub graph_caps: crate::state::caps::graph::GraphCaps,
    /// The parts of the Spatial page the server can serve.
    #[serde(default = "crate::state::caps::spatial::SpatialCaps::all")]
    pub spatial_caps: crate::state::caps::spatial::SpatialCaps,
    /// The parts of the Designer the server can serve.
    #[serde(default = "crate::state::caps::designer::DesignerCaps::all")]
    pub designer_caps: crate::state::caps::designer::DesignerCaps,
    /// Whether an external `nodedb-auth` service URL is configured.
    #[serde(default = "yes")]
    pub auth_service: bool,
    /// Whether the server supports FCM push administration (`SHOW PUSH PROVIDERS`).
    #[serde(default = "yes")]
    pub push: bool,
}

fn yes() -> bool {
    true
}

impl Capabilities {
    /// Resolve a single capability flag by enum key. Lets the sidebar and the
    /// notification filter share one code path instead of matching fields by
    /// hand at every call site.
    pub fn has(&self, cap: Capability) -> bool {
        match cap {
            Capability::Graph => self.graph,
            Capability::Vector => self.vector,
            Capability::Events => self.events,
            Capability::Timeseries => self.timeseries,
            Capability::Spatial => self.spatial,
            Capability::Search => self.search,
            Capability::Sync => self.sync,
            Capability::Cluster => self.cluster,
            Capability::Readonly => self.readonly,
        }
    }
}

/// A live, connected NodeDB session. `None` of this exists while disconnected;
/// the app's top-level state is `Signal<Option<ActiveConnection>>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveConnection {
    pub name: String,
    /// Secondary line shown under the connection chip (e.g. "nodedb · 22ms · 12 dbs").
    pub sub: String,
    /// The person behind the account, e.g. "Hana Idris".
    pub display_name: String,
    /// NodeDB user from this connection's credentials, e.g. "admin".
    pub user: String,
    /// Role this user holds, e.g. "Database administrator".
    pub role: String,
    pub capabilities: Capabilities,
    /// The database the chrome shows as selected. The list to pick from is
    /// read live through the seam's `databases()`.
    pub current_database: String,
}

impl ActiveConnection {
    /// Avatar letter: the first letter of the display name, else of the user
    /// name. Uppercased, `?` when both are empty.
    pub fn avatar_letter(&self) -> char {
        [&self.display_name, &self.user]
            .iter()
            .find_map(|s| s.trim().chars().next())
            .map(|c| c.to_uppercase().next().unwrap_or(c))
            .unwrap_or('?')
    }

    /// `admin@staging-cluster`: the user on this connection.
    pub fn account(&self) -> String {
        format!("{}@{}", self.user, self.name)
    }
}

/// The last failed `connect()`, surfaced app-wide.
///
/// Connect is initiated from three places, and two of them (the command palette
/// and the switch popover) close themselves the moment the attempt starts. An
/// error signal owned by those components would be dropped before it could
/// render, so the surface has to outlive them and live at the app root.
///
/// A newtype rather than a bare `Signal<Option<StudioError>>` because Dioxus
/// keys context by type: a second bare-error provider added later would bind to
/// this one instead of its own, silently.
pub struct ConnectError(pub Option<StudioError>);

/// Counts successful connects. A new number is a new backend session, also
/// under the same connection name. `App` keys the studio on it.
#[derive(Clone, Copy)]
pub struct SessionId(pub Signal<u64>);

/// Counts studio mounts: one per scope. A root context, so a task reads it
/// from anywhere.
#[derive(Clone, Copy)]
pub struct ScopeEpoch(pub Signal<u64>);

/// The scope, or the session, a task started in. Once it ended, a task
/// drops a write that would show its result as current. It never drops a
/// counter bump, which only makes readers read again.
#[derive(Clone, Copy)]
pub struct Stamp {
    epoch: Signal<u64>,
    at: u64,
}

impl Stamp {
    /// The scope on screen now: the session plus the database.
    pub fn now() -> Self {
        Self::of(consume_context::<ScopeEpoch>().0)
    }

    /// The backend session now. A database pick keeps it.
    pub fn session() -> Self {
        Self::of(consume_context::<SessionId>().0)
    }

    pub fn of(epoch: Signal<u64>) -> Self {
        Self {
            epoch,
            at: *epoch.peek(),
        }
    }

    /// Whether the scope this stamp names is still on screen.
    pub fn live(self) -> bool {
        *self.epoch.peek() == self.at
    }
}

/// Whether the session may close, given what `transaction()` answered.
///
/// A session with an open transaction stays: closing it rolls the
/// transaction back with no word, and the backend refuses the next connect
/// until that transaction ends. A read that failed does not hold the session.
pub fn may_disconnect(
    transaction: Result<crate::models::workbench::TxState, StudioError>,
) -> Result<(), StudioError> {
    match transaction {
        Ok(tx) if tx.is_open() => Err(StudioError::TransactionOpen),
        Ok(_) | Err(_) => Ok(()),
    }
}

/// Reconcile the active-connection slot with the result of a `connect()`.
///
/// On `Ok` the session becomes active and `session_id` moves on. On `Err` the
/// existing session is left
/// exactly as it was: a failed switch must not disconnect the user from the
/// connection they still have. The error is returned so the caller can surface
/// it rather than log it, which is the whole point — a Connect button that
/// fails silently is indistinguishable from one that is broken.
pub fn apply_connect(
    active: &mut Option<ActiveConnection>,
    session_id: &mut u64,
    result: Result<ActiveConnection, StudioError>,
) -> Option<StudioError> {
    match result {
        Ok(session) => {
            *active = Some(session);
            *session_id += 1;
            None
        }
        Err(e) => Some(e),
    }
}

/// Reconcile the active session with the result of a database switch.
///
/// On `Ok` the chosen database becomes current. On `Err` the session keeps
/// the database it had: the server did not move, so the header must not say
/// it did. The error returns for the caller to show.
pub fn apply_database_switch(
    active: &mut Option<ActiveConnection>,
    database: &str,
    result: Result<(), StudioError>,
) -> Option<StudioError> {
    match result {
        Ok(()) => {
            if let Some(c) = active.as_mut() {
                c.current_database = database.to_string();
            }
            None
        }
        Err(e) => Some(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_with_an_open_transaction_does_not_close() {
        use crate::models::workbench::{TxAccess, TxState};
        let open = TxState::Active {
            access: TxAccess::ReadWrite,
            statements: 1,
        };
        assert!(matches!(
            may_disconnect(Ok(open)),
            Err(StudioError::TransactionOpen)
        ));
        assert!(matches!(
            may_disconnect(Ok(TxState::Failed)),
            Err(StudioError::TransactionOpen)
        ));
        assert!(may_disconnect(Ok(TxState::Idle)).is_ok());
        assert!(may_disconnect(Err(StudioError::NotConnected)).is_ok());
    }

    fn caps() -> Capabilities {
        Capabilities {
            graph: false,
            vector: false,
            events: false,
            timeseries: false,
            spatial: false,
            search: false,
            sync: false,
            cluster: false,
            readonly: false,
            record_revisions: true,
            read_only_transactions: true,
            arrays: true,
            backups: true,
            config: true,
            credentials: true,
            explain_analyze: true,
            timeseries_caps: TimeseriesCaps::all(),
            vector_caps: crate::state::caps::vector::VectorCaps::all(),
            jobs: crate::state::caps::jobs::JobsCaps::all(),
            streams: crate::state::caps::streams::StreamsCaps::all(),
            search_caps: crate::state::caps::search::SearchCaps::all(),
            cluster_caps: crate::state::caps::cluster::ClusterCaps::all(),
            graph_caps: crate::state::caps::graph::GraphCaps::all(),
            spatial_caps: crate::state::caps::spatial::SpatialCaps::all(),
            designer_caps: crate::state::caps::designer::DesignerCaps::all(),
            auth_service: false,
            push: false,
        }
    }

    fn session(name: &str) -> ActiveConnection {
        ActiveConnection {
            name: name.into(),
            sub: "nodedb".into(),
            display_name: "Alice Ng".into(),
            user: "alice".into(),
            role: "admin".into(),
            capabilities: caps(),
            current_database: "main".into(),
        }
    }

    /// A profile saved before the newer flags existed came from the mock,
    /// which offers everything.
    #[test]
    fn a_profile_saved_before_the_newer_flags_offers_them() {
        let old = r#"{"graph":true,"vector":true,"events":true,"timeseries":true,"spatial":true,"search":true,"sync":true,"cluster":true,"readonly":false}"#;
        let caps: Capabilities = sonic_rs::from_str(old).expect("loads");
        assert!(caps.record_revisions && caps.credentials && caps.explain_analyze);
    }

    #[test]
    fn apply_connect_ok_activates_the_session() {
        let (mut active, mut id) = (None, 0);
        let err = apply_connect(&mut active, &mut id, Ok(session("local-dev")));
        assert!(err.is_none());
        assert_eq!(active.expect("session must be active").name, "local-dev");
        assert_eq!(id, 1);
    }

    #[test]
    fn apply_connect_err_returns_the_error_for_the_caller_to_render() {
        let (mut active, mut id) = (None, 0);
        let err = apply_connect(&mut active, &mut id, Err(StudioError::MissingUsername));
        assert!(
            matches!(err, Some(StudioError::MissingUsername)),
            "the error must reach the caller, not be swallowed"
        );
        assert!(active.is_none());
    }

    /// A failed switch must not disconnect the user from the connection they
    /// still have. Against an implementation that clears `active` on Err, this
    /// test fails.
    #[test]
    fn apply_connect_err_keeps_the_existing_session() {
        let (mut active, mut id) = (Some(session("local-dev")), 1);
        let err = apply_connect(&mut active, &mut id, Err(StudioError::NotConnected));
        assert!(err.is_some());
        assert_eq!(id, 1, "a failed connect is not a new session");
        assert_eq!(
            active
                .expect("previous session must survive a failed switch")
                .name,
            "local-dev"
        );
    }

    #[test]
    fn avatar_letter_comes_from_the_display_name() {
        let mut c = session("local-dev");
        assert_eq!(c.avatar_letter(), 'A');
        c.display_name = "hana idris".into();
        assert_eq!(c.avatar_letter(), 'H');
        c.display_name.clear();
        c.user = "root".into();
        assert_eq!(c.avatar_letter(), 'R');
        c.user.clear();
        assert_eq!(c.avatar_letter(), '?');
    }

    #[test]
    fn account_names_the_user_on_the_connection() {
        let mut c = session("staging-cluster");
        c.user = "admin".into();
        assert_eq!(c.account(), "admin@staging-cluster");
    }

    #[test]
    fn database_switch_ok_moves_the_session() {
        let mut active = Some(session("local-dev"));
        let err = apply_database_switch(&mut active, "commerce", Ok(()));
        assert!(err.is_none());
        assert_eq!(
            active.map(|c| c.current_database).as_deref(),
            Some("commerce")
        );
    }

    /// A rejected switch must leave the header on the database it named
    /// before, because the server session did not move.
    #[test]
    fn database_switch_err_keeps_the_current_database() {
        let mut active = Some(session("local-dev"));
        let err = apply_database_switch(&mut active, "commerce", Err(StudioError::NotConnected));
        assert!(err.is_some());
        assert_eq!(active.map(|c| c.current_database).as_deref(), Some("main"));
    }
}
