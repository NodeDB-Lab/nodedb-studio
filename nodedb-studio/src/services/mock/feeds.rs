//! Change feeds: the list, consumers, events, writes, and Studio's session.

use async_trait::async_trait;

use crate::data::mock;
use crate::models::feeds::draft::{FeedDraft, FeedPreview};
use crate::models::feeds::{
    ChangeFeed, DeliveryAttempt, FeedConsumer, FeedEvent, FeedSession, TailStart,
};
use crate::services::error::StudioError;
use crate::services::feed_data::FeedData;
use crate::services::mock::MockConnectionService;
use crate::services::mock_behavior::{apply, apply_one, apply_result, apply_write};

impl MockConnectionService {
    /// Feed `id` is in the session's current database.
    fn feed_in_scope(&self, id: &str) -> Result<(), StudioError> {
        let database = self.feeds.borrow().database_of(id)?;
        self.in_scope(&database)
    }
}

#[async_trait(?Send)]
impl FeedData for MockConnectionService {
    async fn change_feeds(&self) -> Result<Vec<ChangeFeed>, StudioError> {
        apply(self.behavior, || {
            let mut list = self.feeds.borrow().list();
            list.retain(|f| self.shows(&f.database));
            list
        })
        .await
    }

    async fn feed_consumers(&self, feed: &str) -> Result<Vec<FeedConsumer>, StudioError> {
        self.feed_in_scope(feed)?;
        let read = self.feeds.borrow().consumers(feed);
        apply_result(self.behavior, read).await
    }

    async fn recent_events(&self, feed: &str) -> Result<Vec<FeedEvent>, StudioError> {
        self.feed_in_scope(feed)?;
        let read = self.feeds.borrow().recent(feed);
        apply_result(self.behavior, read).await
    }

    async fn delivery_attempts(&self, feed: &str) -> Result<Vec<DeliveryAttempt>, StudioError> {
        self.feed_in_scope(feed)?;
        let read = self.feeds.borrow().attempts(feed);
        apply_result(self.behavior, read).await
    }

    async fn preview_feed(&self, draft: &FeedDraft) -> Result<FeedPreview, StudioError> {
        apply_one(self.behavior, || mock::preview_feed(draft)).await
    }

    async fn create_feed(&self, draft: &FeedDraft) -> Result<ChangeFeed, StudioError> {
        self.in_scope(draft.database())?;
        apply_write(self.behavior, || self.feeds.borrow_mut().create(draft)).await
    }

    async fn update_feed(
        &self,
        id: &str,
        revision: u64,
        draft: &FeedDraft,
    ) -> Result<ChangeFeed, StudioError> {
        self.feed_in_scope(id)?;
        apply_write(self.behavior, || {
            self.feeds.borrow_mut().update(id, revision, draft)
        })
        .await
    }

    async fn set_feed_paused(&self, id: &str, paused: bool) -> Result<ChangeFeed, StudioError> {
        self.feed_in_scope(id)?;
        apply_write(self.behavior, || {
            self.feeds.borrow_mut().set_paused(id, paused)
        })
        .await
    }

    async fn delete_feed(&self, id: &str) -> Result<(), StudioError> {
        self.feed_in_scope(id)?;
        apply_write(self.behavior, || self.feeds.borrow_mut().delete(id)).await
    }

    async fn open_feed_session(
        &self,
        feed: &str,
        start: TailStart,
    ) -> Result<FeedSession, StudioError> {
        // Opening a session is not a read: it works while reads fail.
        self.feed_in_scope(feed)?;
        self.feeds.borrow_mut().open(feed, start)?;
        Ok(FeedSession {
            id: 0,
            feed: feed.to_string(),
            group: format!("studio_{feed}"),
            others: Vec::new(),
        })
    }

    async fn read_feed_events(
        &self,
        session: &FeedSession,
        limit: usize,
    ) -> Result<Vec<FeedEvent>, StudioError> {
        let batch = self.feeds.borrow().peek(&session.feed, limit)?;
        // Run the behaviour first: `Erroring` returns before the cursor is
        // touched, and `Empty` delivers nothing. Only what was delivered may
        // move the read end. Otherwise a commit after a failed or empty read
        // would promote a phantom offset and skip events nobody saw.
        let delivered = apply(self.behavior, move || batch).await?;
        // The committed offset does not move here: a re-read without a
        // commit returns the same events.
        self.feeds
            .borrow_mut()
            .mark_read(&session.feed, delivered.len());
        Ok(delivered)
    }

    async fn commit_feed_offsets(&self, session: &FeedSession) -> Result<(), StudioError> {
        self.feeds.borrow_mut().commit(&session.feed);
        Ok(())
    }

    async fn close_feed_session(&self, session: &FeedSession) -> Result<(), StudioError> {
        self.feeds.borrow_mut().reset(&session.feed);
        Ok(())
    }
}
