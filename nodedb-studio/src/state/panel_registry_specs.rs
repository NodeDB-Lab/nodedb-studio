//! Panel spec constants for `panel_registry`.

use crate::state::workspace::PanelSpec;

const fn panel(id: &'static str, label: &'static str, hint: &'static str) -> PanelSpec {
    PanelSpec { id, label, hint }
}

pub(super) const CONNECTIONS: &[PanelSpec] = &[
    panel("saved", "Saved connections", "Show the connection list"),
    panel(
        "details",
        "Connection details",
        "Show the selected connection",
    ),
    panel("activity", "Recent activity", "Show the connection log"),
];

pub(super) const EXPLORER: &[PanelSpec] = &[
    panel("catalog", "Catalog", "Show collection list"),
    panel("records", "Records", "Show data view"),
    panel("details", "Record details", "Show inspector panel"),
];

pub(super) const DATA_TRANSFER: &[PanelSpec] = &[
    panel("transfer", "Transfer", "Show import and export"),
    panel("jobs", "Background jobs", "Show import and export jobs"),
];

pub(super) const QUERY: &[PanelSpec] = &[
    panel("library", "Saved queries", "Show query library"),
    panel("schema", "Schema", "Show tables and fields"),
    panel("results", "Results", "Show results, plan, and messages"),
];

pub(super) const CONSOLE: &[PanelSpec] = &[
    panel("console", "Console", "Show the session and transcript"),
    panel("history", "Command history", "Show earlier commands"),
];

pub(super) const CLUSTER_NODES: &[PanelSpec] = &[
    panel("nodes", "Nodes", "Show configured members"),
    panel(
        "groups",
        "Replication groups",
        "Show groups hosted on the node",
    ),
    panel("details", "Node details", "Show the selected node"),
];

pub(super) const CLUSTER_RAFT: &[PanelSpec] = &[
    panel("groups", "Raft groups", "Show every Raft group"),
    panel("details", "Raft group details", "Show the selected group"),
];

pub(super) const CLUSTER_PLACEMENT: &[PanelSpec] = &[
    panel("vshards", "vShards", "Show the vShard list"),
    panel(
        "rebalance",
        "Rebalance preview",
        "Show the staged replica moves",
    ),
    panel("details", "vShard details", "Show the selected vShard"),
    panel("health", "Nodes health", "Show node health and disk use"),
];

pub(super) const CLUSTER_MONITORING: &[PanelSpec] = &[
    panel("queries", "Queries", "Show queries per second"),
    panel("latency", "p99 latency", "Show p99 latency"),
    panel("cpu", "CPU usage", "Show CPU use"),
    panel("memory", "Memory usage", "Show memory use"),
    panel("nodes", "Nodes", "Show each node's latest report"),
];

pub(super) const CLUSTER_ACTIVITY: &[PanelSpec] = &[
    panel(
        "activity",
        "Activity",
        "Show membership and operation events",
    ),
    panel("details", "Event details", "Show the selected event"),
];

pub(super) const SYNC_DEVICES: &[PanelSpec] = &[
    panel("devices", "Devices", "Show the registered Lite devices"),
    panel(
        "subscribed",
        "Subscribed data",
        "Show the selected device's subscriptions",
    ),
    panel("details", "Device details", "Show the selected device"),
];

pub(super) const SYNC_SUBSCRIPTIONS: &[PanelSpec] = &[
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

pub(super) const SYNC_REJECTED: &[PanelSpec] = &[
    panel("rejected", "Rejected writes", "Show the quarantined writes"),
    panel(
        "details",
        "Write attempt details",
        "Show the selected rejected write",
    ),
];

pub(super) const SYNC_ACTIVITY: &[PanelSpec] = &[
    panel("activity", "Sync activity", "Show the sync event log"),
    panel("details", "Event details", "Show the selected event"),
];

pub(super) const ADMIN_ACCESS: &[PanelSpec] = &[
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

pub(super) const ADMIN_POLICIES: &[PanelSpec] = &[
    panel(
        "policies",
        "Row policies",
        "Show the policies of the database",
    ),
    panel("editor", "Policy editor", "Show the selected policy"),
    panel("test", "Test policy", "Show the read-only policy test"),
];

pub(super) const ADMIN_AUDIT: &[PanelSpec] = &[
    panel("log", "Audit log", "Show the audit trail"),
    panel("details", "Event details", "Show the selected event"),
];

pub(super) const ADMIN_BACKUPS: &[PanelSpec] = &[
    panel("snapshots", "Scheduled snapshots", "Show the snapshots"),
    panel("jobs", "Restore jobs", "Show the restore jobs"),
    panel("details", "Snapshot details", "Show the selected snapshot"),
    panel(
        "restore",
        "Restore preview",
        "Show the restore preview form",
    ),
];

pub(super) const ADMIN_CONFIG: &[PanelSpec] = &[
    panel("settings", "Server config", "Show the config of the target"),
    panel(
        "review",
        "Proposal review",
        "Show the review of proposed values",
    ),
];

pub(super) const ADMIN_CREDENTIALS: &[PanelSpec] = &[
    panel("credentials", "Credentials", "Show the credential aliases"),
    panel("edit", "Edit credential", "Show the selected credential"),
];

pub(super) const ADMIN_AUTH_USERS: &[PanelSpec] = &[
    panel("users", "Users", "Show auth users"),
    panel(
        "actions",
        "Actions",
        "Show ban, impersonate, and session controls",
    ),
];

pub(super) const ADMIN_AUTH_ORGS: &[PanelSpec] = &[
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

pub(super) const ADMIN_AUTH_OPS: &[PanelSpec] = &[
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

pub(super) const ADMIN_AUTH_RLS_PREVIEW: &[PanelSpec] = &[
    panel("claims", "Claims", "Show exact $auth.* claim JSON"),
    panel(
        "rows",
        "Preview rows",
        "Show live impersonated preview rows",
    ),
];

pub(super) const ADMIN_PUSH: &[PanelSpec] = &[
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

pub(super) const EVENTS_FEEDS: &[PanelSpec] = &[
    panel("feeds", "Change feeds", "Show the feed list"),
    panel("events", "Recent events", "Show the selected feed's events"),
    panel("details", "Feed details", "Show the selected feed"),
];

pub(super) const EVENTS_VIEWS: &[PanelSpec] = &[
    panel("views", "Materialized views", "Show the saved views"),
    panel("result", "Result rows", "Show the selected view's rows"),
    panel(
        "definition",
        "Definition",
        "Show the definition and refresh policy",
    ),
    panel("history", "Refresh history", "Show the view's refreshes"),
];

pub(super) const EVENTS_TOPICS: &[PanelSpec] = &[
    panel("topics", "Topics", "Show the durable topics"),
    panel("messages", "Messages", "Show the topic's messages"),
    panel("groups", "Consumer group", "Show committed offsets and lag"),
    panel("details", "Topic details", "Show the selected topic"),
];

pub(super) const EVENTS_NOTIFICATIONS: &[PanelSpec] = &[
    panel(
        "listener",
        "Notification listener",
        "Show the listening session",
    ),
    panel("send", "Send notification", "Show the send form"),
];

pub(super) const EVENTS_JOBS: &[PanelSpec] = &[
    panel("jobs", "Jobs", "Show the scheduled jobs"),
    panel("details", "Job details", "Show the selected job"),
    panel("runs", "Job runs", "Show the job's runs"),
    panel("log", "Run log", "Show the selected run's log"),
];

pub(super) const GRAPH_CYPHER: &[PanelSpec] = &[
    panel("query", "Query", "Show the Cypher editor"),
    panel("selection", "Selection", "Show the selected node or edge"),
];

pub(super) const GRAPH_BUILDER: &[PanelSpec] = &[
    panel("build", "Build query", "Show the pattern form"),
    panel("graph", "Graph view", "Show the result graph"),
    panel("details", "Node details", "Show the selected node or edge"),
];

pub(super) const GRAPH_RAG: &[PanelSpec] = &[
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

pub(super) const VECTOR_SEARCH: &[PanelSpec] = &[
    panel("query", "Query", "Show the search form"),
    panel("neighbors", "Neighbors", "Show the ranked neighbors"),
    panel("record", "Record", "Show the selected record"),
];

pub(super) const VECTOR_PROJECTION: &[PanelSpec] = &[
    panel("projection", "Projection", "Show the sampled map"),
    panel("record", "Record", "Show the selected record"),
];

pub(super) const VECTOR_INDEX: &[PanelSpec] = &[
    panel("status", "Index status", "Show counts and builds"),
    panel("definition", "Definition", "Show the index definition"),
];

pub(super) const TIMESERIES_EXPLORE: &[PanelSpec] = &[
    panel("chart", "Chart", "Show the chart"),
    panel("results", "Results", "Show the result rows"),
    panel("query", "Query", "Show the SQL and the fields"),
];

pub(super) const TIMESERIES_DASHBOARDS: &[PanelSpec] = &[panel(
    "library",
    "Saved dashboards",
    "Show the dashboard library",
)];

pub(super) const TIMESERIES_LIFECYCLE: &[PanelSpec] = &[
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

pub(super) const TIMESERIES_BACKFILL: &[PanelSpec] = &[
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

pub(super) const SPATIAL_MAP: &[PanelSpec] = &[
    panel("map", "Map", "Show the map"),
    panel("layers", "Layers", "Show the layer list"),
    panel("feature", "Feature", "Show the selected feature"),
];

pub(super) const SPATIAL_ANALYZE: &[PanelSpec] = &[
    panel("analysis", "Analysis", "Show the operation form"),
    panel("results", "Results", "Show the result rows"),
    panel("query", "Query", "Show the SQL and the source"),
];

pub(super) const SPATIAL_RASTER: &[PanelSpec] = &[
    panel("raster", "Raster", "Show the raster"),
    panel("cell", "Cell", "Show the selected cell"),
];

pub(super) const SEARCH_RESULTS: &[PanelSpec] = &[
    panel("results", "Ranked results", "Show the ranked records"),
    panel("details", "Result details", "Show the selected result"),
];

pub(super) const SEARCH_ANALYZE: &[PanelSpec] = &[
    panel("input", "Input text", "Show the text to analyze"),
    panel(
        "tokens",
        "Analyzed tokens",
        "Show the tokens and their spans",
    ),
    panel("trace", "Processing trace", "Show each processing stage"),
    panel("details", "Analyzer details", "Show the bound analyzer"),
];

pub(super) const SEARCH_INDEXES: &[PanelSpec] = &[
    panel(
        "indexes",
        "Search indexes",
        "Show the text and vector indexes",
    ),
    panel("history", "Build history", "Show the index's builds"),
    panel("details", "Index details", "Show the selected index"),
];

pub(super) const DESIGNER: &[PanelSpec] = &[panel(
    "properties",
    "Properties",
    "Show the selected object's definition",
)];
