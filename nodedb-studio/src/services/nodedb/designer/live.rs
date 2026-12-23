//! Live Designer checks. Each test purges its own objects first and last,
//! so a second run starts clean.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::time::Duration;

use nodedb_client::native::pool::PoolConfig;

use crate::models::collection::{Attached, Profile};
use crate::models::designer::change::{ApplyReport, ChangeKind, ChangeReview, DryRun};
use crate::models::designer::ddl::statements;
use crate::models::designer::new::{
    Constraint, ConstraintKind, FIELD_TYPES, NewCollection, SchemaMode, Storage,
};
use crate::models::designer::{
    DesignCollection, DesignIndex, FieldsHeading, IndexChoice, ObjectState,
};
use crate::models::schema::FieldType;
use crate::services::designer_data::DesignerData;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::designer::apply::{outcome, request, send};
use crate::services::nodedb::explorer::records::table;
use crate::services::nodedb::service::{Session, live, live_as};
use crate::services::nodedb::workbench::conn::open;

const TEXT: FieldType = FieldType::String { max: None };

/// What the review says of a change whose parts are all in the catalog. It
/// cannot know more, so it never says to discard it.
const LISTED: &str = "The catalog lists every part of this change.";

async fn run(svc: &NodeDbConnectionService, sql: &str) {
    svc.client(None)
        .expect("a session")
        .query(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

async fn rows(svc: &NodeDbConnectionService, sql: &str) -> Vec<Vec<String>> {
    table(&svc.client(None).expect("a session"), sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .rows
}

async fn purge(svc: &NodeDbConnectionService, names: &[&str]) {
    for n in names {
        run(svc, &format!("DROP COLLECTION IF EXISTS {n} PURGE")).await;
    }
}

/// A form with a text key, as the engines other than flexible take it.
fn form(name: &str, storage: Storage, schema: SchemaMode) -> NewCollection {
    let mut f = NewCollection::blank("default");
    f.name = name.into();
    (f.storage, f.schema) = (storage, schema);
    f
}

fn strict(name: &str) -> ChangeKind {
    let mut f = form(name, Storage::Document, SchemaMode::Strict);
    f.add_field("body", TEXT, false, false);
    ChangeKind::CreateCollection(f)
}

fn index(name: &str, on: &str, choice: IndexChoice, field: &str) -> ChangeKind {
    ChangeKind::CreateIndex(DesignIndex {
        name: name.into(),
        collection: on.into(),
        kind: choice.kind(),
        unique: Some(choice.unique()),
        fields: vec![field.into()],
        vector: None,
        declared: None,
        state: ObjectState::Draft,
    })
}

async fn stage(svc: &NodeDbConnectionService, kind: ChangeKind) -> String {
    svc.stage_change(None, kind).await.expect("staged").id
}

async fn review(svc: &NodeDbConnectionService) -> ChangeReview {
    svc.review_changes().await.expect("review")
}

async fn apply(svc: &NodeDbConnectionService) -> ApplyReport {
    let r = review(svc).await;
    assert!(matches!(r.dry_run, DryRun::Completed { .. }), "{r:?}");
    svc.apply_changes(r.revision).await.expect("ran")
}

async fn applied(svc: &NodeDbConnectionService) {
    let report = apply(svc).await;
    assert_eq!(report.failed, None);
    assert!(svc.pending_changes().await.expect("pending").is_empty());
}

async fn staged_ids(svc: &NodeDbConnectionService) -> Vec<String> {
    let pending = svc.pending_changes().await.expect("pending");
    pending.into_iter().map(|c| c.id).collect()
}

async fn drawn(svc: &NodeDbConnectionService, name: &str) -> Option<DesignCollection> {
    let schema = svc.design_schema().await.expect("schema");
    schema.collection(name).cloned()
}

/// A create over a dropped name destroys the dropped data on 0.7.0. The
/// Designer's create does not, and the data comes back.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_a_dropped_collection_is_never_replaced() {
    let name = "studio_probe_ds_gone";
    let svc = live().await;
    purge(&svc, &[name]).await;
    run(
        &svc,
        &format!(
            "CREATE COLLECTION {name} (id TEXT PRIMARY KEY, n INT) WITH (engine='document_strict')"
        ),
    )
    .await;
    run(
        &svc,
        &format!("INSERT INTO {name} (id, n) VALUES ('kept', 42)"),
    )
    .await;
    run(&svc, &format!("DROP COLLECTION {name}")).await;
    assert!(drawn(&svc, name).await.is_none());

    let mut flexible = form(name, Storage::Document, SchemaMode::Flexible);
    flexible.add_field("body", TEXT, false, false);
    for change in [strict(name), ChangeKind::CreateCollection(flexible)] {
        let id = stage(&svc, change).await;
        // Twice: a second try must be as safe as the first one.
        for _ in 0..2 {
            let report = apply(&svc).await;
            assert!(report.applied.is_empty());
            let (failed, why) = report.failed.expect("refused");
            assert_eq!(failed, id);
            assert!(why.contains(&format!("UNDROP COLLECTION {name}")), "{why}");
            assert_eq!(staged_ids(&svc).await, [id.as_str()]);
        }
        svc.discard_change(&id).await.expect("discarded");
    }

    run(&svc, &format!("UNDROP COLLECTION {name}")).await;
    assert_eq!(
        rows(&svc, &format!("SELECT id, n FROM {name}")).await,
        [["kept", "42"]]
    );
    purge(&svc, &[name]).await;
}

/// Every storage type the form offers, with every field type it offers, a
/// required field, a check and each index its engine takes.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_each_engine_is_created_and_read_back() {
    let names = [
        "studio_probe_ds_flex",
        "studio_probe_ds_strict",
        "studio_probe_ds_kv",
        "studio_probe_ds_col",
        "studio_probe_ds_nokey",
    ];
    let svc = live().await;
    purge(&svc, &names).await;
    let mut made = Vec::new();
    for (name, storage, schema) in [
        (names[0], Storage::Document, SchemaMode::Flexible),
        (names[1], Storage::Document, SchemaMode::Strict),
        (names[2], Storage::KeyValue, SchemaMode::Strict),
        (names[3], Storage::Columnar, SchemaMode::Strict),
    ] {
        let mut f = form(name, storage, schema);
        for (i, ty) in FIELD_TYPES.into_iter().enumerate() {
            f.add_field(&format!("f{i}"), ty, i % 2 == 0, false);
        }
        f.add_constraint(ConstraintKind::Check);
        if let Some(Constraint::Check { expression, .. }) = f.constraints.last_mut() {
            *expression = " f2 > 0 AND (f1 <> 'it''s') ".into();
        }
        if storage == Storage::Document {
            f.add_constraint(ConstraintKind::Unique);
            if let Some(Constraint::Unique { fields, .. }) = f.constraints.last_mut() {
                *fields = vec!["f2".into()];
            }
            f.set_attached(Attached::FullText, true);
            f.set_attached(Attached::Vector, true);
        }
        stage(&svc, ChangeKind::CreateCollection(f.clone())).await;
        made.push(f);
    }
    // A typeguard names no key: this `id` is required and not primary.
    let mut keyless = form(names[4], Storage::Document, SchemaMode::Flexible);
    (keyless.fields[0].primary, keyless.fields[0].required) = (false, true);
    stage(&svc, ChangeKind::CreateCollection(keyless)).await;
    let r = review(&svc).await;
    assert_eq!((r.scan, r.locks, r.blocked), (None, None, None));
    assert_eq!(r.permission, "superuser");
    applied(&svc).await;

    for f in &made {
        let want = f.to_design();
        let found = drawn(&svc, &f.name).await.expect("drawn");
        assert_eq!(found.profile(), f.profile());
        assert_eq!(found.fields, want.fields, "{}", f.name);
        let flexible = f.profile() == Profile::Document;
        assert_eq!(found.heading, flexible.then_some(FieldsHeading::Declared));
        let pairs = |c: &DesignCollection| {
            let mut v: Vec<_> = c
                .indexes
                .iter()
                .map(|i| (i.name.clone(), i.kind, i.fields.clone()))
                .collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        assert_eq!(pairs(&found), pairs(&want));
        assert!(found.indexes.iter().all(|i| i.unique.is_none()));
        let checks = rows(&svc, &format!("SHOW CONSTRAINTS ON {}", f.name)).await;
        assert!(
            checks
                .iter()
                .any(|r| r.contains(&"f2 > 0 AND (f1 <> 'it''s')".to_string())),
            "{checks:?}"
        );
    }
    // The name is taken now, and the review says so before anything is sent.
    let taken = svc.stage_change(None, strict(names[1])).await;
    assert!(
        matches!(&taken, Err(e) if e.to_string().contains("already exists")),
        "{taken:?}"
    );
    purge(&svc, &names).await;
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_each_index_kind_is_created_and_read_back() {
    const COLS: &str = "id TEXT PRIMARY KEY, t TEXT, v VECTOR(3)";
    let engines = [
        ("studio_probe_ds_i_str", COLS, "document_strict"),
        ("studio_probe_ds_i_flx", COLS, "document_schemaless"),
        ("studio_probe_ds_i_kv", COLS, "kv"),
        ("studio_probe_ds_i_col", COLS, "columnar"),
        (
            "studio_probe_ds_i_geo",
            "id TEXT PRIMARY KEY, g GEOMETRY SPATIAL_INDEX, t TEXT, v VECTOR(3)",
            "spatial",
        ),
        (
            "studio_probe_ds_i_ts",
            "ts TIMESTAMP TIME_KEY, t TEXT, v FLOAT",
            "timeseries",
        ),
    ];
    let svc = live().await;
    let names = engines.map(|e| e.0);
    purge(&svc, &names).await;
    for (name, cols, engine) in engines {
        run(
            &svc,
            &format!("CREATE COLLECTION {name} ({cols}) WITH (engine='{engine}')"),
        )
        .await;
    }
    let mut created = Vec::new();
    for (name, _, engine) in engines {
        for choice in IndexChoice::ALL {
            let field = if choice == IndexChoice::Vector {
                "v"
            } else {
                "t"
            };
            let ix = format!(
                "ix_{name}_{}",
                choice.label().replace('-', "_").to_lowercase()
            );
            let staged = svc
                .stage_change(None, index(&ix, name, choice, field))
                .await;
            let serves = match choice {
                IndexChoice::Secondary => {
                    matches!(engine, "document_strict" | "document_schemaless" | "kv")
                }
                IndexChoice::Unique => matches!(engine, "document_strict" | "document_schemaless"),
                IndexChoice::FullText | IndexChoice::Vector => engine != "timeseries",
            };
            assert_eq!(staged.is_ok(), serves, "{engine} {choice:?}: {staged:?}");
            if staged.is_ok() {
                created.push((name, ix, choice, field));
            }
        }
    }
    applied(&svc).await;
    let schema = svc.design_schema().await.expect("schema");
    for (name, ix, choice, field) in created {
        let found = schema.index(&ix).unwrap_or_else(|| panic!("{ix}"));
        assert_eq!(
            (
                found.collection.as_str(),
                found.kind,
                found.fields.as_slice()
            ),
            (name, choice.kind(), [field.to_string()].as_slice())
        );
    }
    purge(&svc, &names).await;
}

/// A text that can be null takes a full-text index.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_a_nullable_text_takes_a_full_text_index() {
    let name = "studio_probe_ds_null";
    let svc = live().await;
    purge(&svc, &[name]).await;
    run(&svc, &format!("CREATE COLLECTION {name}")).await;
    run(
        &svc,
        &format!("CREATE TYPEGUARD ON {name} (body STRING|NULL)"),
    )
    .await;
    let ix = format!("ix_{name}");
    stage(&svc, index(&ix, name, IndexChoice::FullText, "body")).await;
    applied(&svc).await;
    purge(&svc, &[name]).await;
}

/// A view is listed with the collections. It is not one the Designer
/// draws, and its name is taken.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_a_materialized_view_is_not_a_collection() {
    let [source, view] = ["studio_probe_ds_src", "studio_probe_ds_mv"];
    let svc = live().await;
    let drop = format!("DROP MATERIALIZED VIEW IF EXISTS {view}");
    run(&svc, &drop).await;
    purge(&svc, &[source]).await;
    run(&svc, &format!("CREATE COLLECTION {source} (id TEXT PRIMARY KEY, n INT) WITH (engine='document_strict')")).await;
    run(&svc, &format!("CREATE MATERIALIZED VIEW {view} ON {source} AS SELECT n, COUNT(*) AS c FROM {source} GROUP BY n")).await;
    assert!(drawn(&svc, source).await.is_some());
    assert!(drawn(&svc, view).await.is_none(), "drawn as a collection");
    let taken = svc.stage_change(None, strict(view)).await;
    assert!(
        matches!(&taken, Err(e) if e.to_string().contains("already exists")),
        "{taken:?}"
    );
    run(&svc, &drop).await;
    purge(&svc, &[source]).await;
}

/// A refusal in the middle: what ran stays applied, the rest stays staged.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_an_apply_stops_at_the_first_error() {
    let [first, gone, last] = [
        "studio_probe_ds_s_first",
        "studio_probe_ds_s_gone",
        "studio_probe_ds_s_last",
    ];
    let svc = live().await;
    purge(&svc, &[first, gone, last]).await;
    run(
        &svc,
        &format!("CREATE COLLECTION {gone} (id TEXT PRIMARY KEY)"),
    )
    .await;
    run(&svc, &format!("DROP COLLECTION {gone}")).await;
    let mut ids = Vec::new();
    for name in [first, gone, last] {
        ids.push(stage(&svc, strict(name)).await);
    }
    let report = apply(&svc).await;
    assert_eq!(report.applied, ids[..1]);
    let (failed, why) = report.failed.expect("stopped");
    assert_eq!(failed, ids[1]);
    assert!(why.contains("UNDROP"), "{why}");
    assert_eq!(staged_ids(&svc).await, ids[1..]);
    assert!(drawn(&svc, first).await.is_some());
    assert!(drawn(&svc, last).await.is_none());
    svc.discard_change(&ids[1]).await.expect("discarded");
    applied(&svc).await;
    assert!(drawn(&svc, last).await.is_some());
    purge(&svc, &[first, gone, last]).await;
}

/// A collection with a check, a unique index and a full-text index.
fn with_parts(name: &str, check: &str) -> ChangeKind {
    let mut f = form(name, Storage::Document, SchemaMode::Strict);
    f.add_field("body", TEXT, false, false);
    f.add_field("code", TEXT, false, false);
    f.add_constraint(ConstraintKind::Check);
    if let Some(Constraint::Check { expression, .. }) = f.constraints.last_mut() {
        *expression = check.into();
    }
    f.add_constraint(ConstraintKind::Unique);
    if let Some(Constraint::Unique { fields, .. }) = f.constraints.last_mut() {
        *fields = vec!["code".into()];
    }
    f.set_attached(Attached::FullText, true);
    ChangeKind::CreateCollection(f)
}

/// The index names the change makes.
fn index_names(kind: &ChangeKind) -> Vec<String> {
    let ChangeKind::CreateCollection(f) = kind else {
        panic!("a collection");
    };
    f.to_design().indexes.into_iter().map(|i| i.name).collect()
}

/// A statement in the middle that the server refuses when it runs: nothing
/// of the change exists, and the same change applies once the cause is gone.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_a_change_the_server_refuses_leaves_nothing() {
    let [name, other] = ["studio_probe_ds_half", "studio_probe_ds_half_o"];
    let svc = live().await;
    purge(&svc, &[name, other]).await;
    // Studio takes this check, and the server does not.
    let bad = with_parts(name, "body IN (SELECT body FROM nosuch GROUP BY body)");
    let id = stage(&svc, bad).await;
    let (failed, why) = apply(&svc).await.failed.expect("refused");
    println!("refused check: {why}");
    assert_eq!(failed, id);
    assert!(why.contains("shows nothing of this change"), "{why}");
    assert_eq!(staged_ids(&svc).await, [id.as_str()]);
    assert!(drawn(&svc, name).await.is_none());
    svc.discard_change(&id).await.expect("discarded");

    // Another collection takes an index name after the review.
    let change = with_parts(name, "body <> ''");
    stage(&svc, change.clone()).await;
    let taken = index_names(&change).pop().expect("an index");
    run(
        &svc,
        &format!("CREATE COLLECTION {other} (id TEXT PRIMARY KEY, body TEXT)"),
    )
    .await;
    run(&svc, &format!("CREATE INDEX {taken} ON {other}(body)")).await;
    let s = svc.design_scope().expect("a session");
    let mut own = open(&s.config).await.expect("a connection");
    let why = send(&mut own, &s.client, &change)
        .await
        .expect_err("refused");
    println!("{}\n-> {why}", request(&change).expect("a request"));
    assert!(why.contains("already exists on"), "{why}");
    assert!(why.ends_with("use another one."), "{why}");
    assert!(why.contains("shows nothing of this change"), "{why}");
    assert!(drawn(&svc, name).await.is_none());
    let listed = rows(&svc, "SHOW INDEXES").await;
    assert!(!listed.iter().flatten().any(|v| v == name), "{listed:?}");
    run(&svc, &format!("DROP INDEX {taken}")).await;
    applied(&svc).await;
    assert_eq!(drawn(&svc, name).await.expect("drawn").indexes.len(), 2);
    purge(&svc, &[name, other]).await;
}

/// Another session takes the name before the COMMIT, with rows the unique
/// index refuses. NodeDB 0.7.2 accepts the COMMIT, then refuses each write to
/// the indexed collection. An error in that place makes the report say what the
/// catalog shows, and claim neither that nothing landed nor that Studio made it.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_an_error_at_commit_reports_the_catalog() {
    let name = "studio_probe_ds_late";
    let svc = live().await;
    purge(&svc, &[name]).await;
    let change = with_parts(name, "body <> ''");
    let s = svc.design_scope().expect("a session");
    let mut own = open(&s.config).await.expect("a connection");
    let text = request(&change).expect("a request");
    let open_part = text.strip_suffix("COMMIT;").expect("ends in COMMIT");
    own.execute_sql(open_part).await.expect("accepted");
    // Another session takes the name, with rows the unique index refuses.
    let create = &statements(&change).expect("supported")[0].sql;
    run(&svc, create).await;
    for n in [1, 2] {
        run(
            &svc,
            &format!(
                "INSERT INTO {name} (id, body, code) VALUES ('00000000-0000-0000-0000-00000000000{n}', 'b', 'x')"
            ),
        )
        .await;
    }
    own.execute_sql("COMMIT;").await.expect("accepted");
    let told = outcome(&s.client, &change, Ok(())).await;
    assert_eq!(told, Ok(()), "the catalog lists every part");
    let kept = rows(&svc, &format!("SELECT id FROM {name}")).await;
    assert_eq!(kept.len(), 2, "the other session's rows stay: {kept:?}");
    // A failure here means the server builds or refuses the index now.
    let late = format!(
        "INSERT INTO {name} (id, body, code) VALUES ('00000000-0000-0000-0000-000000000003', 'b', 'y')"
    );
    let sent = s.client.query(&late).await.map(|_| ());
    let e = sent.as_ref().expect_err("no write lands").to_string();
    println!("{text}\n-> {e}");
    let why = outcome(&s.client, &change, sent).await.expect_err("told");
    println!("-> {why}");
    let parts = index_names(&change);
    assert!(why.contains("NodeDB answered with an error"), "{why}");
    let all = format!(
        "The catalog shows collection {name}, check chk_{name}_1, index {}, index {}.",
        parts[0], parts[1]
    );
    assert!(why.contains(&all), "{why}");
    let weak = format!("{} can accept duplicates", parts[0]);
    assert!(why.contains(&weak), "{why}");
    // A part that is not there is named.
    run(&svc, &format!("DROP INDEX {}", parts[1])).await;
    let why = outcome(&s.client, &change, Ok(())).await.expect_err("told");
    println!("-> {why}");
    let absent = format!("It does not show index {} as staged.", parts[1]);
    assert!(why.contains(&absent), "{why}");
    purge(&svc, &[name]).await;
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_a_stale_revision_sends_nothing() {
    let [wanted, other] = ["studio_probe_ds_stale", "studio_probe_ds_stale_o"];
    let svc = live().await;
    purge(&svc, &[wanted, other]).await;
    let id = stage(&svc, strict(wanted)).await;
    let seen = review(&svc).await.revision;
    // The catalog changed, and then the staged set did.
    run(
        &svc,
        &format!("CREATE COLLECTION {other} (id TEXT PRIMARY KEY)"),
    )
    .await;
    let stale = svc.apply_changes(seen).await;
    assert!(
        matches!(stale, Err(StudioError::StaleRevision { .. })),
        "{stale:?}"
    );
    let seen = review(&svc).await.revision;
    stage(
        &svc,
        index(
            "ix_studio_probe_ds_stale",
            wanted,
            IndexChoice::Secondary,
            "body",
        ),
    )
    .await;
    let stale = svc.apply_changes(seen).await;
    assert!(
        matches!(stale, Err(StudioError::StaleRevision { .. })),
        "{stale:?}"
    );
    assert!(drawn(&svc, wanted).await.is_none());
    assert_eq!(staged_ids(&svc).await.len(), 2);
    assert_eq!(staged_ids(&svc).await[0], id);
    purge(&svc, &[wanted, other]).await;
}

/// Studio shows the role and does not judge it: the server's refusal is in
/// the report.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_a_role_the_server_refuses_reaches_the_report() {
    let name = "studio_probe_ds_owned";
    let admin = live().await;
    purge(&admin, &[name]).await;
    run(
        &admin,
        &format!("CREATE COLLECTION {name} (id TEXT PRIMARY KEY, body TEXT)"),
    )
    .await;
    // Fails when the user exists from an earlier run: that is fine.
    let _ = admin
        .client(None)
        .expect("a session")
        .query("CREATE USER studio_probe_ds_rw WITH PASSWORD 'dsrwpass1' ROLE readwrite")
        .await;
    let (svc, _) = live_as("studio_probe_ds_rw", "dsrwpass1").await;
    let id = stage(
        &svc,
        index(
            "ix_studio_probe_ds_owned",
            name,
            IndexChoice::Secondary,
            "body",
        ),
    )
    .await;
    assert_eq!(review(&svc).await.permission, "readwrite");
    let (failed, why) = apply(&svc).await.failed.expect("refused");
    assert_eq!(failed, id);
    assert!(why.contains("must be collection owner"), "{why}");
    assert!(
        admin.pending_changes().await.expect("pending").is_empty(),
        "another user's staged change is not listed"
    );
    purge(&admin, &[name]).await;
}

/// A proxy to the probe server that loses one answer. The first request
/// that holds `CREATE` reaches the server, and its answer does not come
/// back: the connection closes, or `hangs`. Returns its address and the
/// count of such requests.
async fn lossy(hangs: bool) -> (String, Arc<AtomicU32>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let addr = listener.local_addr().expect("an address").to_string();
    let creates = Arc::new(AtomicU32::new(0));
    let count = creates.clone();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let count = count.clone();
            tokio::spawn(async move {
                let probe = std::env::var("NODEDB_PROBE_ADDR").expect("set NODEDB_PROBE_ADDR");
                let server = tokio::net::TcpStream::connect(probe).await.expect("probe");
                let (mut from_client, mut to_client) = client.into_split();
                let (mut from_server, mut to_server) = server.into_split();
                let lost = AtomicBool::new(false);
                let up = async {
                    let mut buf = vec![0u8; 65536];
                    while let Ok(n @ 1..) = from_client.read(&mut buf).await {
                        if buf[..n].windows(6).any(|w| w == b"CREATE") {
                            lost.store(count.fetch_add(1, SeqCst) == 0, SeqCst);
                        }
                        to_server.write_all(&buf[..n]).await.expect("sent on");
                    }
                };
                let down = async {
                    let mut buf = vec![0u8; 65536];
                    while let Ok(n @ 1..) = from_server.read(&mut buf).await {
                        if lost.load(SeqCst) {
                            if hangs {
                                std::future::pending::<()>().await;
                            }
                            return;
                        }
                        to_client.write_all(&buf[..n]).await.expect("sent back");
                    }
                };
                tokio::select! { () = up => {}, () = down => {} }
            });
        }
    });
    (addr, creates)
}

/// The server ran the statement and its answer got lost. It goes out once,
/// and the report does not call it an error of the server.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_a_lost_answer_is_unknown_and_nothing_is_sent_twice() {
    let [held, made] = ["studio_probe_ds_lost", "studio_probe_ds_lost_c"];
    for hangs in [false, true] {
        let svc = live().await;
        purge(&svc, &[held, made]).await;
        let create = format!("CREATE COLLECTION {held} (id TEXT PRIMARY KEY, body TEXT)");
        run(&svc, &create).await;
        let (addr, creates) = lossy(hangs).await;
        let through = {
            let session = svc.session.borrow();
            let s = session.as_ref().expect("a session");
            let config = PoolConfig {
                addr,
                ..s.config.clone()
            };
            Session::new(config, s.database.clone(), "0.7.0".into(), &s.user)
        };
        *svc.session.borrow_mut() = Some(through);
        svc.answer_limit.set(Some(Duration::from_secs(3)));
        for (n, change) in [
            index(
                "ix_studio_probe_ds_lost",
                held,
                IndexChoice::Secondary,
                "body",
            ),
            strict(made),
        ]
        .into_iter()
        .enumerate()
        {
            creates.store(0, SeqCst);
            let id = stage(&svc, change).await;
            let (failed, why) = apply(&svc).await.failed.expect("no answer");
            println!("hangs={hangs} change {n}: {why}");
            assert_eq!(failed, id);
            assert!(why.contains("is unknown"), "{why}");
            assert_eq!(creates.load(SeqCst), 1, "sent once");
            assert_eq!(staged_ids(&svc).await, [id.as_str()]);
            let DryRun::Failed { errors, .. } = review(&svc).await.dry_run else {
                panic!("the change is in the database");
            };
            assert!(errors[0].contains(LISTED), "{errors:?}");
            assert_eq!(errors[0].contains("whether an index is unique"), n == 0);
            svc.discard_change(&id).await.expect("discarded");
        }
    }
    purge(&live().await, &[held, made]).await;
}

/// Another session's plain index under the name of a staged unique one: the
/// catalog lists both the same way, and Studio does not say they are.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_a_plain_index_is_not_called_the_unique_one() {
    let name = "studio_probe_ds_plain";
    let svc = live().await;
    purge(&svc, &[name]).await;
    run(
        &svc,
        &format!("CREATE COLLECTION {name} (id TEXT PRIMARY KEY, body TEXT)"),
    )
    .await;
    let ix = format!("idx_{name}_body");
    stage(&svc, index(&ix, name, IndexChoice::Unique, "body")).await;
    run(&svc, &format!("CREATE INDEX {ix} ON {name}(body)")).await;
    for id in ["1", "2"] {
        run(
            &svc,
            &format!("INSERT INTO {name} (id, body) VALUES ('{id}', 'x')"),
        )
        .await;
    }
    let DryRun::Failed { errors, warnings } = review(&svc).await.dry_run else {
        panic!("the name is taken");
    };
    println!("{errors:?} {warnings:?}");
    assert!(errors[0].contains(LISTED), "{errors:?}");
    assert!(
        errors[0].contains("whether an index is unique"),
        "{errors:?}"
    );
    assert!(warnings[0].contains("does not report whether an index is unique"));
    purge(&svc, &[name]).await;
}

/// What is staged on a collection the catalog holds stays when the change
/// that creates it is discarded.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_discarding_a_create_keeps_the_index_on_what_exists() {
    let name = "studio_probe_ds_keep";
    let svc = live().await;
    for exists in [false, true] {
        purge(&svc, &[name]).await;
        let create = stage(&svc, strict(name)).await;
        let ix = format!("ix_{name}");
        let on = stage(&svc, index(&ix, name, IndexChoice::Secondary, "body")).await;
        if exists {
            run(
                &svc,
                &format!("CREATE COLLECTION {name} (id TEXT PRIMARY KEY, body TEXT)"),
            )
            .await;
        }
        svc.discard_change(&create).await.expect("discarded");
        let left = if exists { vec![on] } else { vec![] };
        assert_eq!(staged_ids(&svc).await, left);
        if exists {
            applied(&svc).await;
        }
    }
    purge(&svc, &[name]).await;
}

/// A name another person took since the staging: Studio does not say their
/// collection is this change, and gives no statement to run on it.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_designer_another_persons_collection_is_not_this_change() {
    let name = "studio_probe_ds_theirs";
    let svc = live().await;
    purge(&svc, &[name]).await;
    let mut f = form(name, Storage::Document, SchemaMode::Flexible);
    f.add_field("body", TEXT, false, false);
    stage(&svc, ChangeKind::CreateCollection(f)).await;
    run(&svc, &format!("CREATE COLLECTION {name}")).await;
    let guard = |body: &str| {
        format!("CREATE OR REPLACE TYPEGUARD ON {name} (id UUID REQUIRED, body {body})")
    };
    for theirs in [None, Some(guard("INT")), Some(guard("ULID"))] {
        if let Some(sql) = theirs {
            run(&svc, &sql).await;
        }
        let DryRun::Failed { errors, .. } = review(&svc).await.dry_run else {
            panic!("the name is taken");
        };
        assert!(
            errors[0].ends_with("What exists is not what this change creates."),
            "{errors:?}"
        );
    }
    purge(&svc, &[name]).await;
}
