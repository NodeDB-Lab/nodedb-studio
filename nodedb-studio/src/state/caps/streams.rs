//! What the Events screen's streams half can show: change feeds, topics,
//! and notifications. One flag per part a user sees, not per method.

use serde::{Deserialize, Serialize};

use crate::routes::tabs::EventsTab;
use crate::state::connection::Capabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamsCaps {
    /// LISTEN and NOTIFY: the Notifications tab.
    pub listen: bool,
}

impl StreamsCaps {
    /// Every flag on: the mock.
    pub const fn all() -> Self {
        Self { listen: true }
    }

    /// A NodeDB 0.6 server over the native protocol.
    pub const fn nodedb_0_6() -> Self {
        Self {
            // LISTEN and NOTIFY exist on pgwire only. Native answers 1200.
            listen: false,
        }
    }
}

fn streams(caps: Option<&Capabilities>) -> StreamsCaps {
    caps.map_or(StreamsCaps::all(), |c| c.streams)
}

/// The Events tabs this connection offers, in display order.
pub fn events_tabs(caps: Option<&Capabilities>) -> Vec<EventsTab> {
    let listen = streams(caps).listen;
    EventsTab::ALL
        .iter()
        .copied()
        .filter(|t| match t {
            EventsTab::Notifications => listen,
            EventsTab::ChangeFeeds
            | EventsTab::MaterializedViews
            | EventsTab::Topics
            | EventsTab::ScheduledJobs => true,
        })
        .collect()
}

/// The tab to show for a route: itself when offered, else the first offered.
pub fn events_tab(tab: EventsTab, caps: Option<&Capabilities>) -> EventsTab {
    let offered = events_tabs(caps);
    if offered.contains(&tab) {
        tab
    } else {
        offered.first().copied().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use sonic_rs::JsonValueMutTrait;

    use super::*;
    use crate::state::gates::test_caps;

    fn nodedb() -> Capabilities {
        Capabilities {
            streams: StreamsCaps::nodedb_0_6(),
            ..test_caps()
        }
    }

    #[test]
    fn the_mock_offers_every_part() {
        let c = test_caps();
        assert_eq!(events_tabs(Some(&c)), EventsTab::ALL);
    }

    #[test]
    fn nodedb_0_6_hides_what_it_cannot_serve() {
        let c = nodedb();
        assert!(!events_tabs(Some(&c)).contains(&EventsTab::Notifications));
        assert_eq!(events_tabs(Some(&c)).len(), EventsTab::ALL.len() - 1);
    }

    #[test]
    fn a_route_to_the_hidden_tab_shows_the_first_offered() {
        let c = nodedb();
        assert_eq!(
            events_tab(EventsTab::Notifications, Some(&c)),
            EventsTab::ChangeFeeds
        );
        assert_eq!(events_tab(EventsTab::Topics, Some(&c)), EventsTab::Topics);
        assert_eq!(
            events_tab(EventsTab::Notifications, Some(&test_caps())),
            EventsTab::Notifications
        );
    }

    #[test]
    fn no_connection_offers_everything() {
        assert_eq!(events_tabs(None), EventsTab::ALL);
    }

    #[test]
    fn a_saved_profile_without_the_field_offers_everything() {
        let mut v: sonic_rs::Value = sonic_rs::to_value(&nodedb()).expect("serializes");
        if let Some(o) = v.as_object_mut() {
            o.remove(&"streams");
        }
        let back: Capabilities = sonic_rs::from_value(&v).expect("deserializes");
        assert_eq!(back.streams, StreamsCaps::all());
    }
}
