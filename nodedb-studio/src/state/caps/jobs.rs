//! Scheduled jobs and materialized views: what the connected server can
//! serve of the two Events tabs.

use serde::{Deserialize, Serialize};

use crate::models::cron::CronDialect;
use crate::state::connection::Capabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default = "JobsCaps::all")]
pub struct JobsCaps {
    /// The cron forms the job editor accepts and how it finds next runs.
    pub cron: CronDialect,
    /// The server stores and reports a job's whole definition: its SQL,
    /// time zone, source, owner, timeout, retries, backoff, and the Queue
    /// overlap policy, and changes any of them. Off: a job takes a name, a
    /// schedule, SQL and Skip or Allow when it is created, the server
    /// reports neither its SQL nor that policy back, and only its schedule
    /// and enabled state change.
    pub full_definition: bool,
    /// A job's SQL is one `BEGIN ... END` block. The editor says so, and
    /// the server's parser judges the body.
    pub block_body: bool,
    /// Runs in progress, Run now, Cancel run, and the log of a run. Off: the
    /// server lists finished runs only.
    pub run_control: bool,
    /// The most runs the server lists for a job. A list this long can be
    /// cut. `None`: the server lists every run.
    pub history_limit: Option<u32>,
    /// A materialized view's refresh history, watermark, lag and
    /// dependencies.
    pub refresh_history: bool,
    /// A refresh swaps in the new rows at once. Off: a reader can see the
    /// view empty or part filled while it refreshes.
    pub atomic_refresh: bool,
}

impl JobsCaps {
    /// Everything: the mock.
    pub fn all() -> Self {
        Self {
            cron: CronDialect::Vixie,
            full_definition: true,
            block_body: false,
            run_control: true,
            history_limit: None,
            refresh_history: true,
            atomic_refresh: true,
        }
    }

    /// A NodeDB 0.7 server.
    pub fn nodedb_0_7() -> Self {
        Self {
            cron: CronDialect::NodeDb,
            // No statement returns a job's SQL, and ALTER SCHEDULE changes
            // only the cron and the enabled flag.
            full_definition: false,
            // A bare statement is a parse error: `expected Begin`.
            block_body: true,
            // SHOW SCHEDULE HISTORY lists finished runs. No statement runs,
            // cancels, or logs one.
            run_control: false,
            // SHOW SCHEDULE HISTORY returns the newest 50 (`schedule/show.rs`).
            history_limit: Some(50),
            // REFRESH writes no history and the catalog holds no watermark.
            refresh_history: false,
            // REFRESH truncates the view, then inserts each row.
            atomic_refresh: false,
        }
    }
}

/// The flags of `caps`. No connection offers everything: the tabs are
/// unreachable then.
pub fn jobs_caps(caps: Option<&Capabilities>) -> JobsCaps {
    caps.map_or_else(JobsCaps::all, |c| c.jobs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::mock;

    #[test]
    fn the_mock_offers_everything_and_nodedb_0_7_does_not() {
        let mock = mock::connections()
            .into_iter()
            .find_map(|c| c.profile)
            .map(|p| p.capabilities)
            .expect("a mock profile");
        assert_eq!(jobs_caps(Some(&mock)), JobsCaps::all());
        assert_eq!(jobs_caps(None), JobsCaps::all());
        let real = Capabilities {
            jobs: JobsCaps::nodedb_0_7(),
            ..mock
        };
        let c = jobs_caps(Some(&real));
        assert_eq!(c.cron, CronDialect::NodeDb);
        assert!(c.block_body);
        assert!(!(c.full_definition || c.run_control || c.refresh_history || c.atomic_refresh));
    }

    /// A profile saved before the flags existed came from the mock.
    #[test]
    fn a_profile_without_the_flags_offers_everything() {
        let old = r#"{"graph":true,"vector":true,"events":true,"timeseries":true,"spatial":true,"search":true,"sync":true,"cluster":true,"readonly":false}"#;
        let caps: Capabilities = sonic_rs::from_str(old).expect("loads");
        assert_eq!(caps.jobs, JobsCaps::all());
        let partial: JobsCaps = sonic_rs::from_str(r#"{"run_control":false}"#).expect("loads");
        assert_eq!(
            partial,
            JobsCaps {
                run_control: false,
                ..JobsCaps::all()
            }
        );
    }
}
