//! Change feed tests against a live NodeDB 0.7.0 server: see
//! `service::live`. Objects are named `st7_*`.

use std::collections::BTreeSet;
use std::time::Duration;

use crate::models::feeds::draft::{CheckStatus, FeedDraft};
use crate::models::feeds::{ChangeOp, FeedEvent, FeedSession, TailStart};
use crate::services::connection_service::ConnectionService;
use crate::services::error::StudioError;
use crate::services::feed_data::FeedData;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::feeds::tail::group_name;
use crate::services::nodedb::service::{live, live_as, to_table};
use crate::state::connections_registry::Credentials;

const COLL: &str = "st7_src";

async fn quietly(svc: &NodeDbConnectionService, sqls: &[&str]) {
    let client = svc.client(None).expect("a session");
    for sql in sqls {
        let _ = client.query(sql).await;
    }
}

/// `feed` again, empty and with no groups, on `COLL`.
async fn fresh_feed(svc: &NodeDbConnectionService, feed: &str) {
    quietly(
        svc,
        &[
            &format!("CREATE COLLECTION {COLL}"),
            &format!("DROP CHANGE STREAM {feed}"),
        ],
    )
    .await;
    svc.client(None)
        .expect("a session")
        .query(&format!("CREATE CHANGE STREAM {feed} ON {COLL}"))
        .await
        .expect("the stream is created");
}

async fn upsert(svc: &NodeDbConnectionService, ids: &[&str]) {
    let client = svc.client(None).expect("a session");
    for id in ids {
        client
            .query(&format!("UPSERT INTO {COLL} (id, n) VALUES ('{id}', 1)"))
            .await
            .expect("the row is written");
    }
}

/// Read until `want` events came back or ten seconds passed. A write can
/// take seconds to show in a read.
async fn read_until(
    svc: &NodeDbConnectionService,
    session: &FeedSession,
    limit: usize,
    want: usize,
) -> Vec<FeedEvent> {
    let mut last = Vec::new();
    for _ in 0..40 {
        last = svc.read_feed_events(session, limit).await.expect("a read");
        if last.len() >= want {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    last
}

/// The list id of `name` in the probe's database.
fn id(name: &str) -> String {
    format!("default.{name}")
}

fn records(events: &[FeedEvent]) -> BTreeSet<String> {
    events.iter().map(|e| e.record_id.clone()).collect()
}

fn records_of(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|s| s.to_string()).collect()
}

async fn groups_on(svc: &NodeDbConnectionService, feed: &str) -> Vec<String> {
    let table = to_table(
        &svc.client(None)
            .expect("a session")
            .query(&format!("SHOW CONSUMER GROUPS ON {feed}"))
            .await
            .expect("groups list"),
    );
    super::decode::group_names(&table).expect("decodes")
}

/// Wait until the server's buffer holds `want` events of `feed`, seen by a
/// second group, so a read by the tail's own group is not needed for it.
async fn buffered(svc: &NodeDbConnectionService, feed: &str, watcher: &str, want: usize) {
    let client = svc.client(None).expect("a session");
    let sql = format!("SELECT * FROM STREAM {feed} CONSUMER GROUP {watcher} LIMIT 1000");
    for _ in 0..40 {
        let rows = client
            .query(&sql)
            .await
            .expect("the watcher reads")
            .rows
            .len();
        if rows >= want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the server never held {want} events of {feed}");
}

fn creds() -> Credentials {
    let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("set {n}"));
    Credentials {
        username: var("NODEDB_PROBE_USER"),
        password: Some(var("NODEDB_PROBE_PASSWORD")),
        ..Credentials::default()
    }
}

/// The bug this guards against: a bare `COMMIT OFFSETS` commits the
/// server's tail, so events written after the read and events past the
/// read's LIMIT were skipped. The tail must commit only what it returned.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_feeds_a_commit_never_passes_what_was_read() {
    const FEED: &str = "st7_skip";
    let svc = live().await;
    fresh_feed(&svc, FEED).await;
    let session = svc
        .open_feed_session(&id(FEED), TailStart::Now)
        .await
        .expect("the tail opens");
    assert!(groups_on(&svc, FEED).await.contains(&session.group));
    const WATCHER: &str = "st7_watch";
    quietly(
        &svc,
        &[&format!("CREATE CONSUMER GROUP {WATCHER} ON {FEED}")],
    )
    .await;

    upsert(&svc, &["k1", "k2", "k3", "k4"]).await;
    buffered(&svc, FEED, WATCHER, 4).await;
    let first = svc.read_feed_events(&session, 2).await.expect("a read");
    assert_eq!(records(&first), records_of(&["k1", "k2"]), "LIMIT 2");
    // The server's tail moves past what the tail read, and the commit
    // happens only once the server holds every event: a bare COMMIT
    // OFFSETS here would commit k6 and skip k3 to k6.
    upsert(&svc, &["k5", "k6"]).await;
    buffered(&svc, FEED, WATCHER, 6).await;
    svc.commit_feed_offsets(&session)
        .await
        .expect("the commit runs");

    let rest = read_until(&svc, &session, 100, 4).await;
    let mut all = records(&first);
    all.extend(records(&rest));
    assert_eq!(
        all,
        records_of(&["k1", "k2", "k3", "k4", "k5", "k6"]),
        "every event arrives once the commit is past: first {first:?}, rest {rest:?}"
    );
    assert!(
        records(&first).is_disjoint(&records(&rest)),
        "a committed event is not read again"
    );
    // The same events and order carry the same ids: the tail dedups by id.
    assert!(rest.iter().all(|e| e.id.contains('@')));

    svc.close_feed_session(&session)
        .await
        .expect("the tail closes");
    assert!(!groups_on(&svc, FEED).await.contains(&session.group));
    quietly(&svc, &[&format!("DROP CHANGE STREAM {FEED}")]).await;
}

/// A tail from now skips what the server held when it opened, and shows
/// what arrives after. A tail from the oldest change shows both.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_feeds_a_tail_starts_now_or_at_the_oldest_change() {
    const FEED: &str = "st7_start";
    const WATCHER: &str = "st7_startw";
    let svc = live().await;
    fresh_feed(&svc, FEED).await;
    quietly(
        &svc,
        &[&format!("CREATE CONSUMER GROUP {WATCHER} ON {FEED}")],
    )
    .await;
    upsert(&svc, &["s1", "s2"]).await;
    buffered(&svc, FEED, WATCHER, 2).await;

    let now = svc
        .open_feed_session(&id(FEED), TailStart::Now)
        .await
        .expect("opens from now");
    // Nothing is due: the open committed the server's own positions.
    svc.commit_feed_offsets(&now)
        .await
        .expect("nothing to commit");
    upsert(&svc, &["s3"]).await;
    buffered(&svc, FEED, WATCHER, 3).await;
    let read = read_until(&svc, &now, 100, 1).await;
    assert_eq!(records(&read), records_of(&["s3"]), "only what came after");
    svc.close_feed_session(&now).await.expect("closes");

    let oldest = svc
        .open_feed_session(&id(FEED), TailStart::Oldest)
        .await
        .expect("opens from the oldest");
    let read = read_until(&svc, &oldest, 100, 3).await;
    assert_eq!(records(&read), records_of(&["s1", "s2", "s3"]));
    svc.close_feed_session(&oldest).await.expect("closes");
    quietly(&svc, &[&format!("DROP CHANGE STREAM {FEED}")]).await;
}

/// Reads repeat until a commit. Reopening in one Studio run replaces the
/// run's own group. The group of a run that ended on this machine is
/// dropped. Other runs' groups are reported, left alone, and capped.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_feeds_reads_repeat_and_only_ended_runs_groups_go() {
    const FEED: &str = "st7_rep";
    let svc = live().await;
    fresh_feed(&svc, FEED).await;
    let first = svc
        .open_feed_session(&id(FEED), TailStart::Now)
        .await
        .expect("the tail opens");
    upsert(&svc, &["r1", "r2"]).await;
    let once = read_until(&svc, &first, 100, 2).await;
    let twice = svc.read_feed_events(&first, 100).await.expect("a read");
    assert_eq!(
        records(&once),
        records(&twice),
        "a read without a commit repeats"
    );
    svc.commit_feed_offsets(&first).await.expect("commits");
    let after = svc.read_feed_events(&first, 100).await.expect("a read");
    assert!(records(&after).is_disjoint(&records(&once)));
    // An empty read commits nothing and is no error.
    svc.commit_feed_offsets(&first)
        .await
        .expect("nothing to commit");

    // Groups this user's other Studio runs left on the feed. Run e ended
    // on this machine, run f is live, and runs a to c are unknown.
    let user = creds().username;
    let group = |run: &str| group_name(&user, run);
    let dir = super::runs::dir().expect("a lock directory");
    let _live = super::runs::hold_in(&dir, "0000000f").expect("holds f");
    drop(super::runs::hold_in(&dir, "0000000e"));
    for run in ["0000000a", "0000000e", "0000000f"] {
        quietly(
            &svc,
            &[&format!("CREATE CONSUMER GROUP {} ON {FEED}", group(run))],
        )
        .await;
    }
    let again = svc
        .open_feed_session(&id(FEED), TailStart::Oldest)
        .await
        .expect("reopens");
    assert_eq!(again.group, first.group, "one group per user, run and feed");
    let mut others = again.others.clone();
    others.sort();
    assert_eq!(
        others,
        [group("0000000a"), group("0000000f")],
        "an unknown and a live run's groups are reported"
    );
    let replay = read_until(&svc, &again, 100, 2).await;
    assert!(
        records(&replay).is_superset(&records(&once)),
        "the recreated group starts over: {replay:?}"
    );
    let listed = groups_on(&svc, FEED).await;
    assert!(
        !listed.contains(&group("0000000e")),
        "an ended run's group is dropped"
    );
    assert!(
        listed.contains(&group("0000000a")) && listed.contains(&group("0000000f")),
        "the others are left alone"
    );
    for run in ["0000000b", "0000000c"] {
        quietly(
            &svc,
            &[&format!("CREATE CONSUMER GROUP {} ON {FEED}", group(run))],
        )
        .await;
    }
    assert!(matches!(
        svc.open_feed_session(&id(FEED), TailStart::Now).await,
        Err(StudioError::Refused { .. })
    ));
    svc.close_feed_session(&again).await.expect("closes");
    let mut left = groups_on(&svc, FEED).await;
    left.sort();
    assert_eq!(
        left,
        ["0000000a", "0000000b", "0000000c", "0000000f"].map(group),
        "only the other runs' groups remain"
    );
    quietly(&svc, &[&format!("DROP CHANGE STREAM {FEED}")]).await;
}

/// Feeds and groups belong to one database. A tail closes on the session
/// and database that opened it, after a database pick and after a connect,
/// and never touches the same-named group of the new database.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_feeds_a_tail_closes_where_it_opened() {
    const FEED: &str = "st7_scoped";
    const DB2: &str = "st7_db2";
    let svc = live().await;
    fresh_feed(&svc, FEED).await;
    quietly(&svc, &[&format!("CREATE DATABASE {DB2}")]).await;
    let home = svc.client(None).expect("a session");
    let db2 = svc.client(Some(DB2)).expect("a session");
    for sql in [
        format!("CREATE COLLECTION {COLL}"),
        format!("DROP CHANGE STREAM {FEED}"),
        format!("CREATE CHANGE STREAM {FEED} ON {COLL} WITH (INCLUDE='DELETE')"),
    ] {
        let _ = db2.query(&sql).await;
    }
    let groups = |c: std::rc::Rc<crate::services::nodedb::client::NativeClient>| async move {
        let table = to_table(
            &c.query(&format!("SHOW CONSUMER GROUPS ON {FEED}"))
                .await
                .expect("groups list"),
        );
        super::decode::group_names(&table).expect("decodes")
    };

    let tail = svc
        .open_feed_session(&id(FEED), TailStart::Now)
        .await
        .expect("opens in default");
    db2.query(&format!("CREATE CONSUMER GROUP {} ON {FEED}", tail.group))
        .await
        .expect("the same group name is free in the other database");
    svc.select_database(DB2).await.expect("switches");
    let listed = svc.change_feeds().await.expect("lists");
    let ours = listed.iter().find(|f| f.name == FEED).expect("db2 has one");
    assert_eq!(ours.id, format!("{DB2}.{FEED}"));
    assert_eq!(ours.operations, [ChangeOp::Delete], "db2's own feed");
    assert!(matches!(
        svc.delete_feed(&id(FEED)).await,
        Err(StudioError::Refused { .. })
    ));
    svc.close_feed_session(&tail)
        .await
        .expect("closes after a pick");
    assert!(
        !groups(home.clone()).await.contains(&tail.group),
        "dropped where it opened"
    );
    assert!(
        groups(db2.clone()).await.contains(&tail.group),
        "db2's group stays"
    );

    svc.select_database("default").await.expect("switches back");
    let old = svc
        .open_feed_session(&id(FEED), TailStart::Now)
        .await
        .expect("opens");
    svc.connect("probe", &creds())
        .await
        .expect("connects again");
    svc.close_feed_session(&old)
        .await
        .expect("closes on the session that opened it");
    assert!(!groups(home).await.contains(&old.group));

    let _ = db2.query(&format!("DROP CHANGE STREAM {FEED}")).await;
    quietly(&svc, &[&format!("DROP CHANGE STREAM {FEED}")]).await;
}

/// What the tail's code relies on, checked over the native protocol. A
/// failure means the server changed: revisit the function each part names.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_feeds_the_server_behaves_as_the_tail_expects() {
    const FEED: &str = "st7_facts";
    const GROUP: &str = "st7_facts_g";
    const WATCHER: &str = "st7_facts_w";
    let svc = live().await;
    fresh_feed(&svc, FEED).await;
    let client = svc.client(None).expect("a session");

    // `drop_group`: the leading IF EXISTS fails on a present group. The
    // trailing one drops it, then answers an absent one.
    client
        .query(&format!("CREATE CONSUMER GROUP {GROUP} ON {FEED}"))
        .await
        .expect("creates");
    let leading = client
        .query(&format!("DROP CONSUMER GROUP IF EXISTS {GROUP} ON {FEED}"))
        .await;
    println!("leading IF EXISTS on a present group: {leading:?}");
    assert!(leading.is_err());
    for _ in 0..2 {
        client
            .query(&format!("DROP CONSUMER GROUP {GROUP} ON {FEED} IF EXISTS"))
            .await
            .expect("the trailing form");
    }
    assert!(!groups_on(&svc, FEED).await.contains(&GROUP.to_string()));

    // `cursor`: a bare COMMIT OFFSETS commits what the group read last. On
    // 0.7.0 it committed the buffer's tail, and skipped f2 and f3.
    for g in [GROUP, WATCHER] {
        client
            .query(&format!("CREATE CONSUMER GROUP {g} ON {FEED}"))
            .await
            .expect("creates");
    }
    upsert(&svc, &["f1", "f2", "f3"]).await;
    buffered(&svc, FEED, WATCHER, 3).await;
    let read = |limit: usize| {
        let client = client.clone();
        async move {
            client
                .query(&format!(
                    "SELECT * FROM STREAM {FEED} CONSUMER GROUP {GROUP} LIMIT {limit}"
                ))
                .await
                .expect("reads")
                .rows
                .len()
        }
    };
    assert_eq!(read(1).await, 1);
    client
        .query(&format!("COMMIT OFFSETS ON {FEED} CONSUMER GROUP {GROUP}"))
        .await
        .expect("the bare commit runs");
    assert_eq!(read(100).await, 2, "f2 and f3 are still unread");

    // `set_feed_paused`: no ALTER pauses a stream.
    let pause = client
        .query(&format!("ALTER CHANGE STREAM {FEED} PAUSE"))
        .await;
    println!("ALTER CHANGE STREAM .. PAUSE: {pause:?}");
    assert!(pause.is_err());
    quietly(&svc, &[&format!("DROP CHANGE STREAM {FEED}")]).await;
}

/// A user who may not create a group gets the server's refusal, never an
/// empty tail.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_feeds_a_reader_cannot_open_a_tail() {
    const FEED: &str = "st7_ro";
    let admin = live().await;
    fresh_feed(&admin, FEED).await;
    quietly(
        &admin,
        &["CREATE USER st7_ro WITH PASSWORD 'sprobe-ro-1' ROLE readonly"],
    )
    .await;
    let (reader, _) = live_as("st7_ro", "sprobe-ro-1").await;
    let e = reader
        .open_feed_session(&id(FEED), TailStart::Now)
        .await
        .expect_err("a readonly user cannot create a group");
    assert!(
        !matches!(e, StudioError::Refused { .. }),
        "the server's error: {e:?}"
    );
    assert!(
        reader
            .change_feeds()
            .await
            .expect("lists")
            .iter()
            .any(|f| f.name == FEED),
        "a reader still lists feeds"
    );
    quietly(&admin, &[&format!("DROP CHANGE STREAM {FEED}")]).await;
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_feeds_create_checks_reads_back_and_deletes() {
    const FEED: &str = "st7_new";
    const TOPIC: &str = "st7_clash";
    let svc = live().await;
    quietly(
        &svc,
        &[
            &format!("CREATE COLLECTION {COLL}"),
            &format!("DROP CHANGE STREAM {FEED}"),
            &format!("DROP TOPIC {TOPIC}"),
            &format!("CREATE TOPIC {TOPIC}"),
        ],
    )
    .await;
    let mut draft = FeedDraft::plain(&format!("default.{COLL}"));
    draft.name = FEED.into();
    draft.toggle(ChangeOp::Delete);
    let preview = svc.preview_feed(&draft).await.expect("previews");
    assert!(preview.can_create(), "{:?}", preview.checks);
    assert_eq!((preview.schema, preview.sample), (None, None));

    let created = svc.create_feed(&draft).await.expect("creates");
    assert_eq!(created.name, FEED);
    assert_eq!(created.id, id(FEED));
    // A row of another database's list never reaches this one.
    assert!(matches!(
        svc.delete_feed(&format!("st7_otherdb.{FEED}")).await,
        Err(StudioError::Refused { .. })
    ));
    assert_eq!(created.collection, COLL);
    assert_eq!(created.operations, [ChangeOp::Insert, ChangeOp::Update]);
    assert_eq!((created.delivery, created.settings), (None, None));
    let names: Vec<String> = svc
        .change_feeds()
        .await
        .expect("lists")
        .into_iter()
        .map(|f| f.name)
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "sorted by name");
    assert!(names.iter().any(|n| n == FEED));
    assert!(
        svc.feed_consumers(&id(FEED))
            .await
            .expect("consumers")
            .is_empty()
    );

    assert!(matches!(
        svc.create_feed(&draft).await,
        Err(StudioError::Refused { .. })
    ));
    let mut clash = draft.clone();
    clash.name = TOPIC.into();
    let checks = svc.preview_feed(&clash).await.expect("previews").checks;
    assert!(checks.iter().any(|c| c.status == CheckStatus::Fail));
    assert!(matches!(
        svc.create_feed(&clash).await,
        Err(StudioError::Refused { .. })
    ));
    let mut missing = draft.clone();
    missing.name = "st7_ghost".into();
    missing.source = "default.st7_nosuch".into();
    assert!(matches!(
        svc.create_feed(&missing).await,
        Err(StudioError::Refused { .. })
    ));
    let mut settings = FeedDraft::blank(&format!("default.{COLL}"));
    settings.name = "st7_ghost".into();
    assert!(matches!(
        svc.create_feed(&settings).await,
        Err(StudioError::Refused { .. })
    ));
    assert!(
        !svc.change_feeds()
            .await
            .expect("lists")
            .iter()
            .any(|f| f.name == "st7_ghost")
    );

    svc.delete_feed(&id(FEED)).await.expect("deletes");
    assert!(
        !svc.change_feeds()
            .await
            .expect("lists")
            .iter()
            .any(|f| f.name == FEED)
    );
    assert!(
        svc.delete_feed(&id(FEED)).await.is_err(),
        "a missing feed is an error"
    );
    quietly(&svc, &[&format!("DROP TOPIC {TOPIC}")]).await;
}
