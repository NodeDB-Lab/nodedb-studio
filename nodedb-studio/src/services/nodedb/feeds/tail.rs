//! Studio's tail on a change feed: one consumer group per user, Studio run
//! and feed.
//!
//! A NodeDB 0.7.0 consumer group is durable catalog state of one database.
//! It survives a closed connection, a Studio crash and any idle time, and
//! only `DROP CONSUMER GROUP` (or dropping its stream) ends it. The group's
//! name is fixed per exact user name and Studio run (`group_name`). Opening
//! a tail drops and creates this run's group, and closing drops it.
//!
//! Two Studio windows (two runs) of one user never share a group. When a
//! tail opens, Studio drops the groups of the user's runs that ended on
//! this machine (`runs`): a quit or a crash leaks one. It keeps and reports
//! the rest, which a live window can be reading, and refuses a new tail
//! once `MAX_OTHER_RUNS` of them sit on the feed.
//!
//! The service keeps each open tail with the client it opened on
//! (`NodeDbConnectionService::tails`). Its reads, commits and close run on
//! that client, so a close after a database pick or a reconnect drops the
//! group where it lives, never a same-named group of the new database.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use nodedb_client::NodeDbError;

use crate::models::feeds::{FeedEvent, FeedSession, TailStart};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::feeds::cursor::Cursor;
use crate::services::nodedb::feeds::write::names;
use crate::services::nodedb::feeds::{decode, runs};
use crate::services::nodedb::service::{next_id, to_table};
use crate::services::nodedb::sql::ident;
use crate::services::nodedb::workbench::conn::CONTROL_LIMIT;

/// One open tail: Studio's consumer group on a feed, and how far it read.
pub(in crate::services::nodedb) struct Tail {
    pub feed: String,
    pub group: String,
    /// The client of the session and database the tail opened on.
    pub client: Rc<NativeClient>,
    pub cursor: Cursor,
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
    ident(name, what)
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

/// A feed in `NodeDbConnectionService::closing` until this drops, on any
/// end of the close: done, failed, past its limit or dropped.
// ponytail: two closes of one feed name, in two databases, share the entry.
// The first to end frees it. Key by database too if that ever matters.
struct Closing<'a>(&'a RefCell<HashSet<String>>, String);

impl<'a> Closing<'a> {
    fn start(set: &'a RefCell<HashSet<String>>, feed: &str) -> Self {
        set.borrow_mut().insert(feed.to_string());
        Self(set, feed.to_string())
    }
}

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        self.0.borrow_mut().remove(&self.1);
    }
}

/// What a read or commit past its limit says.
const ENDED: &str = "Studio ended this tail. Start the tail again.";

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

/// Drop `group` on `feed`, present or not.
///
/// `IF EXISTS` trails the statement: on 0.7.0 the leading form answers a
/// present group with a parse error (native 5001), because the handler
/// reads the name at a fixed position. `live_feeds_the_server_behaves_as_the_tail_expects`
/// checks both forms.
async fn drop_group(client: &NativeClient, group: &str, feed: &str) -> Result<(), StudioError> {
    client
        .query(&format!("DROP CONSUMER GROUP {group} ON {feed} IF EXISTS"))
        .await?;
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
        reason: "This tail is no longer open: it was stopped. Start the tail again.".to_string(),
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

    /// The feed, group and client of open tail `session`.
    fn tail_of(
        &self,
        session: &FeedSession,
    ) -> Result<(String, String, Rc<NativeClient>), StudioError> {
        let tails = self.tails.borrow();
        let t = tails.get(&session.id).ok_or_else(gone)?;
        Ok((t.feed.clone(), t.group.clone(), t.client.clone()))
    }

    /// Run `call` of tail `id` on its `client` within the control limit.
    /// Past it the tail ends, and the error says `after`. Its client leaves
    /// the session too: the
    /// dropped call hands its stuck connection back to the client's pool,
    /// and the next caller would wait on it. No other client is dropped.
    async fn bounded<T>(
        &self,
        id: u64,
        client: &Rc<NativeClient>,
        after: &str,
        call: impl Future<Output = Result<T, StudioError>>,
    ) -> Result<T, StudioError> {
        let limit = self.answer_limit.get().unwrap_or(CONTROL_LIMIT);
        tokio::time::timeout(limit, call).await.unwrap_or_else(|_| {
            self.tails.borrow_mut().remove(&id);
            if let Some(session) = self.session.borrow_mut().as_mut() {
                session.drop_this_client(client);
            }
            Err(StudioError::Refused {
                reason: format!("The server did not answer within {limit:?}. {after}"),
            })
        })
    }

    /// Run `f` on open tail `id`, if it is still open.
    fn with_tail(&self, id: u64, f: impl FnOnce(&mut Tail)) {
        if let Some(t) = self.tails.borrow_mut().get_mut(&id) {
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
        // A connect or a database switch waits until the open is done.
        let _write = self.writing();
        self.limited(async {
            let user = self
                .session
                .borrow()
                .as_ref()
                .map(|s| s.user.clone())
                .ok_or(StudioError::NotConnected)?;
            // Every step, and the tail later, runs on this client.
            let (client, database) = self.here()?;
            let feed = scoped(id, &database, "change feed")?.to_string();
            if self.closing.borrow().contains(&feed) {
                return Err(StudioError::Refused {
                    reason: format!(
                        "Studio is still closing the last tail on {feed}. Try again in a moment."
                    ),
                });
            }
            let group = group_name(&user, run_id());
            if names(&client, "SHOW TOPICS").await?.contains(&feed) {
                return Err(StudioError::Refused {
                    reason: format!(
                        "A topic is also named `{feed}`, and NodeDB sends consumer-group statements on that name to the topic. Studio does not tail this feed."
                    ),
                });
            }
            let mut others = Vec::new();
            for g in others_of(&groups_on(&client, &feed).await?, &user, run_id()) {
                let run = g.strip_prefix(&group_prefix(&user)).unwrap_or_default();
                if runs::ended(run) {
                    drop_group(&client, &g, &feed).await?;
                } else {
                    others.push(g);
                }
            }
            if others.len() >= MAX_OTHER_RUNS {
                return Err(StudioError::Refused {
                    reason: format!(
                        "{} tail groups of yours from other Studio windows or runs sit on `{feed}`: {}. Studio cannot show that their windows have closed, so it does not drop them. Close the other windows, or drop the leftover groups in Query with DROP CONSUMER GROUP <name> ON {feed}.",
                        others.len(),
                        others.join(", ")
                    ),
                });
            }
            // Before the group exists: without the lock it looks ended.
            runs::hold(run_id());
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
            let mut tails = self.tails.borrow_mut();
            // One tail per feed on this client in this run: an earlier one
            // shared this group, which the drop above just replaced.
            tails.retain(|_, t| !(t.feed == feed && Rc::ptr_eq(&t.client, &client)));
            tails.insert(
                id,
                Tail {
                    feed: feed.clone(),
                    group: group.clone(),
                    client,
                    cursor,
                },
            );
            Ok(FeedSession {
                id,
                // The list id, so the view can match the session to its row.
                feed: format!("{database}.{feed}"),
                group,
                others,
            })
        })
        .await
    }

    /// Up to `limit` events after the group's cursor, oldest first. The
    /// read never moves the cursor: a repeat returns the same events.
    pub(in crate::services::nodedb) async fn read_tail(
        &self,
        session: &FeedSession,
        limit: usize,
    ) -> Result<Vec<FeedEvent>, StudioError> {
        let (feed, group, client) = self.tail_of(session)?;
        let sql = format!("SELECT * FROM STREAM {feed} CONSUMER GROUP {group} LIMIT {limit}");
        let read = self
            .bounded(session.id, &client, ENDED, async {
                decode::events(&to_table(&client.query(&sql).await?))
            })
            .await?;
        // Recorded only once the read is in hand: a dropped call records
        // nothing, so nothing it fetched can be committed.
        self.with_tail(session.id, |t| {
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
        // No write guard: the tail's own client takes the commit, so a
        // switch cannot redirect it.
        let (feed, group, client) = self.tail_of(session)?;
        self.bounded(session.id, &client, ENDED, async {
            let due = self
                .tails
                .borrow()
                .get(&session.id)
                .map(|t| t.cursor.due())
                .unwrap_or_default();
            for (partition, pos) in due {
                // A close meanwhile ended the tail. A later COMMIT could land
                // on the next tail's group of the same name.
                if !self.tails.borrow().contains_key(&session.id) {
                    return Err(gone());
                }
                let sql = format!(
                    "COMMIT OFFSET PARTITION {partition} AT {pos} ON {feed} CONSUMER GROUP {group}"
                );
                client.query(&sql).await?;
                // An unconfirmed commit stays due. Sending the same position
                // again is safe: the server accepts an equal offset.
                self.with_tail(session.id, |t| t.cursor.committed(partition, pos));
            }
            Ok(())
        })
        .await
    }

    /// Forget the tail, then drop its group on the client it opened on,
    /// whatever session or database is current now. The tail ends in Studio
    /// even when the drop fails, and this run's next open on the feed
    /// removes the group.
    pub(in crate::services::nodedb) async fn close_tail(
        &self,
        session: &FeedSession,
    ) -> Result<(), StudioError> {
        let tail = self
            .tails
            .borrow_mut()
            .remove(&session.id)
            .ok_or_else(gone)?;
        let _closing = Closing::start(&self.closing, &tail.feed);
        let after = "The tail is stopped. Its consumer group can stay on the server until Studio opens a tail on the feed again on this computer.";
        self.bounded(session.id, &tail.client, after, async {
            drop_group(&tail.client, &tail.group, &tail.feed).await?;
            if groups_on(&tail.client, &tail.feed)
                .await?
                .contains(&tail.group)
            {
                return Err(not_applied(&format!("DROP CONSUMER GROUP {}", tail.group)));
            }
            Ok(())
        })
        .await
    }

    /// Forget every tail on `feed` that `client` opened: dropping the stream
    /// dropped their groups.
    pub(in crate::services::nodedb) fn forget_tails(&self, client: &Rc<NativeClient>, feed: &str) {
        self.tails
            .borrow_mut()
            .retain(|_, t| !(t.feed == feed && Rc::ptr_eq(&t.client, client)));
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
            assert_eq!(ident(&g, "group").ok(), Some(g.as_str()), "{user}");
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
            Err(StudioError::Refused { .. })
        ));
        assert!(matches!(
            svc.commit_tail(&s).await,
            Err(StudioError::Refused { .. })
        ));
        assert!(matches!(
            svc.close_tail(&s).await,
            Err(StudioError::Refused { .. })
        ));
        assert_eq!(svc.writes.get(), 0, "no call keeps the write guard");
    }

    /// A tail's calls never hold the switch guard. One that gets no answer
    /// ends the tail, and its stuck client leaves the session with it. No
    /// other client does.
    #[tokio::test]
    async fn a_tail_call_leaves_a_switch_free_and_ends_at_its_limit() {
        use crate::services::nodedb::feeds::cursor::Pos;
        let (_server, svc) = crate::services::nodedb::service::silent();
        let client = svc.client(Some("default")).expect("a client");
        let other = svc.client(Some("other")).expect("a client");
        let s = FeedSession {
            id: 7,
            feed: "default.f".into(),
            group: "g".into(),
            others: Vec::new(),
        };
        let open = || {
            let mut cursor = Cursor::default();
            cursor.returned([(0, Pos::parse("1:2:3").expect("a position"))]);
            svc.tails.borrow_mut().insert(
                7,
                Tail {
                    feed: "f".into(),
                    group: "g".into(),
                    client: client.clone(),
                    cursor,
                },
            );
        };
        let in_flight = async {
            tokio::task::yield_now().await;
            svc.writes.get()
        };

        open();
        let (commit, writes) = tokio::join!(svc.commit_tail(&s), in_flight);
        assert_eq!(writes, 0, "a commit leaves a switch free");
        assert!(
            matches!(commit, Err(StudioError::Refused { .. })),
            "{commit:?}"
        );
        assert!(svc.tails.borrow().is_empty(), "the commit ended the tail");
        assert!(
            !Rc::ptr_eq(&svc.client(Some("default")).expect("a client"), &client),
            "the stuck client left the session"
        );
        assert!(
            Rc::ptr_eq(&svc.client(Some("other")).expect("a client"), &other),
            "another database's client stays"
        );

        open();
        let read = svc.read_tail(&s, 1).await;
        assert!(matches!(read, Err(StudioError::Refused { .. })), "{read:?}");
        assert!(svc.tails.borrow().is_empty(), "the read ended the tail");

        open();
        let in_flight = async {
            tokio::task::yield_now().await;
            svc.writes.get()
        };
        let (close, writes) = tokio::join!(svc.close_tail(&s), in_flight);
        assert_eq!(writes, 0, "a close leaves a switch free");
        let text = close.expect_err("no answer").to_string();
        assert!(
            text.contains("stopped") && !text.contains("Start the tail again"),
            "a close after the user's own Stop: {text}"
        );
    }
    /// The server orders a close's DROP and an open's CREATE of one group by
    /// its own lock, not by send order. So an open waits for a close of the
    /// same feed, and only of the same feed.
    #[tokio::test]
    async fn an_open_is_refused_while_a_close_of_its_feed_runs() {
        let (_server, svc) = crate::services::nodedb::service::silent();
        let client = svc.client(Some("default")).expect("a client");
        svc.tails.borrow_mut().insert(
            7,
            Tail {
                feed: "f".into(),
                group: "g".into(),
                client,
                cursor: Cursor::default(),
            },
        );
        let s = FeedSession {
            id: 7,
            feed: "default.f".into(),
            group: "g".into(),
            others: Vec::new(),
        };
        let opens = async {
            tokio::task::yield_now().await;
            (
                svc.open_tail("default.f", TailStart::Now).await,
                svc.open_tail("default.other", TailStart::Now).await,
            )
        };
        let (_, (same, other)) = tokio::join!(svc.close_tail(&s), opens);
        assert!(
            matches!(&same, Err(StudioError::Refused { reason }) if reason.contains("still closing")),
            "{same:?}"
        );
        assert!(
            !format!("{other:?}").contains("still closing"),
            "another feed opens: {other:?}"
        );
        assert!(
            !format!("{:?}", svc.open_tail("default.f", TailStart::Now).await)
                .contains("still closing"),
            "the close ended"
        );
    }
}
