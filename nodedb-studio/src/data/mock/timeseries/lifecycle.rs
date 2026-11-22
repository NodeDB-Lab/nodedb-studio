//! The lifecycle of `sales`: a retention policy, two rollups, the late-data
//! policy. Reviews and applies are bound to the revision they read.

use crate::models::format::{date_minute, thousands};
use crate::models::timeseries::backfill::{BackfillRun, RunState};
use crate::models::timeseries::lifecycle::{
    BeyondHorizon, ChangeReview, LatePolicy, LateWrites, Lifecycle, LifecycleChange, Manage,
    Receipt, RefreshPolicy, Retention, RollupDef, RollupFn, RollupOutput, RollupRun,
};
use crate::models::timeseries::review::review;

/// Why a review or an apply did not go through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleError {
    Stale { expected: u64, stored: u64 },
    Blocked(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct LifecycleStore {
    pub lifecycle: Lifecycle,
    runs: Vec<RollupRun>,
}

fn out(func: RollupFn, column: Option<&str>, alias: &str) -> RollupOutput {
    RollupOutput {
        func,
        column: column.map(str::to_string),
        alias: alias.into(),
    }
}

fn outputs() -> Vec<RollupOutput> {
    vec![
        out(RollupFn::Sum, Some("revenue"), "revenue"),
        out(RollupFn::Count, None, "sale_count"),
    ]
}

fn rollup(name: &str, bucket: &str, refresh: RefreshPolicy, days: u32) -> RollupDef {
    RollupDef {
        name: name.into(),
        input: "sales".into(),
        bucket: bucket.into(),
        outputs: Some(outputs()),
        group_by: Some(vec!["store_id".to_string(), "currency".to_string()]),
        refresh,
        keep: Some(Retention::Days(days)),
    }
}

impl LifecycleStore {
    pub fn seeded() -> Self {
        Self {
            lifecycle: Lifecycle {
                collection: "sales".into(),
                time_field: "sold_at".into(),
                partition: Some("1d".into()),
                policy: Some("sales_retention".into()),
                raw_keep: Retention::Days(90),
                archive: None,
                rollups: vec![
                    rollup(
                        "sales_hourly",
                        "1h",
                        RefreshPolicy::Interval("1m".into()),
                        365,
                    ),
                    rollup("sales_daily", "1d", RefreshPolicy::OnSeal, 1_095),
                ],
                late: Some(LatePolicy {
                    horizon_days: 7,
                    within: LateWrites::RecomputeAffected,
                    beyond: BeyondHorizon::Reject,
                }),
                numeric_fields: vec!["revenue".into(), "quantity".into()],
                group_fields: vec!["store_id".into(), "product_id".into(), "currency".into()],
                retention_access: Manage::Allowed,
                rollup_access: Manage::Allowed,
                revision: 1,
            },
            runs: Vec::new(),
        }
    }

    pub fn runs(&self, rollup: &str) -> Vec<RollupRun> {
        self.runs
            .iter()
            .filter(|r| r.rollup == rollup)
            .rev()
            .cloned()
            .collect()
    }

    /// Queue a refresh of one rollup.
    pub fn queue_refresh(
        &mut self,
        rollup: &str,
        operation: String,
        now: i64,
    ) -> Result<(), LifecycleError> {
        if self.lifecycle.rollup(rollup).is_none() {
            return Err(LifecycleError::Blocked(vec![format!(
                "There is no rollup named {rollup}."
            )]));
        }
        self.runs.push(RollupRun {
            operation,
            rollup: rollup.to_string(),
            requested: now,
            status: "Queued",
        });
        Ok(())
    }

    /// Look the changes over against the revision now held. Nothing changes.
    /// `raw_times` are the event times of the stored raw rows, and `jobs` the
    /// backfill history: an interrupted job still needs its raw rows.
    pub fn review(
        &self,
        changes: &[LifecycleChange],
        raw_times: &[i64],
        jobs: &[BackfillRun],
        now: i64,
    ) -> ChangeReview {
        let expiry = |cutoff: i64| {
            let expiring = raw_times.iter().filter(|t| **t < cutoff).count() as u64;
            (
                format!(
                    "Raw rows older than {} UTC expire: {} of {} stored rows today.",
                    date_minute(cutoff, 0),
                    thousands(expiring),
                    thousands(raw_times.len() as u64)
                ),
                expiring > 0,
            )
        };
        let mut r = review(&self.lifecycle, changes, &expiry, now);
        for c in changes {
            let LifecycleChange::CreateRetention(d) = c else {
                continue;
            };
            let Some(cutoff) = d.raw_keep.cutoff(now) else {
                continue;
            };
            for run in jobs
                .iter()
                .filter(|j| j.state == RunState::Interrupted && j.range.start < cutoff)
            {
                r.blocked.push(format!(
                    "{} is interrupted and still needs raw rows from {} UTC. Resume or cancel it first, or keep raw rows at least {} days.",
                    run.id,
                    date_minute(run.range.start, 0),
                    (now - run.range.start).div_euclid(86_400) + 1
                ));
            }
        }
        r
    }

    /// Apply reviewed changes. A review of an older revision is refused: the
    /// catalog moved, so the impact it showed no longer holds.
    pub fn apply(
        &mut self,
        changes: &[LifecycleChange],
        reviewed: u64,
        raw_times: &[i64],
        jobs: &[BackfillRun],
        now: i64,
        operation: String,
    ) -> Result<Receipt, LifecycleError> {
        if reviewed != self.lifecycle.revision {
            return Err(LifecycleError::Stale {
                expected: reviewed,
                stored: self.lifecycle.revision,
            });
        }
        let review = self.review(changes, raw_times, jobs, now);
        if !review.blocked.is_empty() {
            return Err(LifecycleError::Blocked(review.blocked));
        }
        let l = &mut self.lifecycle;
        for c in changes {
            match c {
                LifecycleChange::CreateRetention(d) => {
                    l.policy = Some(d.name.clone());
                    l.raw_keep = d.raw_keep;
                }
                LifecycleChange::DropRetention(p) => {
                    l.rollups.retain(|r| r.policy() != Some(p.as_str()));
                    l.policy = None;
                    l.raw_keep = Retention::Forever;
                }
                LifecycleChange::CreateRollup(d) => l.rollups.push(RollupDef {
                    name: d.name.trim().to_string(),
                    input: d.input.clone(),
                    bucket: d.bucket.label().to_string(),
                    outputs: Some(d.outputs.clone()),
                    group_by: Some(d.group_by.clone()),
                    refresh: d.refresh.clone(),
                    keep: None,
                }),
                LifecycleChange::DropRollup(name) => l.rollups.retain(|r| r.name != *name),
                LifecycleChange::LatePolicy(p) => l.late = Some(*p),
            }
        }
        l.revision += 1;
        Ok(Receipt {
            operation: Some(operation),
            applied: changes.len(),
            revision: l.revision,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::format::epoch;
    use crate::models::timeseries::lifecycle::{RetentionDraft, RollupDraft};
    use crate::models::timeseries::{Bucket, TimeSpan};

    const NOW: i64 = epoch(2026, 6, 13, 13, 40, 0);

    fn times() -> Vec<i64> {
        // One row a day for the last 60 days.
        (0..60).map(|d| NOW - d * 86_400).collect()
    }

    fn interrupted() -> BackfillRun {
        BackfillRun {
            id: "backfill102".into(),
            target: "sales_daily".into(),
            state: RunState::Interrupted,
            range: TimeSpan::new(epoch(2026, 4, 11, 0, 0, 0), epoch(2026, 4, 18, 0, 0, 0)),
            started: 0,
            stopped: None,
            rows: 1,
            planned: 2,
            checkpoint: Some(1),
            idempotency_key: "k".into(),
        }
    }

    /// The store with its policy dropped, so a new one can be created.
    fn without_policy() -> LifecycleStore {
        let mut s = LifecycleStore::seeded();
        let drop = [LifecycleChange::DropRetention("sales_retention".into())];
        s.apply(&drop, 1, &[], &[], NOW, "op-0".into())
            .expect("dropped");
        s
    }

    fn create(days: u32) -> LifecycleChange {
        let mut d = RetentionDraft::new(&LifecycleStore::seeded().lifecycle);
        d.raw_keep = Retention::Days(days);
        LifecycleChange::CreateRetention(d)
    }

    #[test]
    fn the_seed_matches_the_retention_table_the_design_shows() {
        let t = LifecycleStore::seeded().lifecycle.tiers();
        let row = |i: usize| {
            (
                t[i].name.clone(),
                t[i].input.clone(),
                t[i].bucket.clone(),
                t[i].keep.map(Retention::label),
                t[i].refresh.as_ref().map(RefreshPolicy::label),
            )
        };
        assert_eq!(
            row(0),
            ("sales".into(), None, None, Some("90d".into()), None)
        );
        assert_eq!(
            row(1),
            (
                "sales_hourly".into(),
                Some("sales".into()),
                Some("1h".into()),
                Some("365d".into()),
                Some("Every 1m".into())
            )
        );
        assert_eq!(row(2).3, Some("1095d".into()));
    }

    #[test]
    fn dropping_the_policy_keeps_raw_rows_forever() {
        let s = without_policy();
        assert_eq!(s.lifecycle.policy, None);
        assert_eq!(s.lifecycle.raw_keep, Retention::Forever);
        assert_eq!(s.lifecycle.rollups.len(), 2, "no rollup was a tier");
    }

    #[test]
    fn a_new_policy_counts_the_rows_it_expires_and_is_irreversible() {
        let s = without_policy();
        let r = s.review(&[create(30)], &times(), &[], NOW);
        assert!(r.blocked.is_empty(), "{:?}", r.blocked);
        assert!(r.items[0].irreversible);
        assert!(
            r.items[0].impact[0].contains("29 of 60"),
            "{:?}",
            r.items[0].impact
        );
        assert!(r.items[0].sql.contains("RAW RETAIN '30d'"));
        let long = s.review(&[create(180)], &times(), &[], NOW);
        assert!(!long.items[0].irreversible);
    }

    #[test]
    fn an_interrupted_backfill_blocks_a_policy_that_would_expire_its_input() {
        let s = without_policy();
        let r = s.review(&[create(30)], &times(), &[interrupted()], NOW);
        assert_eq!(r.blocked.len(), 1);
        assert!(
            r.blocked[0].contains("backfill102") && r.blocked[0].contains("at least 64 days"),
            "{}",
            r.blocked[0]
        );
        let ok = s.review(&[create(64)], &times(), &[interrupted()], NOW);
        assert!(ok.blocked.is_empty());
    }

    #[test]
    fn apply_refuses_a_review_of_an_older_revision() {
        let mut s = without_policy();
        let err = s
            .apply(&[create(60)], 1, &times(), &[], NOW, "op-1".into())
            .expect_err("stale");
        assert_eq!(
            err,
            LifecycleError::Stale {
                expected: 1,
                stored: 2
            }
        );
        assert_eq!(s.lifecycle.raw_keep, Retention::Forever);
    }

    #[test]
    fn apply_changes_the_catalog_and_returns_an_audit_receipt() {
        let mut s = without_policy();
        let r = s
            .apply(&[create(60)], 2, &times(), &[], NOW, "op-0105".into())
            .expect("applied");
        assert_eq!(
            (r.operation.as_deref(), r.applied, r.revision),
            (Some("op-0105"), 1, 3)
        );
        assert_eq!(s.lifecycle.raw_keep, Retention::Days(60));
        assert_eq!(s.lifecycle.policy.as_deref(), Some("sales_retention"));
        // The same review cannot be applied twice.
        assert!(
            s.apply(&[create(60)], 2, &times(), &[], NOW, "op-2".into())
                .is_err()
        );
    }

    #[test]
    fn a_new_rollup_joins_the_tiers_and_a_drop_removes_it() {
        let mut s = LifecycleStore::seeded();
        let mut d = RollupDraft::blank(&s.lifecycle);
        d.name = "sales_6h".into();
        d.bucket = Bucket::Hour6;
        d.outputs = outputs();
        let c = [LifecycleChange::CreateRollup(d)];
        let review = s.review(&c, &[], &[], NOW);
        assert!(review.blocked.is_empty(), "{:?}", review.blocked);
        assert!(review.items[0].sql.contains("BUCKET '6h'"));
        s.apply(&c, 1, &[], &[], NOW, "op-3".into())
            .expect("applied");
        assert_eq!(
            s.lifecycle.rollup("sales_6h").map(|r| r.keep),
            Some(None),
            "Studio sets no rollup retention"
        );
        let drop = [LifecycleChange::DropRollup("sales_6h".into())];
        s.apply(&drop, 2, &[], &[], NOW, "op-4".into())
            .expect("dropped");
        assert!(s.lifecycle.rollup("sales_6h").is_none());
    }

    #[test]
    fn a_blocked_review_cannot_be_applied() {
        let mut s = LifecycleStore::seeded();
        let d = RollupDraft::blank(&s.lifecycle);
        let c = [LifecycleChange::CreateRollup(d)];
        let err = s
            .apply(&c, 1, &[], &[], NOW, "op".into())
            .expect_err("blocked");
        assert!(matches!(err, LifecycleError::Blocked(_)));
        assert_eq!(s.lifecycle.rollups.len(), 2);
    }

    #[test]
    fn a_late_policy_change_is_reviewed_and_applied() {
        let mut s = LifecycleStore::seeded();
        let mut p = s.lifecycle.late.expect("late");
        p.horizon_days = 14;
        let c = [LifecycleChange::LatePolicy(p)];
        assert!(s.review(&c, &[], &[], NOW).blocked.is_empty());
        s.apply(&c, 1, &[], &[], NOW, "op".into()).expect("applied");
        assert_eq!(s.lifecycle.late.map(|l| l.horizon_days), Some(14));
    }

    #[test]
    fn a_refresh_is_queued_without_a_progress_claim() {
        let mut s = LifecycleStore::seeded();
        s.queue_refresh("sales_hourly", "op-9".into(), NOW)
            .expect("queued");
        let runs = s.runs("sales_hourly");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "Queued");
        assert!(s.runs("sales_daily").is_empty());
        assert!(s.queue_refresh("nope", "op".into(), NOW).is_err());
    }
}
