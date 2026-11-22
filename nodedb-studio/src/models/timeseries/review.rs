//! The review of pending lifecycle changes: each change's statement, what it
//! does to stored data, and what blocks it. One review for every backend:
//! only the count of rows a retention would expire comes from the caller.

use crate::models::format::date_minute;
use crate::models::timeseries::ddl;
use crate::models::timeseries::lifecycle::{
    ChangeReview, LatePolicy, Lifecycle, LifecycleChange, RetentionDraft, ReviewItem, RollupDraft,
};

/// The sentence on what a raw cutoff expires today, and whether it expires
/// any row.
pub type Expiry<'a> = &'a dyn Fn(i64) -> (String, bool);

/// Look the changes over against `l`. Nothing changes.
pub fn review(
    l: &Lifecycle,
    changes: &[LifecycleChange],
    expiry: Expiry<'_>,
    now: i64,
) -> ChangeReview {
    let mut items = Vec::new();
    let mut blocked = Vec::new();
    for c in changes {
        let access = match c {
            LifecycleChange::CreateRetention(_) | LifecycleChange::DropRetention(_) => {
                l.retention_access.why_not()
            }
            LifecycleChange::CreateRollup(_) | LifecycleChange::DropRollup(_) => {
                l.rollup_access.why_not()
            }
            LifecycleChange::LatePolicy(_) => None,
        };
        blocked.extend(access.map(str::to_string));
        items.push(match c {
            LifecycleChange::CreateRetention(d) => {
                create_retention(l, d, expiry, now, &mut blocked)
            }
            LifecycleChange::DropRetention(p) => drop_retention(l, p, &mut blocked),
            LifecycleChange::CreateRollup(d) => {
                blocked.extend(d.issues(l).into_iter().map(|i| i.message));
                create_rollup(d)
            }
            LifecycleChange::DropRollup(name) => drop_rollup(l, name, &mut blocked),
            LifecycleChange::LatePolicy(p) => {
                blocked.extend(p.issue().map(str::to_string));
                late(p)
            }
        });
    }
    blocked.dedup();
    ChangeReview {
        revision: l.revision,
        items,
        blocked,
    }
}

fn create_retention(
    l: &Lifecycle,
    d: &RetentionDraft,
    expiry: Expiry<'_>,
    now: i64,
    blocked: &mut Vec<String>,
) -> ReviewItem {
    blocked.extend(d.issue());
    if let Some(p) = &l.policy {
        blocked.push(format!(
            "{} already has the retention policy {p}. Drop it first: NodeDB cannot change a policy.",
            l.collection
        ));
    }
    let mut impact = Vec::new();
    let mut irreversible = false;
    if let Some(cutoff) = d.raw_keep.cutoff(now) {
        let (line, expires) = expiry(cutoff);
        irreversible = expires;
        impact.push(line);
        impact.push(format!(
            "The server expires raw rows older than {} on its own schedule, from {} UTC today. Expiry cannot be undone.",
            d.raw_keep.label(),
            date_minute(cutoff, 0)
        ));
    }
    impact.push("Rollups keep their buckets after the raw rows they came from expire.".to_string());
    ReviewItem {
        title: format!("Create retention policy {}", d.name),
        sql: ddl::create_retention(&d.name, &l.collection, d.raw_keep),
        impact,
        irreversible,
    }
}

fn drop_retention(l: &Lifecycle, policy: &str, blocked: &mut Vec<String>) -> ReviewItem {
    if l.policy.as_deref() != Some(policy) {
        blocked.push(format!(
            "{} has no retention policy named {policy}.",
            l.collection
        ));
    }
    let tiers = l.policy_tiers(policy);
    let mut impact = vec![format!(
        "Raw rows of {} are then kept forever.",
        l.collection
    )];
    if !tiers.is_empty() {
        impact.push(format!(
            "The server also drops the rollups this policy made, with every bucket they store: {}.",
            tiers.join(", ")
        ));
    }
    ReviewItem {
        title: format!("Drop retention policy {policy}"),
        sql: ddl::drop_retention(policy),
        irreversible: !tiers.is_empty(),
        impact,
    }
}

fn create_rollup(d: &RollupDraft) -> ReviewItem {
    let mut impact = vec![
        format!(
            "Reads {}. {} decides when rows are folded in.",
            d.input,
            d.refresh.label()
        ),
        "Studio sets no retention on a rollup: the server does not report one back.".to_string(),
    ];
    if !d.group_by.is_empty() {
        impact.push(format!("Keeps {} as dimensions.", d.group_by.join(", ")));
    }
    ReviewItem {
        title: format!("Create rollup {}", d.name.trim()),
        sql: d.sql(),
        impact,
        irreversible: false,
    }
}

fn drop_rollup(l: &Lifecycle, name: &str, blocked: &mut Vec<String>) -> ReviewItem {
    match l.rollup(name) {
        None => blocked.push(format!("{} has no rollup named {name}.", l.collection)),
        Some(r) => {
            if let Some(p) = r.policy() {
                blocked.push(format!(
                    "{name} belongs to the retention policy {p}. Drop the policy to drop its rollups."
                ));
            }
            let dependents = l.dependents(name);
            if !dependents.is_empty() {
                blocked.push(format!(
                    "{} read {name}. Drop them first.",
                    dependents.join(", ")
                ));
            }
        }
    }
    ReviewItem {
        title: format!("Drop rollup {name}"),
        sql: ddl::drop_rollup(name),
        impact: vec![format!(
            "Drops {name} and every bucket it stores. Buckets whose raw rows expired cannot be rebuilt."
        )],
        irreversible: true,
    }
}

fn late(p: &LatePolicy) -> ReviewItem {
    ReviewItem {
        title: "Change late-data policy".to_string(),
        sql: "-- NodeDB 0.6.2 has no statement for a late-data policy.".to_string(),
        impact: vec![
            format!(
                "Writes up to {} days late {}.",
                p.horizon_days,
                p.within.label().to_lowercase()
            ),
            format!(
                "Writes past the horizon: {}.",
                p.beyond.label().to_lowercase()
            ),
        ],
        irreversible: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::timeseries::lifecycle::tests::{hourly, lifecycle};
    use crate::models::timeseries::lifecycle::{Manage, Retention};

    const NOW: i64 = 100 * 86_400;

    fn none(_: i64) -> (String, bool) {
        ("Nothing expires.".to_string(), false)
    }

    fn some(_: i64) -> (String, bool) {
        ("3 rows expire.".to_string(), true)
    }

    fn no_policy() -> Lifecycle {
        Lifecycle {
            policy: None,
            raw_keep: Retention::Forever,
            ..lifecycle()
        }
    }

    #[test]
    fn a_new_policy_shows_its_statement_and_what_expires() {
        let l = no_policy();
        let mut d = RetentionDraft::new(&l);
        d.raw_keep = Retention::Days(30);
        let r = review(
            &l,
            &[LifecycleChange::CreateRetention(d.clone())],
            &some,
            NOW,
        );
        assert!(r.blocked.is_empty(), "{:?}", r.blocked);
        let item = &r.items[0];
        assert_eq!(
            item.sql,
            "CREATE RETENTION POLICY sales_retention ON sales (RAW RETAIN '30d')"
        );
        assert!(item.irreversible);
        assert_eq!(item.impact[0], "3 rows expire.");
        let calm = review(&l, &[LifecycleChange::CreateRetention(d)], &none, NOW);
        assert!(!calm.items[0].irreversible);
    }

    #[test]
    fn a_second_policy_is_blocked() {
        let l = lifecycle();
        let r = review(
            &l,
            &[LifecycleChange::CreateRetention(RetentionDraft::new(&l))],
            &none,
            NOW,
        );
        assert!(r.blocked[0].contains("Drop it first"), "{:?}", r.blocked);
    }

    #[test]
    fn dropping_a_policy_names_the_rollups_the_server_drops_with_it() {
        let mut l = lifecycle();
        let mut tier = hourly();
        tier.name = "_policy_sales_retention_tier1".into();
        l.rollups.push(tier);
        let r = review(
            &l,
            &[LifecycleChange::DropRetention("sales_retention".into())],
            &none,
            NOW,
        );
        assert!(r.blocked.is_empty(), "{:?}", r.blocked);
        assert_eq!(r.items[0].sql, "DROP RETENTION POLICY sales_retention");
        assert!(r.items[0].irreversible);
        assert!(
            r.items[0].impact[1].contains("_policy_sales_retention_tier1"),
            "{:?}",
            r.items[0].impact
        );
        // The tier itself is dropped only through its policy.
        let tier = review(
            &l,
            &[LifecycleChange::DropRollup(
                "_policy_sales_retention_tier1".into(),
            )],
            &none,
            NOW,
        );
        assert!(
            tier.blocked[0].contains("Drop the policy"),
            "{:?}",
            tier.blocked
        );
    }

    #[test]
    fn a_drop_of_something_absent_is_blocked() {
        let l = lifecycle();
        for c in [
            LifecycleChange::DropRetention("other".into()),
            LifecycleChange::DropRollup("nope".into()),
        ] {
            assert_eq!(review(&l, &[c], &none, NOW).blocked.len(), 1);
        }
    }

    #[test]
    fn a_rollup_drop_is_irreversible() {
        let r = review(
            &lifecycle(),
            &[LifecycleChange::DropRollup("sales_hourly".into())],
            &none,
            NOW,
        );
        assert!(r.blocked.is_empty());
        assert!(r.items[0].irreversible);
        assert_eq!(r.items[0].sql, "DROP CONTINUOUS AGGREGATE sales_hourly");
    }

    #[test]
    fn a_change_the_session_may_not_make_is_blocked_with_the_reason() {
        let mut l = lifecycle();
        l.retention_access = Manage::Denied("Only a tenant_admin manages retention.".into());
        l.rollup_access = Manage::Unknown("Owner not reported.".into());
        let r = review(
            &l,
            &[
                LifecycleChange::DropRetention("sales_retention".into()),
                LifecycleChange::DropRollup("sales_hourly".into()),
            ],
            &none,
            NOW,
        );
        assert_eq!(
            r.blocked,
            [
                "Only a tenant_admin manages retention.",
                "Owner not reported."
            ]
        );
    }

    #[test]
    fn a_late_policy_shows_no_statement_the_server_lacks() {
        let l = lifecycle();
        let p = l.late.expect("late");
        let r = review(&l, &[LifecycleChange::LatePolicy(p)], &none, NOW);
        assert!(r.items[0].sql.starts_with("--"), "{}", r.items[0].sql);
        assert!(!r.items[0].sql.contains("ALTER"));
    }

    #[test]
    fn the_review_names_the_revision_it_read() {
        let mut l = lifecycle();
        l.revision = 42;
        assert_eq!(review(&l, &[], &none, NOW).revision, 42);
    }
}
