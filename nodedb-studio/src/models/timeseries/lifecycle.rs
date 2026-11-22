//! Lifecycle of a timeseries collection: raw retention, rollups, and the
//! late-data policy.
//!
//! A saved definition is not a runtime state. Nothing here says a rollup is
//! fresh, complete, or backfilled: those facts come from measured telemetry
//! and read `None` until the server reports them.
//!
//! Raw retention is a retention policy. A policy and a rollup are created
//! and dropped, never edited: NodeDB 0.6.2 has no statement that changes
//! one's retention, outputs, or grouping.

use crate::models::timeseries::is_identifier;
pub use crate::models::timeseries::rollup::{RefreshPolicy, RollupDef, RollupFn, RollupOutput};
pub use crate::models::timeseries::rollup_draft::{DraftField, RollupDraft};

/// A retention length in days. A server year is 365 days, so Studio shows
/// days and never calendar years.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retention {
    Days(u32),
    /// Nothing expires.
    Forever,
}

pub const MAX_RETENTION_DAYS: u32 = 36_500;

impl Retention {
    /// `90d` or `forever`.
    pub fn label(self) -> String {
        match self {
            Retention::Days(n) => format!("{n}d"),
            Retention::Forever => "forever".to_string(),
        }
    }

    /// Rows older than this instant are past retention at `now`. `None`
    /// when nothing expires.
    pub fn cutoff(self, now: i64) -> Option<i64> {
        match self {
            Retention::Days(n) => Some(now - i64::from(n) * 86_400),
            Retention::Forever => None,
        }
    }
}

/// Whether the session may make one kind of lifecycle change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Manage {
    Allowed,
    Denied(String),
    /// The server does not report enough to tell. Studio offers nothing.
    Unknown(String),
}

impl Manage {
    pub fn allowed(&self) -> bool {
        matches!(self, Manage::Allowed)
    }

    /// Why the change is not offered.
    pub fn why_not(&self) -> Option<&str> {
        match self {
            Manage::Allowed => None,
            Manage::Denied(why) | Manage::Unknown(why) => Some(why),
        }
    }
}

/// What happens to a write whose event time is already in a closed bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LateWrites {
    RecomputeAffected,
    AcceptIntoOpenBuckets,
    Quarantine,
    Reject,
}

impl LateWrites {
    pub const ALL: [LateWrites; 4] = [
        LateWrites::RecomputeAffected,
        LateWrites::AcceptIntoOpenBuckets,
        LateWrites::Quarantine,
        LateWrites::Reject,
    ];

    pub fn label(self) -> &'static str {
        match self {
            LateWrites::RecomputeAffected => "Recompute affected buckets",
            LateWrites::AcceptIntoOpenBuckets => "Accept into open buckets",
            LateWrites::Quarantine => "Quarantine",
            LateWrites::Reject => "Reject",
        }
    }
}

/// What happens to a write past the correction horizon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeyondHorizon {
    Reject,
    Quarantine,
    Accept,
    ScheduleRecompute,
}

impl BeyondHorizon {
    pub const ALL: [BeyondHorizon; 4] = [
        BeyondHorizon::Reject,
        BeyondHorizon::Quarantine,
        BeyondHorizon::Accept,
        BeyondHorizon::ScheduleRecompute,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BeyondHorizon::Reject => "Reject",
            BeyondHorizon::Quarantine => "Quarantine",
            BeyondHorizon::Accept => "Accept without recompute",
            BeyondHorizon::ScheduleRecompute => "Schedule a manual recompute",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatePolicy {
    /// How far back a late write still corrects its buckets.
    pub horizon_days: u32,
    pub within: LateWrites,
    pub beyond: BeyondHorizon,
}

impl LatePolicy {
    pub fn issue(&self) -> Option<&'static str> {
        if self.horizon_days == 0 || self.horizon_days > MAX_RETENTION_DAYS {
            Some("Set a correction horizon of at least one day.")
        } else {
            None
        }
    }
}

/// One row of the retention table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier {
    pub name: String,
    pub input: Option<String>,
    /// The bucket length as stored. `None` for the raw collection.
    pub bucket: Option<String>,
    /// `None`: not reported.
    pub keep: Option<Retention>,
    pub refresh: Option<RefreshPolicy>,
}

/// A collection's lifecycle as the catalog holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct Lifecycle {
    pub collection: String,
    pub time_field: String,
    /// The partition length. `None`: not reported.
    pub partition: Option<String>,
    /// The retention policy's name. `None`: the collection has none and
    /// keeps raw rows forever.
    pub policy: Option<String>,
    pub raw_keep: Retention,
    /// Where expired raw rows go. `None` is not configured.
    pub archive: Option<String>,
    pub rollups: Vec<RollupDef>,
    /// `None`: not reported.
    pub late: Option<LatePolicy>,
    /// Columns a rollup can sum, and columns it can group by.
    pub numeric_fields: Vec<String>,
    pub group_fields: Vec<String>,
    /// Who may create or drop the retention policy.
    pub retention_access: Manage,
    /// Who may create, drop, or refresh a rollup.
    pub rollup_access: Manage,
    /// Changes whenever the lifecycle changes. A review names the revision
    /// it read, and an apply is refused once it moved.
    pub revision: u64,
}

impl Lifecycle {
    /// The raw collection first, then each rollup.
    pub fn tiers(&self) -> Vec<Tier> {
        let mut tiers = vec![Tier {
            name: self.collection.clone(),
            input: None,
            bucket: None,
            keep: Some(self.raw_keep),
            refresh: None,
        }];
        tiers.extend(self.rollups.iter().map(|r| Tier {
            name: r.name.clone(),
            input: Some(r.input.clone()),
            bucket: Some(r.bucket.clone()),
            keep: r.keep,
            refresh: Some(r.refresh.clone()),
        }));
        tiers
    }

    pub fn rollup(&self, name: &str) -> Option<&RollupDef> {
        self.rollups.iter().find(|r| r.name == name)
    }

    /// The raw collection and every rollup: the names a new rollup cannot
    /// take.
    pub fn inputs(&self) -> Vec<String> {
        std::iter::once(self.collection.clone())
            .chain(self.rollups.iter().map(|r| r.name.clone()))
            .collect()
    }

    /// Rollups cut, directly or not, from `name`.
    pub fn dependents(&self, name: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut frontier = vec![name.to_string()];
        while let Some(n) = frontier.pop() {
            for r in self.rollups.iter().filter(|r| r.input == n) {
                if !out.contains(&r.name) {
                    out.push(r.name.clone());
                    frontier.push(r.name.clone());
                }
            }
        }
        out
    }

    /// The rollups the retention policy `policy` made as its tiers. The
    /// server drops them with the policy.
    pub fn policy_tiers(&self, policy: &str) -> Vec<&str> {
        self.rollups
            .iter()
            .filter(|r| r.policy() == Some(policy))
            .map(|r| r.name.as_str())
            .collect()
    }
}

/// A retention policy to create: raw rows older than `raw_keep` expire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionDraft {
    pub name: String,
    pub raw_keep: Retention,
}

impl RetentionDraft {
    /// A policy for `l`'s collection, named after it.
    pub fn new(l: &Lifecycle) -> Self {
        Self {
            name: format!("{}_retention", l.collection),
            raw_keep: Retention::Days(90),
        }
    }

    pub fn issue(&self) -> Option<String> {
        if !is_identifier(&self.name) {
            return Some("Name the policy with letters, digits, and underscores.".to_string());
        }
        match self.raw_keep {
            Retention::Days(n) if (1..=MAX_RETENTION_DAYS).contains(&n) => None,
            Retention::Days(_) => {
                Some(format!("Keep raw rows from 1 to {MAX_RETENTION_DAYS} days."))
            }
            Retention::Forever => {
                Some("A collection without a policy keeps raw rows forever.".to_string())
            }
        }
    }
}

/// One change waiting for review.
#[derive(Debug, Clone, PartialEq)]
pub enum LifecycleChange {
    CreateRetention(RetentionDraft),
    /// Drop the named retention policy and the tier rollups it made.
    DropRetention(String),
    CreateRollup(RollupDraft),
    DropRollup(String),
    LatePolicy(LatePolicy),
}

/// One change as the review shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewItem {
    pub title: String,
    pub sql: String,
    /// What the change does to data and to dependent tiers.
    pub impact: Vec<String>,
    /// The change deletes data that cannot be restored.
    pub irreversible: bool,
}

/// A review of pending changes, bound to the revision it read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeReview {
    pub revision: u64,
    pub items: Vec<ReviewItem>,
    /// Reasons the changes cannot be applied. Empty means they can.
    pub blocked: Vec<String>,
}

/// What an applied change leaves behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    /// The audit identifier of the operation. `None`: not reported.
    pub operation: Option<String>,
    pub applied: usize,
    pub revision: u64,
}

/// A refresh a person queued. Progress is not reported: the server gives
/// no measured progress, so none is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollupRun {
    pub operation: String,
    pub rollup: String,
    pub requested: i64,
    pub status: &'static str,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::models::timeseries::Bucket;

    fn out(func: RollupFn, column: Option<&str>, alias: &str) -> RollupOutput {
        RollupOutput {
            func,
            column: column.map(str::to_string),
            alias: alias.into(),
        }
    }

    pub(crate) fn hourly() -> RollupDef {
        RollupDef {
            name: "sales_hourly".into(),
            input: "sales".into(),
            bucket: Bucket::Hour1.label().into(),
            outputs: Some(vec![
                out(RollupFn::Sum, Some("revenue"), "revenue"),
                out(RollupFn::Count, None, "sale_count"),
            ]),
            group_by: Some(vec!["store_id".into(), "currency".into()]),
            refresh: RefreshPolicy::Interval("1m".into()),
            keep: Some(Retention::Days(365)),
        }
    }

    pub(crate) fn lifecycle() -> Lifecycle {
        Lifecycle {
            collection: "sales".into(),
            time_field: "sold_at".into(),
            partition: Some("1d".into()),
            policy: Some("sales_retention".into()),
            raw_keep: Retention::Days(90),
            archive: None,
            rollups: vec![hourly()],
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
        }
    }

    #[test]
    fn retention_reads_as_days_or_forever() {
        assert_eq!(Retention::Days(90).label(), "90d");
        assert_eq!(Retention::Forever.label(), "forever");
        assert_eq!(Retention::Days(1).cutoff(86_400), Some(0));
        assert_eq!(Retention::Forever.cutoff(86_400), None);
    }

    #[test]
    fn tiers_list_the_raw_collection_first() {
        let t = lifecycle().tiers();
        assert_eq!(t[0].name, "sales");
        assert_eq!(t[0].bucket, None);
        assert_eq!(t[0].keep, Some(Retention::Days(90)));
        assert_eq!(t[1].name, "sales_hourly");
        assert_eq!(t[1].bucket.as_deref(), Some("1h"));
    }

    #[test]
    fn dependents_follow_the_chain() {
        let mut l = lifecycle();
        let mut daily = hourly();
        daily.name = "sales_daily".into();
        daily.input = "sales_hourly".into();
        l.rollups.push(daily);
        assert_eq!(l.dependents("sales"), ["sales_hourly", "sales_daily"]);
        assert_eq!(l.dependents("sales_daily"), Vec::<String>::new());
    }

    #[test]
    fn a_policy_names_the_tiers_it_made() {
        let mut l = lifecycle();
        let mut tier = hourly();
        tier.name = "_policy_sales_retention_tier1".into();
        l.rollups.push(tier);
        assert_eq!(
            l.policy_tiers("sales_retention"),
            ["_policy_sales_retention_tier1"]
        );
        assert!(l.policy_tiers("other").is_empty());
    }

    #[test]
    fn a_retention_draft_keeps_raw_rows_whole_days() {
        let l = lifecycle();
        let mut d = RetentionDraft::new(&l);
        assert_eq!(d.name, "sales_retention");
        assert_eq!(d.issue(), None);
        d.raw_keep = Retention::Days(0);
        assert!(d.issue().is_some());
        d.raw_keep = Retention::Forever;
        assert!(d.issue().is_some());
        d.raw_keep = Retention::Days(30);
        d.name = "bad name".into();
        assert!(d.issue().is_some());
    }

    #[test]
    fn a_zero_horizon_is_refused() {
        let mut p = lifecycle().late.expect("late");
        assert!(p.issue().is_none());
        p.horizon_days = 0;
        assert!(p.issue().is_some());
    }

    #[test]
    fn only_allowed_offers_a_change() {
        assert!(Manage::Allowed.allowed());
        assert_eq!(Manage::Allowed.why_not(), None);
        let unknown = Manage::Unknown("owner not reported".into());
        assert!(!unknown.allowed());
        assert_eq!(unknown.why_not(), Some("owner not reported"));
        assert!(!Manage::Denied("no".into()).allowed());
    }
}
