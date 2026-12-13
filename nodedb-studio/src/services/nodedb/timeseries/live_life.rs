//! Live lifecycle checks: create, read back, refresh, drop. Each test
//! drops its own objects first, so a second run starts clean.

use crate::models::timeseries::Bucket;
use crate::models::timeseries::lifecycle::{
    LifecycleChange, RefreshPolicy, Retention, RetentionDraft, RollupDraft, RollupFn, RollupOutput,
};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::service::{live, live_as};
use crate::services::nodedb::timeseries::live::{run, seed};
use crate::services::timeseries_data::TimeseriesData;

async fn fresh(svc: &NodeDbConnectionService, c: &str, rollups: &[&str], policy: &str) {
    for r in rollups {
        run(svc, &format!("DROP CONTINUOUS AGGREGATE IF EXISTS {r}")).await;
    }
    run(svc, &format!("DROP RETENTION POLICY IF EXISTS {policy}")).await;
    seed(svc, c).await;
}

async fn apply(svc: &NodeDbConnectionService, c: &str, change: LifecycleChange) {
    let changes = [change];
    let review = svc.review_lifecycle(c, &changes).await.expect("review");
    assert!(review.blocked.is_empty(), "{:?}", review.blocked);
    let receipt = svc
        .apply_lifecycle(c, &changes, review.revision)
        .await
        .expect("applied");
    assert_eq!(receipt.operation, None, "the server names no operation");
    assert_eq!(receipt.applied, 1);
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_timeseries_a_rollup_is_created_refreshed_and_dropped() {
    let c = "studio_probe_t_life";
    let name = "studio_probe_t_life_hourly";
    let svc = live().await;
    fresh(&svc, c, &[name], "studio_probe_t_life_retention").await;
    let l = svc.lifecycle(c).await.expect("lifecycle");
    assert_eq!(
        (l.policy.as_deref(), l.raw_keep),
        (None, Retention::Forever)
    );
    assert!(l.rollups.is_empty() && l.late.is_none());
    assert_eq!(l.numeric_fields, ["v", "n"]);
    assert_eq!(l.group_fields, ["host"]);

    let mut d = RollupDraft::blank(&l);
    d.name = name.into();
    d.outputs = vec![
        RollupOutput {
            func: RollupFn::Sum,
            column: Some("v".into()),
            alias: "v_sum".into(),
        },
        RollupOutput {
            func: RollupFn::Count,
            column: None,
            alias: "row_count".into(),
        },
    ];
    d.refresh = RefreshPolicy::Manual;
    let create = [LifecycleChange::CreateRollup(d.clone())];
    let review = svc.review_lifecycle(c, &create).await.expect("review");
    assert_eq!(review.items[0].sql, d.sql());
    // A column the collection lacks never reaches the server.
    let mut bad = d.clone();
    bad.outputs[0].column = Some("nosuch".into());
    let blocked = svc
        .review_lifecycle(c, &[LifecycleChange::CreateRollup(bad)])
        .await
        .expect("review");
    assert!(!blocked.blocked.is_empty());

    svc.apply_lifecycle(c, &create, review.revision)
        .await
        .expect("created");
    let l = svc.lifecycle(c).await.expect("lifecycle");
    let r = l.rollup(name).expect("read back");
    assert_eq!(
        (r.bucket.as_str(), &r.refresh),
        ("1h", &RefreshPolicy::Manual)
    );
    assert_eq!(
        (r.outputs.clone(), r.group_by.clone(), r.keep),
        (None, None, None)
    );
    // The review read before the create is out of date now.
    assert!(matches!(
        svc.apply_lifecycle(c, &create, review.revision).await,
        Err(StudioError::Refused { .. })
    ));
    let receipt = svc.refresh_rollup(c, name).await.expect("refreshed");
    assert_eq!(receipt.operation, None);
    assert!(matches!(
        svc.refresh_rollup(c, "studio_probe_t_nope").await,
        Err(StudioError::Refused { .. })
    ));

    apply(&svc, c, LifecycleChange::DropRollup(name.into())).await;
    assert!(
        svc.lifecycle(c)
            .await
            .expect("lifecycle")
            .rollup(name)
            .is_none()
    );
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_timeseries_a_retention_policy_is_created_and_dropped_with_its_tiers() {
    let c = "studio_probe_t_ret";
    let policy = "studio_probe_t_ret_retention";
    let svc = live().await;
    fresh(&svc, c, &[], policy).await;
    let l = svc.lifecycle(c).await.expect("lifecycle");
    let mut d = RetentionDraft::new(&l);
    assert_eq!(d.name, policy);
    d.raw_keep = Retention::Days(400);
    apply(&svc, c, LifecycleChange::CreateRetention(d)).await;
    let l = svc.lifecycle(c).await.expect("lifecycle");
    assert_eq!(
        (l.policy.as_deref(), l.raw_keep),
        (Some(policy), Retention::Days(400))
    );
    assert!(!l.policy_disabled);
    // A disabled policy expires nothing: the server enforces enabled ones only.
    run(
        &svc,
        &format!("ALTER RETENTION POLICY {policy} ON {c} DISABLE"),
    )
    .await;
    let off = svc.lifecycle(c).await.expect("lifecycle");
    assert!(off.policy_disabled, "{off:?}");
    assert_ne!(off.revision, l.revision, "a disable moves the revision");
    apply(&svc, c, LifecycleChange::DropRetention(policy.into())).await;
    let l = svc.lifecycle(c).await.expect("lifecycle");
    assert_eq!((l.raw_keep, l.policy_disabled), (Retention::Forever, false));

    // A policy with a tier, made by hand: the tier is a rollup the policy
    // owns, and the server drops it with the policy.
    run(
        &svc,
        &format!(
            "CREATE RETENTION POLICY {policy} ON {c} (RAW RETAIN 'forever', DOWNSAMPLE TO '1h' AGGREGATE (sum(v) AS v_sum) RETAIN '730d')"
        ),
    )
    .await;
    let l = svc.lifecycle(c).await.expect("lifecycle");
    let tier = format!("_policy_{policy}_tier1");
    let t = l.rollup(&tier).expect("the tier is listed");
    assert_eq!(
        t.keep,
        Some(Retention::Days(730)),
        "a server year is 365 days"
    );
    assert_eq!(t.policy(), Some(policy));
    let review = svc
        .review_lifecycle(c, &[LifecycleChange::DropRollup(tier.clone())])
        .await
        .expect("review");
    assert!(
        !review.blocked.is_empty(),
        "a tier drops only with its policy"
    );
    let drop = [LifecycleChange::DropRetention(policy.into())];
    let review = svc.review_lifecycle(c, &drop).await.expect("review");
    assert!(review.items[0].irreversible);
    assert!(review.items[0].impact.iter().any(|i| i.contains(&tier)));
    svc.apply_lifecycle(c, &drop, review.revision)
        .await
        .expect("dropped");
    let l = svc.lifecycle(c).await.expect("lifecycle");
    assert!(l.policy.is_none() && l.rollup(&tier).is_none());
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_timeseries_lifecycle_writes_wait_for_an_open_transaction() {
    use crate::models::workbench::TxAccess;
    use crate::services::workbench_data::WorkbenchData;
    let c = "studio_probe_t_tx";
    let name = "studio_probe_t_tx_hourly";
    let svc = live().await;
    fresh(&svc, c, &[name], "studio_probe_t_tx_retention").await;
    run(
        &svc,
        &format!("CREATE CONTINUOUS AGGREGATE {name} ON {c} BUCKET '1h' AGGREGATE count(*) AS n WITH (refresh_policy='manual')"),
    )
    .await;
    let drop = [LifecycleChange::DropRollup(name.into())];
    let review = svc.review_lifecycle(c, &drop).await.expect("review");
    svc.begin_transaction(TxAccess::ReadWrite)
        .await
        .expect("begins");
    assert!(matches!(
        svc.apply_lifecycle(c, &drop, review.revision).await,
        Err(StudioError::TransactionOpen)
    ));
    assert!(matches!(
        svc.refresh_rollup(c, name).await,
        Err(StudioError::TransactionOpen)
    ));
    svc.rollback_transaction().await.expect("rolls back");
    assert!(
        svc.lifecycle(c)
            .await
            .expect("lifecycle")
            .rollup(name)
            .is_some()
    );
    svc.apply_lifecycle(c, &drop, review.revision)
        .await
        .expect("dropped once the transaction ended");
}

/// Studio offers every lifecycle change to every role and shows the
/// server's answer. Under the default `ddl_authorization = open` a
/// `readwrite` user creates, refreshes and drops its own rollup. Only a
/// superuser or a tenant admin creates a retention policy.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_timeseries_lifecycle_access_is_the_servers() {
    let c = "studio_probe_t_acc";
    let name = "studio_probe_t_acc_daily";
    let admin = live().await;
    fresh(&admin, c, &[name], "studio_probe_t_acc_retention").await;
    // Fails when the user exists from an earlier run: that is fine.
    let _ = admin
        .client(None)
        .expect("a session")
        .query("CREATE USER studio_probe_t_rw WITH PASSWORD 'tsrwpass1' ROLE readwrite")
        .await;
    let (svc, _) = live_as("studio_probe_t_rw", "tsrwpass1").await;
    let l = svc.lifecycle(c).await.expect("lifecycle");
    // The blank draft groups by `host` and refreshes every minute.
    let mut d = RollupDraft::blank(&l);
    d.name = name.into();
    d.bucket = Bucket::Day1;
    d.outputs = vec![RollupOutput {
        func: RollupFn::Count,
        column: None,
        alias: "n".into(),
    }];
    apply(&svc, c, LifecycleChange::CreateRollup(d)).await;
    let r = svc.lifecycle(c).await.expect("lifecycle");
    let r = r.rollup(name).expect("read back");
    assert_eq!(r.refresh, RefreshPolicy::Interval("1m".into()));
    svc.refresh_rollup(c, name)
        .await
        .expect("its owner refreshes it");
    apply(&svc, c, LifecycleChange::DropRollup(name.into())).await;

    let mut p = RetentionDraft::new(&l);
    p.raw_keep = Retention::Days(400);
    let create = [LifecycleChange::CreateRetention(p)];
    let review = svc.review_lifecycle(c, &create).await.expect("review");
    assert!(review.blocked.is_empty(), "{:?}", review.blocked);
    let refused = svc.apply_lifecycle(c, &create, review.revision).await;
    assert!(matches!(refused, Err(StudioError::Auth(_))), "{refused:?}");
    assert!(svc.lifecycle(c).await.expect("lifecycle").policy.is_none());
}
