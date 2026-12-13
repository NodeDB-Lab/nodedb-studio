//! Scheduled jobs: named SQL that the server runs on a cron schedule.
//!
//! A schedule is not a stream. A job runs, ends, and leaves a run in its
//! history. Run now, Disable, and Cancel run are separate operations on a
//! job or on one run.

use serde::{Deserialize, Serialize};

use crate::models::cron::{CronDialect, CronError, Schedule};
use crate::models::feeds::Tone;
use crate::models::zone::Zone;
use crate::services::error::StudioError;
use crate::state::caps::jobs::JobsCaps;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverlapPolicy {
    /// Start no new run while one is running.
    Skip,
    /// Start the new run when the current one ends.
    Queue,
    /// Run in parallel.
    Allow,
}

impl OverlapPolicy {
    pub const ALL: [OverlapPolicy; 3] = [
        OverlapPolicy::Skip,
        OverlapPolicy::Queue,
        OverlapPolicy::Allow,
    ];

    pub fn label(self) -> &'static str {
        match self {
            OverlapPolicy::Skip => "Skip",
            OverlapPolicy::Queue => "Queue",
            OverlapPolicy::Allow => "Allow",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            OverlapPolicy::Skip => "Start no new run while one is running",
            OverlapPolicy::Queue => "Start the new run when the current one ends",
            OverlapPolicy::Allow => "Run in parallel",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunState {
    Running,
    Success,
    Failed,
    Cancelled,
}

impl RunState {
    pub fn label(self) -> &'static str {
        match self {
            RunState::Running => "Running",
            RunState::Success => "Success",
            RunState::Failed => "Failed",
            RunState::Cancelled => "Cancelled",
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            RunState::Running => Tone::Warn,
            RunState::Success => Tone::Ok,
            RunState::Failed => Tone::Err,
            RunState::Cancelled => Tone::Idle,
        }
    }
}

/// Timeouts a job can use, in seconds.
pub const TIMEOUTS: [u32; 6] = [30, 60, 300, 900, 1800, 3600];
/// Backoff intervals between retries, in seconds.
pub const BACKOFFS: [u32; 4] = [10, 30, 60, 300];

/// `30 s`, `5 min`, `1 h`.
pub fn secs_label(secs: u32) -> String {
    match secs {
        s if s >= 3600 && s % 3600 == 0 => format!("{} h", s / 3600),
        s if s >= 60 && s % 60 == 0 => format!("{} min", s / 60),
        s => format!("{s} s"),
    }
}

/// A scheduled job. `None` is a fact the server does not report, which the
/// view shows as "Not reported".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledJob {
    /// Stable identity.
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub cron: String,
    /// An IANA name from `Zone`.
    pub timezone: Option<String>,
    /// The collection the SQL reads, as `database.collection`.
    pub source: Option<String>,
    pub sql: Option<String>,
    /// The role the SQL runs as. On NodeDB the user who created the job:
    /// the SQL runs as a superuser under that name.
    pub owner: String,
    pub timeout_secs: Option<u32>,
    pub overlap: OverlapPolicy,
    pub retries: Option<u32>,
    pub backoff_secs: Option<u32>,
    /// Changes with every edit, not with enable or disable. A save names
    /// the revision it read. NodeDB keeps no revision: there it is a
    /// fingerprint of the listed definition.
    pub revision: u64,
}

/// The jobs of a database and when they were read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobList {
    /// Seconds since the epoch, UTC, by the clock of whoever read the list.
    /// Next runs count from here.
    pub observed_at: i64,
    pub jobs: Vec<ScheduledJob>,
}

/// When a job list was read: the reader's clock then, and the local
/// monotonic instant, so a preview drawn later counts from now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListClock {
    pub observed_at: i64,
    pub read_at: std::time::Instant,
}

impl ListClock {
    /// The clock of the list `read` holds, read at `read_at`: any list the
    /// server returned, an empty one included. `None` when no list was read
    /// or the read failed: the clock is then unknown, never the epoch.
    pub fn of(
        read: Option<&Result<JobList, StudioError>>,
        read_at: std::time::Instant,
    ) -> Option<Self> {
        let list = read?.as_ref().ok()?;
        Some(Self {
            observed_at: list.observed_at,
            read_at,
        })
    }

    /// The clock `since_read` after the read: an edit made later must not
    /// show a run already past.
    pub fn at(&self, since_read: std::time::Duration) -> i64 {
        self.observed_at
            .saturating_add(i64::try_from(since_read.as_secs()).unwrap_or(i64::MAX))
    }

    /// The clock now.
    pub fn now(&self) -> i64 {
        self.at(self.read_at.elapsed())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRun {
    pub id: String,
    pub job: String,
    /// `2026-06-13 02:00:00`, UTC. NodeDB 0.7.0 records a failed run at
    /// the time it fails.
    pub started: String,
    pub state: RunState,
    /// `None` while the run has not ended, and for a failed NodeDB run: the
    /// server records none.
    pub duration_ms: Option<u64>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    pub at: String,
    pub text: String,
}

/// A field of the job form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobField {
    Name,
    Schedule,
    Timezone,
    Source,
    Sql,
    Owner,
    Retries,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobIssue {
    pub at: JobField,
    pub message: String,
}

/// The job editor's fields. It edits an existing job, or a new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobForm {
    pub name: String,
    pub cron: String,
    pub timezone: String,
    pub source: String,
    /// `None`: a stored job whose SQL the server does not report. It is
    /// neither shown nor sent, and never reads as empty SQL.
    pub sql: Option<String>,
    pub owner: String,
    pub timeout_secs: u32,
    pub overlap: OverlapPolicy,
    pub retries: String,
    pub backoff_secs: u32,
}

impl JobForm {
    pub fn blank(source: &str, owner: &str) -> Self {
        Self {
            name: String::new(),
            cron: "0 2 * * *".into(),
            timezone: Zone::Utc.name().into(),
            source: source.to_string(),
            sql: Some(String::new()),
            owner: owner.to_string(),
            timeout_secs: 300,
            overlap: OverlapPolicy::Skip,
            retries: "3".into(),
            backoff_secs: 30,
        }
    }

    /// The form of a stored job. A field the server does not report is
    /// blank: the editor neither shows it nor sends it (`JobsCaps`).
    pub fn of(job: &ScheduledJob) -> Self {
        Self {
            name: job.name.clone(),
            cron: job.cron.clone(),
            timezone: job.timezone.clone().unwrap_or_default(),
            source: job.source.clone().unwrap_or_default(),
            sql: job.sql.clone(),
            owner: job.owner.clone(),
            timeout_secs: job.timeout_secs.unwrap_or_default(),
            overlap: job.overlap,
            retries: job.retries.map(|n| n.to_string()).unwrap_or_default(),
            backoff_secs: job.backoff_secs.unwrap_or_default(),
        }
    }

    pub fn retries_value(&self) -> Option<u32> {
        self.retries.trim().parse().ok().filter(|n| *n <= 10)
    }

    pub fn zone(&self) -> Option<Zone> {
        Zone::from_name(&self.timezone)
    }

    /// The next `count` runs after `now`, as UTC instants. Without a time
    /// zone setting the zone is UTC, NodeDB's default.
    pub fn next_runs(
        &self,
        now: i64,
        count: usize,
        caps: &JobsCaps,
    ) -> Result<Vec<i64>, CronError> {
        let schedule = Schedule::parse(&self.cron, caps.cron)?;
        let zone = match caps.full_definition {
            true => self.zone().unwrap_or(Zone::Utc),
            false => Zone::Utc,
        };
        Ok(schedule.next_runs(now, zone, count))
    }

    /// Whether a job created at `now` can run before its first listed run,
    /// in the current minute. NodeDB fires a new schedule in the minute it
    /// is created when the cron matches it.
    pub fn runs_this_minute(&self, now: i64, caps: &JobsCaps) -> bool {
        if caps.cron != CronDialect::NodeDb {
            return false;
        }
        let minute = now - now.rem_euclid(60);
        self.next_runs(minute - 1, 1, caps)
            .is_ok_and(|runs| runs.first() == Some(&minute))
    }

    /// What stops the form from saving, against the server `caps` describes.
    /// `editing` names the stored job the form edits.
    pub fn issues(
        &self,
        others: &[ScheduledJob],
        editing: Option<&str>,
        caps: &JobsCaps,
    ) -> Vec<JobIssue> {
        let issue = |at, message: String| JobIssue { at, message };
        let mut out = Vec::new();
        let name = self.name.trim();
        if name.is_empty() {
            out.push(issue(JobField::Name, "Name the job.".into()));
        } else if !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            || !name.starts_with(|c: char| c.is_ascii_lowercase())
        {
            out.push(issue(
                JobField::Name,
                "Use lowercase letters, digits, and underscores, starting with a letter.".into(),
            ));
        } else if others
            .iter()
            .any(|j| j.name == name && Some(j.id.as_str()) != editing)
        {
            out.push(issue(
                JobField::Name,
                format!("A job named `{name}` exists. Choose another name."),
            ));
        }
        if let Err(e) = Schedule::parse(&self.cron, caps.cron) {
            out.push(issue(JobField::Schedule, e.to_string()));
        }
        // A stored job's SQL and policy are fixed where the server changes
        // only its schedule.
        let definition = editing.is_none() || caps.full_definition;
        if definition {
            match self.sql.as_deref().map(str::trim) {
                // A stored job keeps the SQL the server does not report.
                None if editing.is_some() => {}
                // The shape of a NodeDB block is the server's to judge: its
                // parser refuses a bad body before it stores anything.
                None | Some("") => {
                    out.push(issue(JobField::Sql, "Enter the SQL the job runs.".into()));
                }
                Some(_) => {}
            }
        }
        if !caps.full_definition {
            return out;
        }
        if self.zone().is_none() {
            out.push(issue(
                JobField::Timezone,
                format!(
                    "`{}` is not a time zone Studio can schedule in.",
                    self.timezone
                ),
            ));
        }
        if self.source.trim().is_empty() {
            out.push(issue(
                JobField::Source,
                "Pick the source collection.".into(),
            ));
        }
        if self.owner.trim().is_empty() {
            out.push(issue(
                JobField::Owner,
                "Name the role the job runs as.".into(),
            ));
        }
        if self.retries_value().is_none() {
            out.push(issue(JobField::Retries, "Enter 0 to 10 retries.".into()));
        }
        out
    }

    /// The fields that differ from `job`, as `(label, was, now)`.
    pub fn changes_from(&self, job: &ScheduledJob) -> Vec<(&'static str, String, String)> {
        let was = JobForm::of(job);
        let mut out = Vec::new();
        let mut diff = |label: &'static str, a: String, b: String| {
            if a != b {
                out.push((label, a, b));
            }
        };
        diff("Name", was.name.clone(), self.name.clone());
        diff("Schedule", was.cron.clone(), self.cron.clone());
        diff("Time zone", was.timezone.clone(), self.timezone.clone());
        diff("Source", was.source.clone(), self.source.clone());
        diff("Owner", was.owner.clone(), self.owner.clone());
        diff(
            "Timeout",
            secs_label(was.timeout_secs),
            secs_label(self.timeout_secs),
        );
        diff(
            "Overlap policy",
            was.overlap.label().into(),
            self.overlap.label().into(),
        );
        diff("Retry attempts", was.retries.clone(), self.retries.clone());
        diff(
            "Backoff interval",
            secs_label(was.backoff_secs),
            secs_label(self.backoff_secs),
        );
        diff(
            "SQL",
            line_summary(was.sql.as_deref()),
            line_summary(self.sql.as_deref()),
        );
        out
    }
}

fn line_summary(sql: Option<&str>) -> String {
    let Some(sql) = sql else {
        return "Not reported".to_string();
    };
    let n = sql.lines().count();
    format!("{n} line{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::format::{date_minute, epoch};

    const ALL: JobsCaps = JobsCaps {
        cron: crate::models::cron::CronDialect::Vixie,
        full_definition: true,
        block_body: false,
        run_control: true,
        history_limit: None,
        refresh_history: true,
        atomic_refresh: true,
    };

    fn job() -> ScheduledJob {
        crate::data::mock::seeded_jobs().jobs.remove(0)
    }

    #[test]
    fn labels_pick_the_largest_whole_unit() {
        assert_eq!(secs_label(30), "30 s");
        assert_eq!(secs_label(300), "5 min");
        assert_eq!(secs_label(3600), "1 h");
        assert_eq!(secs_label(90), "90 s");
    }

    #[test]
    fn the_seeded_job_is_a_valid_form() {
        let j = job();
        assert!(JobForm::of(&j).issues(&[], None, &ALL).is_empty());
    }

    #[test]
    fn a_bad_schedule_names_the_field() {
        let mut f = JobForm::of(&job());
        f.cron = "0 25 * * *".into();
        let issues = f.issues(&[], None, &ALL);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].at, JobField::Schedule);
        assert_eq!(issues[0].message, "hour: `25` is outside 0-23");
        assert!(f.next_runs(0, 3, &ALL).is_err());
    }

    #[test]
    fn next_runs_follow_the_schedule_and_zone() {
        let mut f = JobForm::of(&job());
        let now = epoch(2026, 6, 13, 13, 42, 30);
        let runs: Vec<_> = f
            .next_runs(now, 3, &ALL)
            .expect("parses")
            .into_iter()
            .map(|t| date_minute(t, 0))
            .collect();
        assert_eq!(
            runs,
            ["2026-06-14 02:00", "2026-06-15 02:00", "2026-06-16 02:00"]
        );
        f.timezone = "Asia/Kuala_Lumpur".into();
        let first = f.next_runs(now, 1, &ALL).expect("parses")[0];
        assert_eq!(date_minute(first, 0), "2026-06-13 18:00");
    }

    #[test]
    fn a_name_in_use_is_refused_unless_it_is_the_jobs_own() {
        let list = crate::data::mock::seeded_jobs().jobs;
        let mut f = JobForm::of(&list[0]);
        f.name = list[1].name.clone();
        assert_eq!(
            f.issues(&list, Some(&list[0].id), &ALL)[0].at,
            JobField::Name
        );
        f.name = list[0].name.clone();
        assert!(f.issues(&list, Some(&list[0].id), &ALL).is_empty());
        assert_eq!(f.issues(&list, None, &ALL)[0].at, JobField::Name);
    }

    #[test]
    fn a_blank_new_job_needs_a_name_and_sql() {
        let at: Vec<_> = JobForm::blank("analytics.sales", "rollup_service")
            .issues(&[], None, &ALL)
            .iter()
            .map(|i| i.at)
            .collect();
        assert_eq!(at, [JobField::Name, JobField::Sql]);
    }

    #[test]
    fn an_edit_lists_only_what_changed() {
        let j = job();
        let mut f = JobForm::of(&j);
        assert!(f.changes_from(&j).is_empty());
        f.cron = "30 2 * * *".into();
        f.overlap = OverlapPolicy::Queue;
        let labels: Vec<_> = f.changes_from(&j).iter().map(|c| c.0).collect();
        assert_eq!(labels, ["Schedule", "Overlap policy"]);
    }

    #[test]
    fn retries_are_bounded() {
        let mut f = JobForm::of(&job());
        f.retries = "11".into();
        assert_eq!(f.issues(&[], None, &ALL)[0].at, JobField::Retries);
        f.retries = "0".into();
        assert!(f.issues(&[], None, &ALL).is_empty());
    }

    #[test]
    fn all_is_the_mock_set() {
        assert_eq!(ALL, JobsCaps::all());
    }

    /// A job as NodeDB 0.7.0 lists it.
    fn listed() -> ScheduledJob {
        ScheduledJob {
            id: "nightly".into(),
            name: "nightly".into(),
            enabled: true,
            cron: "0 2 * * *".into(),
            timezone: None,
            source: None,
            sql: None,
            owner: "nodedb".into(),
            timeout_secs: None,
            overlap: OverlapPolicy::Allow,
            retries: None,
            backoff_secs: None,
            revision: 7,
        }
    }

    #[test]
    fn nodedb_checks_a_new_job_for_a_name_a_schedule_and_its_sql() {
        let n = JobsCaps::nodedb_0_7();
        let mut f = JobForm::blank("", "nodedb");
        f.name = "nightly".into();
        f.cron = "0 2 * * mon".into();
        f.sql = Some("INSERT INTO t (id) VALUES ('a');".into());
        // An empty source and owner are no issue: NodeDB takes neither.
        f.source.clear();
        f.owner.clear();
        let at: Vec<_> = f.issues(&[], None, &n).iter().map(|i| i.at).collect();
        assert_eq!(at, [JobField::Schedule]);
        f.sql = Some(String::new());
        let at: Vec<_> = f.issues(&[], None, &n).iter().map(|i| i.at).collect();
        assert_eq!(at, [JobField::Schedule, JobField::Sql]);
        f.cron = "0 2 * * 1".into();
        f.sql = Some("begin\n  INSERT INTO t (id) VALUES ('a');\nend;".into());
        assert!(f.issues(&[], None, &n).is_empty());
    }

    #[test]
    fn nodedb_checks_only_the_schedule_of_a_stored_job() {
        let n = JobsCaps::nodedb_0_7();
        let j = listed();
        let mut f = JobForm::of(&j);
        assert_eq!(f.sql, None, "the SQL is not reported, not empty");
        assert!(f.changes_from(&j).is_empty(), "no SQL change is read");
        let mut typed = f.clone();
        typed.sql = Some(String::new());
        assert_eq!(typed.changes_from(&j)[0].0, "SQL", "empty SQL is a change");
        assert!(
            f.issues(std::slice::from_ref(&j), Some(&j.id), &n)
                .is_empty()
        );
        f.cron = "@daily".into();
        let issues = f.issues(std::slice::from_ref(&j), Some(&j.id), &n);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].at, JobField::Schedule);
    }

    #[test]
    fn nodedb_next_runs_are_utc_and_match_both_day_fields() {
        let mut f = JobForm::of(&listed());
        f.timezone = "Asia/Kuala_Lumpur".into();
        f.cron = "0 0 15 * 1".into();
        let now = epoch(2026, 6, 13, 13, 42, 30);
        let runs: Vec<_> = f
            .next_runs(now, 2, &JobsCaps::nodedb_0_7())
            .expect("parses")
            .into_iter()
            .map(|t| date_minute(t, 0))
            .collect();
        assert_eq!(runs, ["2026-06-15 00:00", "2027-02-15 00:00"]);
    }

    /// A list read at 01:55 and an edit at 02:30: the next run of
    /// `0 2 * * *` is tomorrow, not 02:00 today.
    #[test]
    fn a_preview_counts_from_now_not_from_the_read() {
        let clock = ListClock {
            observed_at: epoch(2026, 6, 13, 1, 55, 0),
            read_at: std::time::Instant::now(),
        };
        let now = clock.at(std::time::Duration::from_secs(35 * 60));
        assert_eq!(now, epoch(2026, 6, 13, 2, 30, 0));
        let mut f = JobForm::of(&listed());
        f.cron = "0 2 * * *".into();
        let next = f
            .next_runs(now, 1, &JobsCaps::nodedb_0_7())
            .expect("parses");
        assert_eq!(date_minute(next[0], 0), "2026-06-14 02:00");
    }

    /// NodeDB considers the current minute for a schedule it has not fired
    /// yet (`pending_minute_ticks` with no last tick): a new job whose cron
    /// matches this minute runs in it.
    #[test]
    fn a_new_job_can_run_in_the_minute_it_is_created_on_nodedb() {
        let n = JobsCaps::nodedb_0_7();
        let at = epoch(2026, 6, 13, 2, 0, 40);
        let mut f = JobForm::of(&listed());
        f.cron = "0 2 * * *".into();
        assert!(f.runs_this_minute(at, &n));
        assert!(!f.runs_this_minute(at + 60, &n));
        assert!(
            !f.runs_this_minute(at, &JobsCaps::all()),
            "the mock runs nothing"
        );
        f.cron = "@daily".into();
        assert!(!f.runs_this_minute(at, &n));
    }

    /// NodeDB accepted `BEGIN ...; END; -- nightly` live. The server's own
    /// block parser decides the shape, so Studio refuses no body it takes.
    #[test]
    fn nodedb_leaves_the_block_shape_to_the_server() {
        let n = JobsCaps::nodedb_0_7();
        let mut f = JobForm::blank("", "nodedb");
        f.name = "nightly".into();
        for body in [
            "BEGIN UPSERT INTO t (id) VALUES ('a'); END; -- nightly",
            "-- nightly\nBEGIN UPSERT INTO t (id) VALUES ('a'); END",
            "INSERT INTO t (id) VALUES ('a')",
        ] {
            f.sql = Some(body.into());
            assert!(f.issues(&[], None, &n).is_empty(), "{body}");
        }
        f.sql = Some("  ".into());
        assert_eq!(f.issues(&[], None, &n)[0].at, JobField::Sql);
    }

    /// A database with no jobs is a list the server returned: its clock is
    /// known. Only no read at all, or a failed one, leaves it unknown.
    #[test]
    fn an_empty_list_has_a_clock() {
        let at = std::time::Instant::now();
        let empty: Result<JobList, StudioError> = Ok(JobList {
            observed_at: 1_795_000_000,
            jobs: Vec::new(),
        });
        assert_eq!(
            ListClock::of(Some(&empty), at).map(|c| c.observed_at),
            Some(1_795_000_000)
        );
        assert_eq!(ListClock::of(None, at), None);
        assert_eq!(
            ListClock::of(Some(&Err(StudioError::NotConnected)), at),
            None
        );
    }
}
