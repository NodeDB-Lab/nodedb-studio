//! What the Events screen's streams half can show: change feeds, topics,
//! and notifications. One flag per part a user sees, not per method.

use serde::{Deserialize, Serialize};

use crate::routes::tabs::EventsTab;
use crate::state::connection::Capabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamsCaps {
    /// LISTEN and NOTIFY: the Notifications tab.
    pub listen: bool,
    /// The server's own delivery of a feed: its state, pause and resume,
    /// delivery attempts, and each event's delivery status.
    pub feed_delivery: bool,
    /// A feed's settings past its source and operations: edit, filter,
    /// projection, before image, start position, consumer alias, retries,
    /// and retention.
    pub feed_settings: bool,
    /// The events a feed kept before Studio's tail opened.
    pub feed_history: bool,
    /// A topic's partitions and offsets: partition count, message keys,
    /// range reads, committed offsets, lag, offset resets, replicas, and
    /// the dead-letter topic.
    pub topic_offsets: bool,
}

impl StreamsCaps {
    /// Every flag on: the mock.
    pub const fn all() -> Self {
        Self {
            listen: true,
            feed_delivery: true,
            feed_settings: true,
            feed_history: true,
            topic_offsets: true,
        }
    }

    /// A NodeDB 0.7.0 server over the native protocol.
    pub const fn nodedb_0_7() -> Self {
        Self {
            // LISTEN and NOTIFY exist on pgwire only. Native refuses them.
            listen: false,
            // No pause, no delivery log, no webhook state.
            feed_delivery: false,
            // No ALTER CHANGE STREAM, and no filter, projection, start,
            // backoff or retention option on create.
            feed_settings: false,
            // A stream reads only through a consumer group.
            feed_history: false,
            // One partition, no key, and committed offsets are unreadable.
            topic_offsets: false,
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

/// Offer a feed's delivery state, pause and resume, and delivery attempts.
pub fn shows_feed_delivery(caps: Option<&Capabilities>) -> bool {
    streams(caps).feed_delivery
}

/// Offer Edit feed and the settings fields of the feed form.
pub fn edits_feed_settings(caps: Option<&Capabilities>) -> bool {
    streams(caps).feed_settings
}

/// Read the events a feed kept, without Studio's tail.
pub fn reads_feed_history(caps: Option<&Capabilities>) -> bool {
    streams(caps).feed_history
}

/// Offer topic partitions, keys, range reads, offsets and resets.
pub fn shows_topic_offsets(caps: Option<&Capabilities>) -> bool {
    streams(caps).topic_offsets
}

#[cfg(test)]
mod tests {
    use sonic_rs::JsonValueMutTrait;

    use super::*;
    use crate::state::gates::test_caps;

    fn nodedb() -> Capabilities {
        Capabilities {
            streams: StreamsCaps::nodedb_0_7(),
            ..test_caps()
        }
    }

    #[test]
    fn the_mock_offers_every_part() {
        let c = test_caps();
        assert_eq!(events_tabs(Some(&c)), EventsTab::ALL);
        assert!(shows_feed_delivery(Some(&c)));
        assert!(edits_feed_settings(Some(&c)));
        assert!(reads_feed_history(Some(&c)));
        assert!(shows_topic_offsets(Some(&c)));
    }

    #[test]
    fn nodedb_0_7_hides_what_it_cannot_serve() {
        let c = nodedb();
        assert!(!events_tabs(Some(&c)).contains(&EventsTab::Notifications));
        assert_eq!(events_tabs(Some(&c)).len(), EventsTab::ALL.len() - 1);
        assert!(!shows_feed_delivery(Some(&c)));
        assert!(!edits_feed_settings(Some(&c)));
        assert!(!reads_feed_history(Some(&c)));
        assert!(!shows_topic_offsets(Some(&c)));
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
        assert!(shows_topic_offsets(None));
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
