//! What the Timeseries pages may offer, by what a user sees.

use serde::{Deserialize, Serialize};

use crate::models::timeseries::GapPolicy;
use crate::state::connection::Capabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeseriesCaps {
    /// The Backfill page: preview, run, resume, and job history.
    pub backfill: bool,
    /// The Runs tab of a rollup: the refreshes queued for it.
    pub rollup_runs: bool,
    /// The late-data policy of a collection.
    pub late_policy: bool,
    /// Where expired raw rows go.
    pub archive: bool,
    /// Gap policies that add points: zero, carry forward, linear.
    pub gap_fill: bool,
}

impl TimeseriesCaps {
    /// The mock: every part.
    pub fn all() -> Self {
        Self {
            backfill: true,
            rollup_runs: true,
            late_policy: true,
            archive: true,
            gap_fill: true,
        }
    }

    /// NodeDB 0.7.0: no backfill statement, no refresh history, no
    /// late-data policy on a collection, no archive state. The chart shows
    /// an empty bucket as a gap.
    pub fn nodedb_0_7() -> Self {
        Self {
            backfill: false,
            rollup_runs: false,
            late_policy: false,
            archive: false,
            gap_fill: false,
        }
    }
}

/// The flags of `caps`. No connection offers every part: the pages are
/// unreachable then.
fn of(caps: Option<&Capabilities>) -> TimeseriesCaps {
    caps.map_or_else(TimeseriesCaps::all, |c| c.timeseries_caps)
}

/// Offer backfill: the Backfill page and its entry points.
pub fn offers_backfill(caps: Option<&Capabilities>) -> bool {
    of(caps).backfill
}

/// Offer a rollup's refresh history.
pub fn offers_rollup_runs(caps: Option<&Capabilities>) -> bool {
    of(caps).rollup_runs
}

/// Offer the late-data policy.
pub fn offers_late_policy(caps: Option<&Capabilities>) -> bool {
    of(caps).late_policy
}

/// Show the archive target.
pub fn shows_archive(caps: Option<&Capabilities>) -> bool {
    of(caps).archive
}

/// The gap policies a query may pick.
pub fn gap_policies(caps: Option<&Capabilities>) -> &'static [GapPolicy] {
    if of(caps).gap_fill {
        &GapPolicy::ALL
    } else {
        &[GapPolicy::Missing]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::gates::test_caps;

    fn on(ts: TimeseriesCaps) -> Capabilities {
        Capabilities {
            timeseries_caps: ts,
            ..test_caps()
        }
    }

    #[test]
    fn no_connection_offers_every_part() {
        assert!(offers_backfill(None));
        assert!(offers_rollup_runs(None));
        assert!(offers_late_policy(None));
        assert!(shows_archive(None));
        assert_eq!(gap_policies(None), &GapPolicy::ALL);
    }

    #[test]
    fn nodedb_0_7_hides_what_it_has_no_source_for() {
        let c = on(TimeseriesCaps::nodedb_0_7());
        assert!(!offers_backfill(Some(&c)));
        assert!(!offers_rollup_runs(Some(&c)));
        assert!(!offers_late_policy(Some(&c)));
        assert!(!shows_archive(Some(&c)));
        assert_eq!(gap_policies(Some(&c)), &[GapPolicy::Missing]);
    }

    #[test]
    fn the_mock_offers_every_part() {
        let c = on(TimeseriesCaps::all());
        assert!(offers_backfill(Some(&c)) && offers_rollup_runs(Some(&c)));
        assert!(offers_late_policy(Some(&c)) && shows_archive(Some(&c)));
        assert_eq!(gap_policies(Some(&c)).len(), 4);
    }

    /// A profile saved before the flags existed came from the mock.
    #[test]
    fn a_profile_saved_before_the_flags_existed_offers_every_part() {
        let old = r#"{"graph":true,"vector":true,"events":true,"timeseries":true,"spatial":true,"search":true,"sync":true,"cluster":true,"readonly":false}"#;
        let c: Capabilities = sonic_rs::from_str(old).expect("loads");
        assert_eq!(c.timeseries_caps, TimeseriesCaps::all());
    }
}
