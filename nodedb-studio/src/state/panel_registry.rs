//! The closable panels of every page, in View menu order.
//!
//! A page renders each listed panel through `components::panel::Panel` with
//! the same id. The View menu adds the global "Navigation" entry above
//! these, so it is never listed here.

use crate::routes::tabs::{
    AdminTab, ClusterTab, EventsTab, GraphTab, SearchTab, SpatialTab, SyncTab, TimeseriesTab,
    VectorTab,
};
use crate::state::panel_registry_specs::*;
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
