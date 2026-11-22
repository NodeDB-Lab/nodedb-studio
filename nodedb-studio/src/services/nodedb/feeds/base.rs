//! `FeedData` for the client-backed backend.

use async_trait::async_trait;

use crate::models::feeds::draft::{FeedDraft, FeedPreview};
use crate::models::feeds::{
    ChangeFeed, DeliveryAttempt, FeedConsumer, FeedEvent, FeedSession, TailStart,
};
use crate::services::error::StudioError;
use crate::services::feed_data::FeedData;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::feeds::decode;
use crate::services::nodedb::feeds::tail::object;

fn no_source(what: &str) -> StudioError {
    StudioError::Unsupported {
        what: format!("{what}: NodeDB 0.6.2 has no statement for it."),
    }
}

#[async_trait(?Send)]
impl FeedData for NodeDbConnectionService {
    async fn change_feeds(&self) -> Result<Vec<ChangeFeed>, StudioError> {
        self.stream_feeds().await
    }

    async fn feed_consumers(&self, feed: &str) -> Result<Vec<FeedConsumer>, StudioError> {
        let name = object(feed, "change feed")?;
        let table = self
            .table(&format!("SHOW CONSUMER GROUPS ON {name}"))
            .await?;
        decode::consumers(&table, name)
    }

    /// A stream reads only through a consumer group, and the newest events
    /// come last. Studio's tail is the honest read.
    async fn recent_events(&self, _feed: &str) -> Result<Vec<FeedEvent>, StudioError> {
        Err(no_source(
            "Reading a feed's retained events without a consumer group",
        ))
    }

    async fn delivery_attempts(&self, _feed: &str) -> Result<Vec<DeliveryAttempt>, StudioError> {
        Err(no_source("A feed's delivery attempts"))
    }

    async fn preview_feed(&self, draft: &FeedDraft) -> Result<FeedPreview, StudioError> {
        self.stream_preview(draft).await
    }

    async fn create_feed(&self, draft: &FeedDraft) -> Result<ChangeFeed, StudioError> {
        self.stream_create(draft).await
    }

    /// Dropping and creating the stream again would destroy its consumer
    /// groups and their offsets, so Studio does not edit a feed.
    async fn update_feed(
        &self,
        _id: &str,
        _revision: u64,
        _draft: &FeedDraft,
    ) -> Result<ChangeFeed, StudioError> {
        Err(no_source("Editing a change feed"))
    }

    async fn set_feed_paused(&self, _id: &str, _paused: bool) -> Result<ChangeFeed, StudioError> {
        Err(no_source("Pausing or resuming a feed's delivery"))
    }

    async fn delete_feed(&self, id: &str) -> Result<(), StudioError> {
        self.stream_drop(id).await
    }

    async fn open_feed_session(
        &self,
        feed: &str,
        start: TailStart,
    ) -> Result<FeedSession, StudioError> {
        self.open_tail(feed, start).await
    }

    async fn read_feed_events(
        &self,
        session: &FeedSession,
        limit: usize,
    ) -> Result<Vec<FeedEvent>, StudioError> {
        self.read_tail(session, limit).await
    }

    async fn commit_feed_offsets(&self, session: &FeedSession) -> Result<(), StudioError> {
        self.commit_tail(session).await
    }

    async fn close_feed_session(&self, session: &FeedSession) -> Result<(), StudioError> {
        self.close_tail(session).await
    }
}
