//! `SHOW SCHEDULES` and `SHOW SCHEDULE HISTORY` as Studio's job models.
//!
//! NodeDB 0.7.0 lists a schedule's name, cron, scope, overlap flag, missed
//! policy, enabled flag, last status, next run and owner. It does not list
//! its SQL, time zone, timeout, retries or backoff: those are `None`. It
//! keeps no revision, so a job's revision is a fingerprint of what a cron
//! edit rests on (see `fingerprint`). History holds finished runs only,
//! newest 50, with no run id.

use std::hash::{DefaultHasher, Hash, Hasher};

use crate::models::jobs::{JobRun, OverlapPolicy, RunState, ScheduledJob};
use crate::services::decode::{Row, Table, decode_rows};
use crate::services::error::StudioError;
use crate::services::nodedb::jobs::write::listed_id;

/// A `true` or `false` cell. The server writes `bool::to_string()` and
/// nothing else, so any other text is an error.
fn flag(r: &Row<'_>, col: &str) -> Result<bool, StudioError> {
    match r.field(col)? {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(StudioError::MalformedRows {
            reason: format!("schedule column {col} holds `{other}`, not true or false"),
        }),
    }
}

/// A number that changes when what a cron edit rests on changes: the name,
/// cron, scope, overlap, missed policy, owner, and the target the server
/// guesses from the SQL, which a job recreated with other SQL can change.
/// The SQL itself is not listed, so a changed SQL is not caught. The
/// enabled flag is left out: a cron save does not touch it, and the user's
/// own Disable must not make their open edit stale. The last status and
/// next run change with every run, so they are left out too.
fn fingerprint(fields: &[&str]) -> u64 {
    let mut h = DefaultHasher::new();
    fields.hash(&mut h);
    h.finish()
}

/// The jobs `SHOW SCHEDULES` lists on `database`, sorted by name: the
/// server lists them in no fixed order. A job's id names its database.
pub(super) fn jobs(table: &Table, database: &str) -> Result<Vec<ScheduledJob>, StudioError> {
    let cols = [
        "name",
        "cron",
        "scope",
        "target",
        "overlap",
        "missed_policy",
        "enabled",
        "owner",
    ];
    let mut jobs = decode_rows(table, &cols, |r| {
        let name = r.field("name")?;
        let cron = r.field("cron")?;
        let enabled = flag(&r, "enabled")?;
        let allow = flag(&r, "overlap")?;
        let owner = r.field("owner")?;
        let revision = fingerprint(&[
            name,
            cron,
            r.field("scope")?,
            r.field("target")?,
            r.field("overlap")?,
            r.field("missed_policy")?,
            owner,
        ]);
        Ok(ScheduledJob {
            id: listed_id(database, name),
            name: name.to_string(),
            enabled,
            cron: cron.to_string(),
            timezone: None,
            source: None,
            sql: None,
            owner: owner.to_string(),
            timeout_secs: None,
            overlap: if allow {
                OverlapPolicy::Allow
            } else {
                OverlapPolicy::Skip
            },
            retries: None,
            backoff_secs: None,
            revision,
        })
    })?;
    jobs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(jobs)
}

/// `2026-11-21T16:06:00Z` as `2026-11-21 16:06:00`. Anything else is an
/// error: a run time Studio cannot read is never shown as another.
fn started(text: &str) -> Result<String, StudioError> {
    let b = text.as_bytes();
    let digits = |r: std::ops::Range<usize>| r.into_iter().all(|i| b[i].is_ascii_digit());
    let shaped = b.len() == 20
        && digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && digits(8..10)
        && b[10] == b'T'
        && digits(11..13)
        && b[13] == b':'
        && digits(14..16)
        && b[16] == b':'
        && digits(17..19)
        && b[19] == b'Z';
    if shaped {
        Ok(format!("{} {}", &text[..10], &text[11..19]))
    } else {
        Err(StudioError::MalformedRows {
            reason: format!("run start `{text}` is not a UTC time like 2026-11-21T16:06:00Z"),
        })
    }
}

/// The runs `SHOW SCHEDULE HISTORY` lists, newest first. A run has no id on
/// the server: its id is the job and start second, with `#2`, `#3` for
/// runs that started in the same second (catch-up runs do). NodeDB records
/// a failed run at the time it fails, with a duration of 0: its time is
/// when it failed, and its duration is `None`.
pub(super) fn runs(table: &Table, job: &str) -> Result<Vec<JobRun>, StudioError> {
    let cols = ["started_at", "duration_ms", "success", "error"];
    let mut rows = decode_rows(table, &cols, |r| {
        let ms = r.field("duration_ms")?;
        let duration = ms.parse::<u64>().map_err(|_| StudioError::MalformedRows {
            reason: format!("run duration `{ms}` is not a whole number of milliseconds"),
        })?;
        Ok((
            started(r.field("started_at")?)?,
            duration,
            flag(&r, "success")?,
            r.field("error")?.to_string(),
        ))
    })?;
    // Newest first, and a fixed order among runs of one second.
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.cmp(b)));
    let mut runs: Vec<JobRun> = Vec::with_capacity(rows.len());
    // Number repeats from the oldest, so a new run does not rename old ones.
    for (started, duration, success, error) in rows.into_iter().rev() {
        let same = runs.iter().filter(|r| r.started == started).count();
        let id = match same {
            0 => format!("{job}@{started}"),
            n => format!("{job}@{started}#{}", n + 1),
        };
        runs.push(JobRun {
            id,
            job: job.to_string(),
            started,
            state: if success {
                RunState::Success
            } else {
                RunState::Failed
            },
            duration_ms: success.then_some(duration),
            message: error,
        });
    }
    runs.reverse();
    Ok(runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(cols: &[&str], rows: &[&[&str]]) -> Table {
        Table {
            columns: cols.iter().map(|s| s.to_string()).collect(),
            rows: rows
                .iter()
                .map(|r| r.iter().map(|s| s.to_string()).collect())
                .collect(),
        }
    }

    const SCHEDULE_COLS: [&str; 10] = [
        "name",
        "cron",
        "scope",
        "target",
        "overlap",
        "missed_policy",
        "enabled",
        "last_status",
        "next_run",
        "owner",
    ];

    fn listed(rows: &[&[&str]]) -> Table {
        table(&SCHEDULE_COLS, rows)
    }

    #[test]
    fn a_listed_schedule_reports_only_what_the_server_lists() {
        let t = listed(&[
            &[
                "zeta",
                "0 3 * * *",
                "NORMAL",
                "log",
                "false",
                "SKIP",
                "true",
                "ok",
                "2026-11-22T03:00:00Z",
                "nodedb",
            ],
            &[
                "alpha",
                "* * * * *",
                "NORMAL",
                "*",
                "true",
                "SKIP",
                "false",
                "never",
                "disabled",
                "nodedb",
            ],
        ]);
        let jobs = jobs(&t, "default").expect("decodes");
        let names: Vec<_> = jobs.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(names, ["alpha", "zeta"], "sorted, not in server order");
        let z = &jobs[1];
        assert_eq!((z.id.as_str(), z.enabled), ("default/zeta", true));
        assert_eq!(z.overlap, OverlapPolicy::Skip);
        assert_eq!(jobs[0].overlap, OverlapPolicy::Allow);
        assert_eq!(
            (&z.timezone, &z.source, &z.sql),
            (&None, &None, &None),
            "not reported"
        );
        assert_eq!(
            (z.timeout_secs, z.retries, z.backoff_secs),
            (None, None, None)
        );
    }

    #[test]
    fn the_revision_follows_the_definition_not_the_runs() {
        let row = |cron: &str, target: &str, enabled: &str, last: &str, next: &str| {
            let t = listed(&[&[
                "j", cron, "NORMAL", target, "true", "SKIP", enabled, last, next, "nodedb",
            ]]);
            jobs(&t, "default").expect("decodes")[0].revision
        };
        let base = row("0 3 * * *", "log", "true", "never", "2026-11-22T03:00:00Z");
        assert_eq!(
            base,
            row("0 3 * * *", "log", "true", "ok", "2026-11-23T03:00:00Z"),
            "a run changes nothing"
        );
        assert_eq!(
            base,
            row("0 3 * * *", "log", "false", "never", "disabled"),
            "disabling is no edit: the user's own Disable must not stale an open edit"
        );
        assert_ne!(
            base,
            row("0 4 * * *", "log", "true", "never", "2026-11-22T03:00:00Z")
        );
        assert_ne!(
            base,
            row(
                "0 3 * * *",
                "audit",
                "true",
                "never",
                "2026-11-22T03:00:00Z"
            ),
            "a recreated job whose SQL targets another collection"
        );
    }

    /// The server writes `bool::to_string()` for both flags. Anything else
    /// is an error, never a guess.
    #[test]
    fn every_flag_the_server_writes_is_classified() {
        for (overlap, policy) in [
            ("true", OverlapPolicy::Allow),
            ("false", OverlapPolicy::Skip),
        ] {
            let t = listed(&[&[
                "j",
                "* * * * *",
                "NORMAL",
                "*",
                overlap,
                "SKIP",
                "true",
                "never",
                "-",
                "u",
            ]]);
            assert_eq!(jobs(&t, "default").expect("decodes")[0].overlap, policy);
        }
        for bad in ["t", "TRUE", "", "yes"] {
            let t = listed(&[&[
                "j",
                "* * * * *",
                "NORMAL",
                "*",
                "true",
                "SKIP",
                bad,
                "never",
                "-",
                "u",
            ]]);
            assert!(
                matches!(jobs(&t, "default"), Err(StudioError::MalformedRows { .. })),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_setting_fallback_is_an_error_not_an_empty_list() {
        let t = table(&["setting"], &[&[""]]);
        assert!(matches!(
            jobs(&t, "default"),
            Err(StudioError::UnexpectedColumns { .. })
        ));
        assert!(matches!(
            runs(&t, "j"),
            Err(StudioError::UnexpectedColumns { .. })
        ));
    }

    const HISTORY_COLS: [&str; 5] = ["schedule", "started_at", "duration_ms", "success", "error"];

    #[test]
    fn history_is_newest_first_with_unique_ids() {
        let t = table(
            &HISTORY_COLS,
            &[
                &["j", "2026-11-21T16:44:05Z", "122", "true", ""],
                &[
                    "j",
                    "2026-11-21T16:46:00Z",
                    "0",
                    "false",
                    "collection x not found",
                ],
                &["j", "2026-11-21T16:45:00Z", "7", "true", ""],
                &["j", "2026-11-21T16:45:00Z", "9", "true", ""],
            ],
        );
        let r = runs(&t, "j").expect("decodes");
        let rows: Vec<_> = r
            .iter()
            .map(|r| (r.id.as_str(), r.started.as_str(), r.state, r.duration_ms))
            .collect();
        assert_eq!(
            rows,
            [
                (
                    "j@2026-11-21 16:46:00",
                    "2026-11-21 16:46:00",
                    RunState::Failed,
                    None
                ),
                (
                    "j@2026-11-21 16:45:00#2",
                    "2026-11-21 16:45:00",
                    RunState::Success,
                    Some(7)
                ),
                (
                    "j@2026-11-21 16:45:00",
                    "2026-11-21 16:45:00",
                    RunState::Success,
                    Some(9)
                ),
                (
                    "j@2026-11-21 16:44:05",
                    "2026-11-21 16:44:05",
                    RunState::Success,
                    Some(122)
                ),
            ]
        );
        assert_eq!(r[0].message, "collection x not found");
    }

    #[test]
    fn a_run_the_server_shapes_oddly_is_an_error() {
        for (start, ms, success) in [
            ("2026-11-21 16:44:05", "1", "true"),
            ("2026-11-21T16:44:05", "1", "true"),
            ("2026-11-21T16:44:05Z", "-1", "true"),
            ("2026-11-21T16:44:05Z", "1.5", "true"),
            ("2026-11-21T16:44:05Z", "1", "ok"),
        ] {
            let t = table(&HISTORY_COLS, &[&["j", start, ms, success, ""]]);
            assert!(
                matches!(runs(&t, "j"), Err(StudioError::MalformedRows { .. })),
                "{start} {ms} {success}"
            );
        }
    }
}
