//! Rollup definitions: refresh policy, stored aggregates, and the
//! `CREATE CONTINUOUS AGGREGATE` statement a definition renders as.

use crate::models::timeseries::Bucket;
use crate::models::timeseries::ddl;
use crate::models::timeseries::lifecycle::Retention;

/// The intervals a new rollup may refresh on.
pub const REFRESH_EVERY: [&str; 3] = ["1m", "5m", "1h"];

/// When a rollup folds new rows in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshPolicy {
    /// A fixed interval such as `1m`.
    Interval(String),
    OnSeal,
    OnFlush,
    Manual,
}

impl RefreshPolicy {
    pub fn label(&self) -> String {
        match self {
            RefreshPolicy::Interval(i) => format!("Every {i}"),
            RefreshPolicy::OnSeal => "On seal".to_string(),
            RefreshPolicy::OnFlush => "On flush".to_string(),
            RefreshPolicy::Manual => "Manual".to_string(),
        }
    }

    /// The `WITH (...)` entry.
    pub fn sql(&self) -> String {
        match self {
            RefreshPolicy::Interval(i) => format!("refresh_interval='{i}'"),
            RefreshPolicy::OnSeal => "refresh_policy='on_seal'".to_string(),
            RefreshPolicy::OnFlush => "refresh_policy='on_flush'".to_string(),
            RefreshPolicy::Manual => "refresh_policy='manual'".to_string(),
        }
    }
}

/// An aggregate a rollup stores. Studio never derives an average from a
/// stored sum and count: a NodeDB 0.7.0 rollup's `count(col)` counts rows
/// whose value is NULL, which its `sum` skips (checked live).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollupFn {
    Sum,
    Count,
    Min,
    Max,
}

impl RollupFn {
    pub const ALL: [RollupFn; 4] = [RollupFn::Sum, RollupFn::Count, RollupFn::Min, RollupFn::Max];

    pub fn sql(self) -> &'static str {
        match self {
            RollupFn::Sum => "sum",
            RollupFn::Count => "count",
            RollupFn::Min => "min",
            RollupFn::Max => "max",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RollupFn::Sum => "SUM",
            RollupFn::Count => "COUNT",
            RollupFn::Min => "MIN",
            RollupFn::Max => "MAX",
        }
    }
}

/// One stored output of a rollup, in terms of the collection's columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollupOutput {
    pub func: RollupFn,
    /// `None` is `COUNT(*)`.
    pub column: Option<String>,
    pub alias: String,
}

impl RollupOutput {
    /// `SUM(revenue)` or `COUNT(*)`.
    pub fn logical(&self) -> String {
        format!(
            "{}({})",
            self.func.label(),
            self.column.as_deref().unwrap_or("*")
        )
    }

    /// `revenue = SUM(revenue)`.
    pub fn line(&self) -> String {
        format!("{} = {}", self.alias, self.logical())
    }
}

/// A saved continuous aggregate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollupDef {
    pub name: String,
    /// The collection, or the rollup this one is cut from.
    pub input: String,
    /// The bucket length as the server stores it: `1h`, `90m`.
    pub bucket: String,
    /// `None`: not reported.
    pub outputs: Option<Vec<RollupOutput>>,
    /// `None`: not reported.
    pub group_by: Option<Vec<String>>,
    pub refresh: RefreshPolicy,
    /// `None`: not reported.
    pub keep: Option<Retention>,
}

impl RollupDef {
    /// The bucket, when it is one Studio charts.
    pub fn fixed_bucket(&self) -> Option<Bucket> {
        Bucket::from_label(&self.bucket)
    }

    /// The retention policy that made this rollup as one of its tiers. The
    /// server names a tier `_policy_<policy>_tier<n>`.
    pub fn policy(&self) -> Option<&str> {
        let (policy, n) = self.name.strip_prefix("_policy_")?.rsplit_once("_tier")?;
        (!policy.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .then_some(policy)
    }

    /// The `CREATE CONTINUOUS AGGREGATE` statement. `None` when the server
    /// does not report the outputs.
    pub fn sql(&self) -> Option<String> {
        Some(ddl::create_rollup(
            &self.name,
            &self.input,
            &self.bucket,
            self.outputs.as_deref()?,
            self.group_by.as_deref().unwrap_or_default(),
            &self.refresh,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::timeseries::lifecycle::tests::hourly;

    #[test]
    fn the_hourly_definition_renders_as_the_server_syntax() {
        let sql = hourly().sql().expect("reported");
        assert!(sql.starts_with("CREATE CONTINUOUS AGGREGATE sales_hourly\nON sales\nBUCKET '1h'"));
        assert!(sql.contains("sum(revenue) AS revenue"));
        assert!(sql.contains("count(*) AS sale_count"));
        assert!(sql.contains("GROUP BY store_id, currency"));
        assert!(sql.ends_with("WITH (refresh_interval='1m')"), "{sql}");
        assert!(!sql.contains("retention"), "Studio never sets one: {sql}");
    }

    #[test]
    fn an_unreported_definition_renders_nothing() {
        let mut r = hourly();
        r.outputs = None;
        assert_eq!(r.sql(), None);
    }

    #[test]
    fn a_policy_tier_names_its_policy() {
        let mut r = hourly();
        for (name, policy) in [
            ("_policy_p1_tier1", Some("p1")),
            ("_policy_sales_tier_x_tier12", Some("sales_tier_x")),
            ("_policy__tier1", None),
            ("_policy_p1_tier", None),
            ("_policy_p1_tierx", None),
            ("sales_hourly", None),
        ] {
            r.name = name.into();
            assert_eq!(r.policy(), policy, "{name}");
        }
    }

    #[test]
    fn only_the_six_studio_buckets_are_fixed() {
        let mut r = hourly();
        assert_eq!(r.fixed_bucket(), Some(Bucket::Hour1));
        r.bucket = "90m".into();
        assert_eq!(r.fixed_bucket(), None);
    }
}
