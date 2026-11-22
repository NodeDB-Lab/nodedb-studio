//! Studio's tail on a change feed: one consumer group per user and feed.
//!
//! A NodeDB 0.6.2 consumer group is durable catalog state. It survives a
//! closed connection, a Studio crash and any idle time, and only `DROP
//! CONSUMER GROUP` (or dropping its stream) ends it. So the group's name is
//! fixed per user and feed (`group_for`), opening a tail drops and creates
//! it again, and closing drops it. A crash leaks one group per user and
//! feed at most, and the next open removes it.
//!
//! The service remembers each open tail in its session (`Session::tails`):
//! a connect replaces the session and forgets them, so a tail of an earlier
//! connection is refused, never read on the new server.
//!
//! Two Studio windows of one user on one feed share the group: the second
//! open drops the first window's group and creates it again, and each
//! window's commit moves the cursor both read from.

use std::rc::Rc;

use nodedb_client::{NativeClient, NodeDbError};

use crate::models::feeds::{FeedEvent, FeedSession};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::feeds::cursor::Cursor;
use crate::services::nodedb::feeds::decode;
use crate::services::nodedb::service::{next_id, to_table};
use crate::services::nodedb::sql::ident;

/// One open tail: Studio's consumer group on a feed, and how far it read.
pub(in crate::services::nodedb) struct Tail {
    pub feed: String,
    /// The database the feed lives in. A database switch does not move it.
    pub database: String,
    pub group: String,
    pub cursor: Cursor,
}

/// A stream, topic or group name as it goes into a statement.
///
/// The server lowercases a bare name, so a name with an uppercase letter
/// (created quoted) would reach another object. Studio refuses it.
// ponytail: refuses quoted mixed-case names. Quote them when a server
// statement is checked to take a quoted stream name everywhere.
pub(in crate::services::nodedb) fn object<'a>(
    name: &'a str,
    what: &str,
) -> Result<&'a str, StudioError> {
    let name = ident(name, what)?;
    if name.chars().any(|c| c.is_ascii_uppercase()) {
        return Err(StudioError::Refused {
            reason: format!(
                "Studio cannot put the {what} name `{name}` in a statement: the server lowercases it and would reach another object. Studio writes only lowercase names."
            ),
        });
    }
    Ok(name)
}

/// The consumer group a user's tails read under. A group belongs to one
/// stream, so the user's name alone keeps two users' tails on a feed apart.
/// Opening a tail drops any group of this name on the feed.
pub(in crate::services::nodedb) fn group_for(user: &str) -> Result<String, StudioError> {
    // ponytail: users that differ only by case share a group. Add a hash
    // of the exact name if a server allows such users.
    Ok(format!(
        "studio_tail_{}",
        ident(user, "user")?.to_lowercase()
    ))
}

/// The server accepted a write and its own listing does not show it.
pub(in crate::services::nodedb) fn not_applied(what: &str) -> StudioError {
    StudioError::Server(NodeDbError::internal(format!(
        "the server accepted {what}, but its listing does not show the change. Refresh to see what it holds."
    )))
}

/// The groups on `feed`.
async fn groups_on(client: &NativeClient, feed: &str) -> Result<Vec<String>, StudioError> {
    decode::group_names(&to_table(
        &client
            .query(&format!("SHOW CONSUMER GROUPS ON {feed}"))
            .await?,
    ))
}

/// Drop `group` on `feed` when the server lists it.
///
/// Not `DROP CONSUMER GROUP IF EXISTS`: 0.6.2 answers it with a parse
/// error (42601, native 5001) when the group exists, and runs it only when
/// it does not (`router/typed_streamview.rs` hands the text with `IF
/// EXISTS` to a handler that reads the name at a fixed position).
async fn drop_group(client: &NativeClient, group: &str, feed: &str) -> Result<(), StudioError> {
    if groups_on(client, feed).await?.iter().any(|g| g == group) {
        client
            .query(&format!("DROP CONSUMER GROUP {group} ON {feed}"))
            .await?;
    }
    Ok(())
}

fn gone() -> StudioError {
    StudioError::Refused {
        reason: "This tail is no longer open: it was stopped, or Studio connected again since it opened. Start the tail again.".to_string(),
    }
}

impl NodeDbConnectionService {
    /// The session id, feed, group and client of open tail `session`.
    fn tail_of(
        &self,
        session: &FeedSession,
    ) -> Result<(u64, String, String, Rc<NativeClient>), StudioError> {
        let (sid, feed, group, database) = {
            let s = self.session.borrow();
            let s = s.as_ref().ok_or(StudioError::NotConnected)?;
            let t = s
                .tails
                .get(&session.id)
                .filter(|t| t.feed == session.feed && t.group == session.group)
                .ok_or_else(gone)?;
            (s.id, t.feed.clone(), t.group.clone(), t.database.clone())
        };
        Ok((sid, feed, group, self.client(Some(&database))?))
    }

    /// Run `f` on open tail `id` of session `sid`, if both still exist.
    fn with_tail(&self, sid: u64, id: u64, f: impl FnOnce(&mut Tail)) {
        if let Some(t) = self
            .session
            .borrow_mut()
            .as_mut()
            .filter(|s| s.id == sid)
            .and_then(|s| s.tails.get_mut(&id))
        {
            f(t);
        }
    }

    /// Drop and create the user's group on `feed`, then remember the tail.
    /// The cursor of a new group is the oldest event the server still
    /// holds. A user who may not create a group gets the server's error.
    pub(in crate::services::nodedb) async fn open_tail(
        &self,
        feed: &str,
    ) -> Result<FeedSession, StudioError> {
        let feed = object(feed, "change feed")?.to_string();
        let (sid, user, database) = {
            let s = self.session.borrow();
            let s = s.as_ref().ok_or(StudioError::NotConnected)?;
            (s.id, s.user.clone(), s.database.clone())
        };
        let group = group_for(&user)?;
        if self.topic_names().await?.contains(&feed) {
            return Err(StudioError::Refused {
                reason: format!(
                    "A topic is also named `{feed}`, and NodeDB sends consumer-group statements on that name to the topic. Studio does not tail this feed."
                ),
            });
        }
        let client = self.client(Some(&database))?;
        drop_group(&client, &group, &feed).await?;
        client
            .query(&format!("CREATE CONSUMER GROUP {group} ON {feed}"))
            .await?;
        if !groups_on(&client, &feed).await?.contains(&group) {
            return Err(not_applied(&format!("CREATE CONSUMER GROUP {group}")));
        }
        let id = next_id();
        let registered = {
            let mut s = self.session.borrow_mut();
            match s.as_mut().filter(|s| s.id == sid) {
                Some(s) => {
                    // One tail per feed and database: an earlier one shared
                    // this group, which the drop above just replaced.
                    s.tails
                        .retain(|_, t| !(t.feed == feed && t.database == database));
                    s.tails.insert(
                        id,
                        Tail {
                            feed: feed.clone(),
                            database,
                            group: group.clone(),
                            cursor: Cursor::default(),
                        },
                    );
                    true
                }
                None => false,
            }
        };
        if !registered {
            // A connect replaced the session meanwhile: nothing will read
            // this group, so it goes. Best effort: the next open removes it.
            let _ = drop_group(&client, &group, &feed).await;
            return Err(gone());
        }
        Ok(FeedSession { id, feed, group })
    }

    /// Up to `limit` events after the group's cursor, oldest first. The
    /// read never moves the cursor: a repeat returns the same events.
    pub(in crate::services::nodedb) async fn read_tail(
        &self,
        session: &FeedSession,
        limit: usize,
    ) -> Result<Vec<FeedEvent>, StudioError> {
        let (sid, feed, group, client) = self.tail_of(session)?;
        let sql = format!("SELECT * FROM STREAM {feed} CONSUMER GROUP {group} LIMIT {limit}");
        let read = decode::events(&to_table(&client.query(&sql).await?))?;
        // Recorded only once the read is in hand: a dropped call records
        // nothing, so nothing it fetched can be committed.
        self.with_tail(sid, session.id, |t| {
            t.cursor.returned(read.iter().map(|e| (e.partition, e.pos)));
        });
        Ok(read.into_iter().map(|e| e.event).collect())
    }

    /// Commit, per partition, the highest position a read returned. One
    /// statement per partition. Nothing is sent when no read returned
    /// anything new.
    pub(in crate::services::nodedb) async fn commit_tail(
        &self,
        session: &FeedSession,
    ) -> Result<(), StudioError> {
        let (sid, feed, group, client) = self.tail_of(session)?;
        let due = {
            let s = self.session.borrow();
            s.as_ref()
                .and_then(|s| s.tails.get(&session.id))
                .map(|t| t.cursor.due())
                .unwrap_or_default()
        };
        for (partition, pos) in due {
            let sql = format!(
                "COMMIT OFFSET PARTITION {partition} AT {pos} ON {feed} CONSUMER GROUP {group}"
            );
            client.query(&sql).await?;
            // An unconfirmed commit stays due. Sending the same position
            // again is safe: the server accepts an equal offset.
            self.with_tail(sid, session.id, |t| t.cursor.committed(partition, pos));
        }
        Ok(())
    }

    /// Forget the tail, then drop its group. The tail ends in Studio even
    /// when the drop fails, and the next open on the feed removes the group.
    pub(in crate::services::nodedb) async fn close_tail(
        &self,
        session: &FeedSession,
    ) -> Result<(), StudioError> {
        let tail = self
            .session
            .borrow_mut()
            .as_mut()
            .and_then(|s| s.tails.remove(&session.id))
            .ok_or_else(gone)?;
        let client = self.client(Some(&tail.database))?;
        drop_group(&client, &tail.group, &tail.feed).await?;
        if groups_on(&client, &tail.feed).await?.contains(&tail.group) {
            return Err(not_applied(&format!("DROP CONSUMER GROUP {}", tail.group)));
        }
        Ok(())
    }

    /// Forget every tail on `feed` in the session's database: dropping the
    /// stream dropped their groups.
    pub(in crate::services::nodedb) fn forget_tails(&self, feed: &str) {
        if let Some(s) = self.session.borrow_mut().as_mut() {
            let database = s.database.clone();
            s.tails
                .retain(|_, t| !(t.feed == feed && t.database == database));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_group_is_fixed_per_user_and_refuses_an_unsafe_name() {
        assert_eq!(
            group_for("Alice").ok().as_deref(),
            Some("studio_tail_alice")
        );
        assert_eq!(group_for("nodedb").ok(), group_for("nodedb").ok());
        for bad in ["a b", "a;b", "", "a-b"] {
            assert!(
                matches!(group_for(bad), Err(StudioError::Refused { .. })),
                "{bad}"
            );
        }
    }

    #[test]
    fn an_object_name_is_a_lowercase_identifier() {
        assert_eq!(object("orders_cdc", "feed").ok(), Some("orders_cdc"));
        for bad in ["Orders", "a-b", "", "x;y"] {
            assert!(
                matches!(object(bad, "feed"), Err(StudioError::Refused { .. })),
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn a_session_the_service_did_not_open_is_refused() {
        let svc = NodeDbConnectionService::default();
        let s = FeedSession {
            id: 7,
            feed: "f".into(),
            group: "g".into(),
        };
        assert!(matches!(
            svc.read_tail(&s, 1).await,
            Err(StudioError::NotConnected)
        ));
        assert!(matches!(
            svc.close_tail(&s).await,
            Err(StudioError::Refused { .. })
        ));
    }
}
