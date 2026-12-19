//! The closable panels of every page, in View menu order.
//!
//! A page renders each listed panel through `components::panel::Panel` with
//! the same id. The View menu adds the global "Navigation" entry above
//! these, so it is never listed here.

use crate::routes::tabs::{
    AdminTab, ClusterTab, EventsTab, GraphTab, SearchTab, SpatialTab, SyncTab, TimeseriesTab,
    VectorTab,
};
use crate::state::workspace::{PanelSpec, Surface};

/// A panel a page creates at run time, such as one panel of the open
/// dashboard. The View menu lists it under its page after the fixed ones.
#[derive(Debug, Clone, PartialEq)]
pub struct DynamicPanel {
    pub surface: Surface,
    pub id: String,
    pub label: String,
    pub hint: String,
}

/// The run-time panels of the page on screen. A page sets the list while
/// it shows panels of its own and clears it when it goes.
#[derive(Clone, Copy)]
pub struct DynamicPanels(pub dioxus::prelude::Signal<Vec<DynamicPanel>>);

const fn panel(id: &'static str, label: &'static str, hint: &'static str) -> PanelSpec {
    PanelSpec { id, label, hint }
}

const CONNECTIONS: &[PanelSpec] = &[
    panel("saved", "Saved connections", "Show the connection list"),
    panel(
        "details",
        "Connection details",
        "Show the selected connection",
    ),
    panel("activity", "Recent activity", "Show the connection log"),
];

const EXPLORER: &[PanelSpec] = &[
    panel("catalog", "Catalog", "Show collection list"),
    panel("records", "Records", "Show data view"),
    panel("details", "Record details", "Show inspector panel"),
];

const DATA_TRANSFER: &[PanelSpec] = &[
    panel("transfer", "Transfer", "Show import and export"),
    panel("jobs", "Background jobs", "Show import and export jobs"),
];

const QUERY: &[PanelSpec] = &[
    panel("library", "Saved queries", "Show query library"),
    panel("schema", "Schema", "Show tables and fields"),
    panel("results", "Results", "Show results, plan, and messages"),
];

const CONSOLE: &[PanelSpec] = &[
    panel("console", "Console", "Show the session and transcript"),
    panel("history", "Command history", "Show earlier commands"),
];

const CLUSTER_NODES: &[PanelSpec] = &[
    panel("nodes", "Nodes", "Show configured members"),
    panel(
        "groups",
        "Replication groups",
        "Show groups hosted on the node",
    ),
    panel("details", "Node details", "Show the selected node"),
];

const CLUSTER_RAFT: &[PanelSpec] = &[
    panel("groups", "Raft groups", "Show every Raft group"),
    panel("details", "Raft group details", "Show the selected group"),
];

const CLUSTER_PLACEMENT: &[PanelSpec] = &[
    panel("vshards", "vShards", "Show the vShard list"),
    panel(
        "rebalance",
        "Rebalance preview",
        "Show the staged replica moves",
    ),
    panel("details", "vShard details", "Show the selected vShard"),
    panel("health", "Nodes health", "Show node health and disk use"),
];

const CLUSTER_MONITORING: &[PanelSpec] = &[
    panel("queries", "Queries", "Show queries per second"),
    panel("latency", "p99 latency", "Show p99 latency"),
    panel("cpu", "CPU usage", "Show CPU use"),
    panel("memory", "Memory usage", "Show memory use"),
    panel("nodes", "Nodes", "Show each node's latest report"),
];

const CLUSTER_ACTIVITY: &[PanelSpec] = &[
    panel(
        "activity",
        "Activity",
        "Show membership and operation events",
    ),
    panel("details", "Event details", "Show the selected event"),
];

const SYNC_DEVICES: &[PanelSpec] = &[
    panel("devices", "Devices", "Show the registered Lite devices"),
    panel(
        "subscribed",
        "Subscribed data",
        "Show the selected device's subscriptions",
    ),
    panel("details", "Device details", "Show the selected device"),
];

const SYNC_SUBSCRIPTIONS: &[PanelSpec] = &[
    panel("subscriptions", "Subscriptions", "Show every subscription"),
    panel(
        "status",
        "Synchronization status",
        "Show the selected subscription's progress",
    ),
    panel(
        "details",
        "Subscription details",
        "Show the selected subscription's definition",
    ),
];

const SYNC_REJECTED: &[PanelSpec] = &[
    panel("rejected", "Rejected writes", "Show the quarantined writes"),
    panel(
        "details",
        "Write attempt details",
        "Show the selected rejected write",
    ),
];

const SYNC_ACTIVITY: &[PanelSpec] = &[
    panel("activity", "Sync activity", "Show the sync event log"),
    panel("details", "Event details", "Show the selected event"),
];

const ADMIN_ACCESS: &[PanelSpec] = &[
    panel("principals", "Principals", "Show the principals and roles"),
    panel(
        "details",
        "Principal details",
        "Show the selected principal or role",
    ),
    panel(
        "grants",
        "Role grants",
        "Show the grants of the roles involved",
    ),
    panel(
        "membership",
        "Membership",
        "Show the roles a principal holds",
    ),
    panel(
        "effective",
        "Effective access",
        "Show the access the subject holds",
    ),
];

const ADMIN_POLICIES: &[PanelSpec] = &[
    panel(
        "policies",
        "Row policies",
        "Show the policies of the database",
    ),
    panel("editor", "Policy editor", "Show the selected policy"),
    panel("test", "Test policy", "Show the read-only policy test"),
];

const ADMIN_AUDIT: &[PanelSpec] = &[
    panel("log", "Audit log", "Show the audit trail"),
    panel("details", "Event details", "Show the selected event"),
];

const ADMIN_BACKUPS: &[PanelSpec] = &[
    panel("snapshots", "Scheduled snapshots", "Show the snapshots"),
    panel("jobs", "Restore jobs", "Show the restore jobs"),
    panel("details", "Snapshot details", "Show the selected snapshot"),
    panel(
        "restore",
        "Restore preview",
        "Show the restore preview form",
    ),
];

const ADMIN_CONFIG: &[PanelSpec] = &[
    panel("settings", "Server config", "Show the config of the target"),
    panel(
        "review",
        "Proposal review",
        "Show the review of proposed values",
    ),
];

const ADMIN_CREDENTIALS: &[PanelSpec] = &[
    panel("credentials", "Credentials", "Show the credential aliases"),
    panel("edit", "Edit credential", "Show the selected credential"),
];

const ADMIN_AUTH_USERS: &[PanelSpec] = &[
    panel("users", "Users", "Show auth users"),
    panel(
        "actions",
        "Actions",
        "Show ban, impersonate, and session controls",
    ),
];

const ADMIN_AUTH_ORGS: &[PanelSpec] = &[
    panel(
        "orgs",
        "Organizations",
        "Show auth organizations and domain",
    ),
    panel(
        "rbac",
        "RBAC & SSO",
        "Show members, roles, SSO, and SCIM tokens",
    ),
];

const ADMIN_AUTH_OPS: &[PanelSpec] = &[
    panel(
        "dlq",
        "DLQ & Audit",
        "Show dead-letter queues and audit log",
    ),
    panel(
        "health",
        "Keys & Metrics",
        "Show key rewrap and metrics summary",
    ),
];

const ADMIN_AUTH_RLS_PREVIEW: &[PanelSpec] = &[
    panel("claims", "Claims", "Show exact $auth.* claim JSON"),
    panel(
        "rows",
        "Preview rows",
        "Show live impersonated preview rows",
    ),
];

const ADMIN_PUSH: &[PanelSpec] = &[
    panel(
        "provider",
        "FCM provider",
        "Configure and verify FCM credentials",
    ),
    panel("test", "Test push", "Send a test push notification"),
    panel("devices", "Devices", "Inspect registered push devices"),
    panel(
        "deliveries",
        "Deliveries",
        "Inspect push delivery outbox and DLQ",
    ),
];

const EVENTS_FEEDS: &[PanelSpec] = &[
    panel("feeds", "Change feeds", "Show the feed list"),
    panel("events", "Recent events", "Show the selected feed's events"),
    panel("details", "Feed details", "Show the selected feed"),
];

const EVENTS_VIEWS: &[PanelSpec] = &[
    panel("views", "Materialized views", "Show the saved views"),
    panel("result", "Result rows", "Show the selected view's rows"),
    panel(
        "definition",
        "Definition",
        "Show the definition and refresh policy",
    ),
    panel("history", "Refresh history", "Show the view's refreshes"),
];

const EVENTS_TOPICS: &[PanelSpec] = &[
    panel("topics", "Topics", "Show the durable topics"),
    panel("messages", "Messages", "Show the topic's messages"),
    panel("groups", "Consumer group", "Show committed offsets and lag"),
    panel("details", "Topic details", "Show the selected topic"),
];

const EVENTS_NOTIFICATIONS: &[PanelSpec] = &[
    panel(
        "listener",
        "Notification listener",
        "Show the listening session",
    ),
    panel("send", "Send notification", "Show the send form"),
];

const EVENTS_JOBS: &[PanelSpec] = &[
    panel("jobs", "Jobs", "Show the scheduled jobs"),
    panel("details", "Job details", "Show the selected job"),
    panel("runs", "Job runs", "Show the job's runs"),
    panel("log", "Run log", "Show the selected run's log"),
];

const GRAPH_CYPHER: &[PanelSpec] = &[
    panel("query", "Query", "Show the Cypher editor"),
    panel("selection", "Selection", "Show the selected node or edge"),
];

const GRAPH_BUILDER: &[PanelSpec] = &[
    panel("build", "Build query", "Show the pattern form"),
    panel("graph", "Graph view", "Show the result graph"),
    panel("details", "Node details", "Show the selected node or edge"),
];

const GRAPH_RAG: &[PanelSpec] = &[
    panel("query", "Query", "Show the question and retrieval source"),
    panel(
        "evidence",
        "Retrieved evidence",
        "Show the retrieved records",
    ),
    panel(
        "context",
        "Graph neighbor context",
        "Show the graph around the evidence",
    ),
    panel(
        "selected",
        "Selected evidence",
        "Show the chosen record's citation",
    ),
];

const VECTOR_SEARCH: &[PanelSpec] = &[
    panel("query", "Query", "Show the search form"),
    panel("neighbors", "Neighbors", "Show the ranked neighbors"),
    panel("record", "Record", "Show the selected record"),
];

const VECTOR_PROJECTION: &[PanelSpec] = &[
    panel("projection", "Projection", "Show the sampled map"),
    panel("record", "Record", "Show the selected record"),
];

const VECTOR_INDEX: &[PanelSpec] = &[
    panel("status", "Index status", "Show counts and builds"),
    panel("definition", "Definition", "Show the index definition"),
];

const TIMESERIES_EXPLORE: &[PanelSpec] = &[
    panel("chart", "Chart", "Show the chart"),
    panel("results", "Results", "Show the result rows"),
    panel("query", "Query", "Show the SQL and the fields"),
];

const TIMESERIES_DASHBOARDS: &[PanelSpec] = &[panel(
    "library",
    "Saved dashboards",
    "Show the dashboard library",
)];

const TIMESERIES_LIFECYCLE: &[PanelSpec] = &[
    panel(
        "retention",
        "Retention & rollups",
        "Show the tiers of the collection",
    ),
    panel(
        "late",
        "Late data & backfill",
        "Show the late-data policy and backfill",
    ),
    panel("rollup", "Rollup", "Show the selected rollup"),
];

const TIMESERIES_BACKFILL: &[PanelSpec] = &[
    panel(
        "preview",
        "Backfill preview",
        "Show the job's source and range",
    ),
    panel(
        "buckets",
        "Affected buckets",
        "Show the buckets a run replaces",
    ),
    panel("job", "Job identity", "Show the job name and key"),
    panel(
        "run",
        "Run backfill",
        "Show the dry run and the run controls",
    ),
    panel("history", "Backfill history", "Show earlier jobs"),
];

const SPATIAL_MAP: &[PanelSpec] = &[
    panel("map", "Map", "Show the map"),
    panel("layers", "Layers", "Show the layer list"),
    panel("feature", "Feature", "Show the selected feature"),
];

const SPATIAL_ANALYZE: &[PanelSpec] = &[
    panel("analysis", "Analysis", "Show the operation form"),
    panel("results", "Results", "Show the result rows"),
    panel("query", "Query", "Show the SQL and the source"),
];

const SPATIAL_RASTER: &[PanelSpec] = &[
    panel("raster", "Raster", "Show the raster"),
    panel("cell", "Cell", "Show the selected cell"),
];

const SEARCH_RESULTS: &[PanelSpec] = &[
    panel("results", "Ranked results", "Show the ranked records"),
    panel("details", "Result details", "Show the selected result"),
];

const SEARCH_ANALYZE: &[PanelSpec] = &[
    panel("input", "Input text", "Show the text to analyze"),
    panel(
        "tokens",
        "Analyzed tokens",
        "Show the tokens and their spans",
    ),
    panel("trace", "Processing trace", "Show each processing stage"),
    panel("details", "Analyzer details", "Show the bound analyzer"),
];

const SEARCH_INDEXES: &[PanelSpec] = &[
    panel(
        "indexes",
        "Search indexes",
        "Show the text and vector indexes",
    ),
    panel("history", "Build history", "Show the index's builds"),
    panel("details", "Index details", "Show the selected index"),
];

const DESIGNER: &[PanelSpec] = &[panel(
    "properties",
    "Properties",
    "Show the selected object's definition",
)];

impl Surface {
    pub fn panels(self) -> &'static [PanelSpec] {
        match self {
            Surface::Connections => CONNECTIONS,
            Surface::Explorer => EXPLORER,
            Surface::DataTransfer => DATA_TRANSFER,
            Surface::Query => QUERY,
            Surface::Console => CONSOLE,
            Surface::Designer => DESIGNER,
            Surface::Cluster(ClusterTab::Nodes) => CLUSTER_NODES,
            Surface::Cluster(ClusterTab::RaftGroups) => CLUSTER_RAFT,
            Surface::Cluster(ClusterTab::Placement) => CLUSTER_PLACEMENT,
            Surface::Cluster(ClusterTab::Monitoring) => CLUSTER_MONITORING,
            Surface::Cluster(ClusterTab::Activity) => CLUSTER_ACTIVITY,
            Surface::Events(EventsTab::ChangeFeeds) => EVENTS_FEEDS,
            Surface::Events(EventsTab::MaterializedViews) => EVENTS_VIEWS,
            Surface::Events(EventsTab::Topics) => EVENTS_TOPICS,
            Surface::Events(EventsTab::Notifications) => EVENTS_NOTIFICATIONS,
            Surface::Events(EventsTab::ScheduledJobs) => EVENTS_JOBS,
            Surface::Graph(GraphTab::Cypher) => GRAPH_CYPHER,
            Surface::Graph(GraphTab::Builder) => GRAPH_BUILDER,
            Surface::Graph(GraphTab::GraphRag) => GRAPH_RAG,
            Surface::Vector(VectorTab::Search) => VECTOR_SEARCH,
            Surface::Vector(VectorTab::Projection) => VECTOR_PROJECTION,
            Surface::Vector(VectorTab::Index) => VECTOR_INDEX,
            Surface::Timeseries(TimeseriesTab::Explore) => TIMESERIES_EXPLORE,
            Surface::Timeseries(TimeseriesTab::Dashboards) => TIMESERIES_DASHBOARDS,
            Surface::Timeseries(TimeseriesTab::Lifecycle) => TIMESERIES_LIFECYCLE,
            Surface::Timeseries(TimeseriesTab::Backfill) => TIMESERIES_BACKFILL,
            Surface::Spatial(SpatialTab::Map) => SPATIAL_MAP,
            Surface::Spatial(SpatialTab::Analyze) => SPATIAL_ANALYZE,
            Surface::Spatial(SpatialTab::Raster) => SPATIAL_RASTER,
            Surface::Search(SearchTab::Results) => SEARCH_RESULTS,
            Surface::Search(SearchTab::Analyze) => SEARCH_ANALYZE,
            Surface::Search(SearchTab::Indexes) => SEARCH_INDEXES,
            Surface::Sync(SyncTab::Devices) => SYNC_DEVICES,
            Surface::Sync(SyncTab::Subscriptions) => SYNC_SUBSCRIPTIONS,
            Surface::Sync(SyncTab::RejectedWrites) => SYNC_REJECTED,
            Surface::Sync(SyncTab::Activity) => SYNC_ACTIVITY,
            Surface::Admin(AdminTab::Access) => ADMIN_ACCESS,
            Surface::Admin(AdminTab::RowPolicies) => ADMIN_POLICIES,
            Surface::Admin(AdminTab::Audit) => ADMIN_AUDIT,
            Surface::Admin(AdminTab::Backups) => ADMIN_BACKUPS,
            Surface::Admin(AdminTab::Config) => ADMIN_CONFIG,
            Surface::Admin(AdminTab::Credentials) => ADMIN_CREDENTIALS,
            Surface::Admin(AdminTab::AuthUsers) => ADMIN_AUTH_USERS,
            Surface::Admin(AdminTab::AuthOrgs) => ADMIN_AUTH_ORGS,
            Surface::Admin(AdminTab::AuthOps) => ADMIN_AUTH_OPS,
            Surface::Admin(AdminTab::AuthRlsPreview) => ADMIN_AUTH_RLS_PREVIEW,
            Surface::Admin(AdminTab::Push) => ADMIN_PUSH,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn every_surface() -> Vec<Surface> {
        let mut all = vec![
            Surface::Connections,
            Surface::Explorer,
            Surface::DataTransfer,
            Surface::Query,
            Surface::Designer,
            Surface::Console,
        ];
        all.extend(EventsTab::ALL.iter().map(|t| Surface::Events(*t)));
        all.extend(GraphTab::ALL.iter().map(|t| Surface::Graph(*t)));
        all.extend(VectorTab::ALL.iter().map(|t| Surface::Vector(*t)));
        all.extend(TimeseriesTab::ALL.iter().map(|t| Surface::Timeseries(*t)));
        all.extend(SpatialTab::ALL.iter().map(|t| Surface::Spatial(*t)));
        all.extend(SearchTab::ALL.iter().map(|t| Surface::Search(*t)));
        all.extend(ClusterTab::ALL.iter().map(|t| Surface::Cluster(*t)));
        all.extend(SyncTab::ALL.iter().map(|t| Surface::Sync(*t)));
        all.extend(AdminTab::ALL.iter().map(|t| Surface::Admin(*t)));
        all
    }

    /// Two panels with one id would hide and show together.
    #[test]
    fn panel_ids_are_unique_per_page() {
        for surface in every_surface() {
            let mut seen = HashSet::new();
            for p in surface.panels() {
                assert!(seen.insert(p.id), "{surface:?} lists `{}` twice", p.id);
                assert_ne!(
                    p.id, "navigation",
                    "Navigation is the View menu's own entry"
                );
            }
        }
    }

    #[test]
    fn surface_keys_are_unique() {
        let mut seen = HashSet::new();
        for surface in every_surface() {
            assert!(seen.insert(surface.key()), "{surface:?} key is not unique");
        }
    }
}
