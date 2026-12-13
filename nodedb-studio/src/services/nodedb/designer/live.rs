//! Live Designer checks. Each test purges its own objects first and last,
//! so a second run starts clean.

use crate::models::collection::{Attached, Profile};
use crate::models::designer::change::{ApplyReport, ChangeKind, ChangeReview, DryRun};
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
use crate::services::nodedb::explorer::records::table;
use crate::services::nodedb::service::{live, live_as};

const TEXT: FieldType = FieldType::String { max: None };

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
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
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
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_designer_each_engine_is_created_and_read_back() {
    let names = [
        "studio_probe_ds_flex",
        "studio_probe_ds_strict",
        "studio_probe_ds_kv",
        "studio_probe_ds_col",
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
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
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

/// A refusal in the middle: what ran stays applied, the rest stays staged.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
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

/// One change of several statements is not atomic. The report says what
/// exists, and the next review sends nothing again.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_designer_a_change_that_stops_halfway_says_what_exists() {
    let name = "studio_probe_ds_half";
    let svc = live().await;
    purge(&svc, &[name]).await;
    let mut f = form(name, Storage::Document, SchemaMode::Strict);
    f.add_field("body", TEXT, false, false);
    f.add_constraint(ConstraintKind::Check);
    // Studio takes it, and the server does not.
    if let Some(Constraint::Check { expression, .. }) = f.constraints.last_mut() {
        *expression = "body IN (SELECT body FROM nosuch GROUP BY body)".into();
    }
    f.set_attached(Attached::FullText, true);
    let id = stage(&svc, ChangeKind::CreateCollection(f)).await;
    let report = apply(&svc).await;
    assert!(report.applied.is_empty());
    let (failed, why) = report.failed.expect("stopped");
    assert_eq!(failed, id);
    for says in [
        format!("The database holds collection {name} now."),
        format!("NodeDB did not create check chk_{name}_1"),
        format!("Not sent: index idx_{name}_body."),
    ] {
        assert!(why.contains(&says), "{why}");
    }
    let r = review(&svc).await;
    let DryRun::Failed { errors } = &r.dry_run else {
        panic!("a taken name blocks: {r:?}");
    };
    let lacks = format!("lacks check chk_{name}_1, index idx_{name}_body");
    assert!(errors[0].contains(&lacks), "{errors:?}");
    let again = svc.apply_changes(r.revision).await;
    assert!(
        matches!(again, Err(StudioError::Refused { .. })),
        "{again:?}"
    );
    purge(&svc, &[name]).await;
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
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
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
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
