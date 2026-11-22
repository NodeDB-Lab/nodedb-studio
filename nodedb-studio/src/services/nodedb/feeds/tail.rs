//! Studio's tail on a change feed: one consumer group per user, Studio run
//! and feed.
//!
//! A NodeDB 0.6.2 consumer group is durable catalog state. It survives a
//! closed connection, a Studio crash and any idle time, and only `DROP
//! CONSUMER GROUP` (or dropping its stream) ends it. The group's name is
//! fixed per exact user name and Studio run (`group_name`). Opening a tail
//! drops and creates this run's group, and closing drops it.
//!
//! Two Studio windows (two runs) of one user never share a group. A group
//! of the same user's other run can belong to a live window, and the server
//! reports no age or activity for a group, so Studio never drops one. It
//! reports them when a tail opens, and refuses a new tail once
//! `MAX_OTHER_RUNS` of them sit on the feed. A crashed run's group stays
//! until the user drops it.
//!
//! The service remembers each open tail in its session (`Session::tails`):
//! a connect replaces the session and forgets them, so a tail of an earlier
//! connection is refused, never read on the new server.

use std::rc::Rc;

use nodedb_client::{NativeClient, NodeDbError};

use crate::models::feeds::{FeedEvent, FeedSession, TailStart};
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

/// The object name in `id`, an id a list of database `current` issued.
///
/// A list id is `<database>.<name>`. A view can still hold a list read
/// before a database switch: acting on its row by name would reach the
/// object of that name in the new database. So a row of another database
/// is refused.
pub(in crate::services::nodedb) fn scoped<'a>(
    id: &'a str,
    current: &str,
    what: &str,
) -> Result<&'a str, StudioError> {
    let Some((database, name)) = id.rsplit_once('.') else {
        return Err(StudioError::Refused {
            reason: format!("`{id}` is not a {what} Studio listed. Refresh the list."),
        });
    };
    if database != current {
        return Err(StudioError::Refused {
            reason: format!(
                "This list is from database `{database}`, and the connection is now on `{current}`. Refresh the list."
            ),
        });
    }
    object(name, what)
}

/// How many groups of the same user's other Studio runs may sit on one
/// feed before Studio refuses to add another.
const MAX_OTHER_RUNS: usize = 4;

/// This Studio run's id: eight hex digits, chosen once per process.
pub(in crate::services::nodedb) fn run_id() -> &'static str {
    static RUN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    RUN.get_or_init(|| {
        use std::hash::{BuildHasher, Hasher};
        // `RandomState` is seeded randomly per process.
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        format!("{:08x}", h.finish() & 0xffff_ffff)
    })
}

/// `studio_tail_<user as hex>_`: the start of every group of `user`.
///
/// The server keeps a user name's case, and a bare group name is
/// lowercased, so the exact name goes in as lowercase hex. No quoting: the
/// server takes some names back out of the statement text with their
/// quotes. Hex has no `_`, so one user's prefix never starts another's.
fn group_prefix(user: &str) -> String {
    let hex: String = user.bytes().map(|b| format!("{b:02x}")).collect();
    format!("studio_tail_{hex}_")
}

/// The group a tail of `user` reads under in Studio run `run`. A group
/// belongs to one stream, so the feed needs no place in the name.
pub(in crate::services::nodedb) fn group_name(user: &str, run: &str) -> String {
    format!("{}{run}", group_prefix(user))
}

/// The groups in `listed` of `user`'s other Studio runs.
fn others_of(listed: &[String], user: &str, run: &str) -> Vec<String> {
    let prefix = group_prefix(user);
    let own = group_name(user, run);
    listed
        .iter()
        .filter(|g| g.starts_with(&prefix) && **g != own)
        .cloned()
        .collect()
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

/// Move a new group's cursor to the newest change the server holds, per
/// partition, and return the cursor that says so.
///
/// Each position comes from the server's own `SHOW PARTITIONS`, so the
/// commit never names a position the server did not report. An event that
/// arrives after the `SHOW` has a higher position and stays readable. A
/// partition with no retained event is not listed and stays at its start.
/// `SHOW PARTITIONS` scans the whole buffer: it runs once, at open.
async fn start_now(client: &NativeClient, feed: &str, group: &str) -> Result<Cursor, StudioError> {
    let latest = decode::latest_positions(&to_table(
        &client.query(&format!("SHOW PARTITIONS ON {feed}")).await?,
    ))?;
    let mut cursor = Cursor::default();
    for (partition, pos) in latest {
        client
            .query(&format!(
                "COMMIT OFFSET PARTITION {partition} AT {pos} ON {feed} CONSUMER GROUP {group}"
            ))
            .await?;
        cursor.returned([(partition, pos)]);
        cursor.committed(partition, pos);
    }
    Ok(cursor)
}

fn gone() -> StudioError {
    StudioError::Refused {
        reason: "This tail is no longer open: it was stopped, or Studio connected again since it opened. Start the tail again.".to_string(),
    }
}

impl NodeDbConnectionService {
    /// The object name in list id `id`, checked against the session's
    /// current database.
    pub(in crate::services::nodedb) fn listed<'a>(
        &self,
        id: &'a str,
        what: &str,
    ) -> Result<&'a str, StudioError> {
        let current = self
            .session
            .borrow()
            .as_ref()
            .map(|s| s.database.clone())
            .ok_or(StudioError::NotConnected)?;
        scoped(id, &current, what)
    }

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
                .filter(|t| {
                    format!("{}.{}", t.database, t.feed) == session.feed && t.group == session.group
                })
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

    /// Drop and create this run's group on `feed`, then remember the tail.
    /// A new group's cursor is the oldest event the server still holds:
    /// `TailStart::Now` moves it to the newest one first. A user who may
    /// not create a group gets the server's error.
    pub(in crate::services::nodedb) async fn open_tail(
        &self,
        id: &str,
        start: TailStart,
    ) -> Result<FeedSession, StudioError> {
        let (sid, user, database) = {
            let s = self.session.borrow();
            let s = s.as_ref().ok_or(StudioError::NotConnected)?;
            (s.id, s.user.clone(), s.database.clone())
        };
        let feed = scoped(id, &database, "change feed")?.to_string();
        let group = group_name(&user, run_id());
        if self.topic_names().await?.contains(&feed) {
            return Err(StudioError::Refused {
                reason: format!(
                    "A topic is also named `{feed}`, and NodeDB sends consumer-group statements on that name to the topic. Studio does not tail this feed."
                ),
            });
        }
        let client = self.client(Some(&database))?;
        let others = others_of(&groups_on(&client, &feed).await?, &user, run_id());
        if others.len() >= MAX_OTHER_RUNS {
            return Err(StudioError::Refused {
                reason: format!(
                    "{} tail groups of yours from other Studio windows or runs sit on `{feed}`: {}. Studio does not drop them, because a live window can be reading one. Close the other windows, or drop the leftover groups in Query with DROP CONSUMER GROUP <name> ON {feed}.",
                    others.len(),
                    others.join(", ")
                ),
            });
        }
        drop_group(&client, &group, &feed).await?;
        client
            .query(&format!("CREATE CONSUMER GROUP {group} ON {feed}"))
            .await?;
        if !groups_on(&client, &feed).await?.contains(&group) {
            return Err(not_applied(&format!("CREATE CONSUMER GROUP {group}")));
        }
        let cursor = match start {
            TailStart::Oldest => Cursor::default(),
            TailStart::Now => match start_now(&client, &feed, &group).await {
                Ok(cursor) => cursor,
                Err(e) => {
                    // Half a start is no start: nothing reads this group.
                    let _ = drop_group(&client, &group, &feed).await;
                    return Err(e);
                }
            },
        };
        let id = next_id();
        let registered = {
            let mut s = self.session.borrow_mut();
            match s.as_mut().filter(|s| s.id == sid) {
                Some(s) => {
                    // One tail per feed and database in this run: an
                    // earlier one shared this group, which the drop above
                    // just replaced.
                    s.tails
                        .retain(|_, t| !(t.feed == feed && t.database == database));
                    s.tails.insert(
                        id,
                        Tail {
                            feed: feed.clone(),
                            database: database.clone(),
                            group: group.clone(),
                            cursor,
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
        Ok(FeedSession {
            id,
            // The list id, so the view can match the session to its row.
            feed: format!("{database}.{feed}"),
            group,
            others,
        })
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
    fn the_group_is_unique_per_exact_user_name_and_studio_run() {
        let run = "0a1b2c3d";
        let alice = group_name("Alice", run);
        assert_ne!(alice, group_name("alice", run), "users differ by case");
        assert_ne!(alice, group_name("Alice", "ffffffff"), "runs differ");
        assert_eq!(alice, group_name("Alice", run), "fixed within a run");
        // Any user name gives a bare lowercase identifier.
        for user in ["Alice", "a b", "a;b", "é", "a-b", "a_b"] {
            let g = group_name(user, run);
            assert_eq!(object(&g, "group").ok(), Some(g.as_str()), "{user}");
        }
        assert_eq!(run_id().len(), 8);
        assert_eq!(run_id(), run_id());
    }

    #[test]
    fn a_user_sees_only_their_own_groups_of_other_runs() {
        let run = "0a1b2c3d";
        let listed = [
            group_name("a", run),
            group_name("a", "11111111"),
            group_name("a_b", "22222222"),
            group_name("A", "33333333"),
            "billing".to_string(),
            "studio_tail_a".to_string(),
        ];
        assert_eq!(others_of(&listed, "a", run), [group_name("a", "11111111")]);
        assert!(others_of(&listed, "b", run).is_empty());
    }

    #[test]
    fn an_action_runs_only_on_the_database_its_list_came_from() {
        assert_eq!(
            scoped("analytics.orders", "analytics", "feed").ok(),
            Some("orders")
        );
        let e = scoped("staging.orders", "prod", "feed").expect_err("another database");
        assert!(matches!(e, StudioError::Refused { .. }), "{e:?}");
        let text = e.to_string();
        assert!(
            text.contains("`staging`") && text.contains("`prod`") && text.contains("Refresh"),
            "{text}"
        );
        for bad in ["orders", "prod.Orders", "prod.a-b", ".orders"] {
            assert!(scoped(bad, "prod", "feed").is_err(), "{bad}");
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
            others: Vec::new(),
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
