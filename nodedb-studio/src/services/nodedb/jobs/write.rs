//! The statements a job change sends, and what Studio says when the server
//! did not confirm one.
//!
//! A schedule statement goes out as text. The name passes the
//! identifier check, the cron passes the NodeDB dialect and goes in as a
//! string literal, and the SQL body is the user's own block after `AS`: the
//! parser reads everything after the header's `AS` as the body, so the body
//! never reaches the header.

use nodedb_types::error::ErrorDetails;

use crate::models::cron::normalized;
use crate::models::jobs::{JobForm, OverlapPolicy, ScheduledJob};
use crate::services::error::StudioError;
use crate::services::nodedb::sql::{ident, literal};
use crate::services::nodedb::workbench::sql::{comment_len, statements};
use crate::state::caps::jobs::JobsCaps;

/// `CREATE SCHEDULE` for `form`, checked against NodeDB 0.7.0's rules
/// first. The body's block shape is left to the server's parser, which
/// refuses a bad body before it stores anything. Returns the statement and
/// the cron it sends.
pub(super) fn create(form: &JobForm) -> Result<(String, String), StudioError> {
    if let Some(issue) = form
        .issues(&[], None, &JobsCaps::nodedb_0_7())
        .into_iter()
        .next()
    {
        return Err(StudioError::Refused {
            reason: issue.message,
        });
    }
    let allow = match form.overlap {
        OverlapPolicy::Skip => false,
        OverlapPolicy::Allow => true,
        OverlapPolicy::Queue => {
            return Err(StudioError::Unsupported {
                what: "the Queue overlap policy: NodeDB 0.7.0 either skips a run while one is running or runs both".to_string(),
            });
        }
    };
    let name = ident(form.name.trim(), "job")?;
    let cron = normalized(&form.cron);
    let sql = format!(
        "CREATE SCHEDULE {name} CRON {} WITH (ALLOW_OVERLAP = {allow}) AS {}",
        literal(&cron),
        form.sql.as_deref().unwrap_or_default().trim()
    );
    // The server splits a request at `;`, past the body's END, and runs
    // every piece: what follows the job would run now, outside it.
    if statements(&sql).iter().skip(1).any(|s| !only_comments(s)) {
        return Err(StudioError::Refused {
            reason: "The SQL holds a statement after the job's BEGIN ... END block, or a `;` outside one. NodeDB would run that statement at once, outside the job. Keep the whole SQL in one BEGIN ... END block: only comments may follow its END.".to_string(),
        });
    }
    Ok((sql, cron))
}

/// Whether `sql` holds nothing but whitespace and comments.
fn only_comments(sql: &str) -> bool {
    let b = sql.as_bytes();
    let mut at = 0;
    while at < b.len() {
        at += match (b[at].is_ascii_whitespace(), comment_len(&b[at..])) {
            (true, _) => 1,
            (false, 0) => return false,
            (false, n) => n,
        };
    }
    true
}

/// `ALTER SCHEDULE ... SET CRON` with the cron as sent.
pub(super) fn set_cron(name: &str, cron: &str) -> Result<String, StudioError> {
    Ok(format!(
        "ALTER SCHEDULE {} SET CRON {}",
        ident(name, "job")?,
        literal(cron)
    ))
}

/// `ALTER SCHEDULE ... ENABLE` or `DISABLE`.
pub(super) fn set_enabled(name: &str, enabled: bool) -> Result<String, StudioError> {
    let action = if enabled { "ENABLE" } else { "DISABLE" };
    Ok(format!("ALTER SCHEDULE {} {action}", ident(name, "job")?))
}

/// Whether `e` leaves a write's outcome unknown: the statement can have run
/// before the answer was lost. A server's refusal is a known outcome.
pub(in crate::services::nodedb) fn unanswered(e: &StudioError) -> bool {
    let (StudioError::Connection(n) | StudioError::Server(n)) = e else {
        return false;
    };
    matches!(
        n.details(),
        ErrorDetails::SyncConnectionFailed
            | ErrorDetails::NodeUnreachable
            | ErrorDetails::NotLeader { .. }
            | ErrorDetails::DeadlineExceeded
            | ErrorDetails::Dispatch { .. }
    )
}

/// The job `name` changed since the editor read it. NodeDB keeps no
/// revision, so this names what Studio compared instead of a number.
pub(super) fn stale(name: &str) -> StudioError {
    StudioError::Refused {
        reason: format!(
            "Job {name} changed since you opened it: its schedule, overlap, owner, scope, missed-run policy, or the collection the server names as its target. Nothing was saved. Reload it and make the edit again."
        ),
    }
}

/// How a job write ended. `sent` is the send's answer, `shown` the job the
/// list read after it shows with the change (`None`: not shown).
/// `lost_settles`: whether a list that shows the change settles a lost
/// answer. It does for an ALTER, whose end state is what the user asked
/// for whoever set it. It does not for a create: another session can have
/// made a job of that name meanwhile.
pub(super) fn settle(
    sent: Result<(), StudioError>,
    shown: Result<Option<ScheduledJob>, StudioError>,
    what: &str,
    lost_settles: bool,
) -> Result<ScheduledJob, StudioError> {
    match (sent, shown) {
        (Err(e), _) if !unanswered(&e) => Err(e),
        (Ok(()), Ok(Some(job))) => Ok(job),
        (Err(_), Ok(Some(job))) if lost_settles => Ok(job),
        (Ok(()), Ok(None)) => Err(not_applied(what)),
        (Ok(()), Err(e)) | (Err(e), _) => Err(outcome_unknown(what, &e)),
    }
}

/// The id of an object listed in `database`. Schedules and materialized
/// views are per database, so an id names both.
pub(in crate::services::nodedb) fn listed_id(database: &str, name: &str) -> String {
    format!("{database}/{name}")
}

/// The name in `id` when `id` was listed in `current`, the session's
/// database now. A list read on another database must not act on a
/// same-named object of this one.
pub(in crate::services::nodedb) fn listed_in<'a>(
    id: &'a str,
    current: &str,
) -> Result<&'a str, StudioError> {
    match id.rsplit_once('/') {
        Some((database, name)) if database == current => Ok(name),
        Some((database, _)) => Err(StudioError::Refused {
            reason: format!(
                "This list is from database {database}, the connection is now on {current}: refresh the list."
            ),
        }),
        None => Err(StudioError::Refused {
            reason: format!(
                "Studio cannot tell which database `{id}` was listed in: refresh the list."
            ),
        }),
    }
}

/// A job named `name` exists already.
pub(super) fn name_taken(name: &str) -> StudioError {
    StudioError::Refused {
        reason: format!("A job named {name} exists. Choose another name."),
    }
}

/// The server accepted `what` and the job list does not show it.
pub(super) fn not_applied(what: &str) -> StudioError {
    StudioError::Refused {
        reason: format!(
            "The server accepted {what}, but its job list does not show the change. Read the list again before you try again."
        ),
    }
}

/// Studio cannot tell whether `what` applied.
pub(super) fn outcome_unknown(what: &str, cause: &StudioError) -> StudioError {
    StudioError::Refused {
        reason: format!(
            "The outcome of {what} is unknown: {cause}. Read the job list before you try again."
        ),
    }
}

#[cfg(test)]
mod tests {
    use nodedb_client::NodeDbError;

    use super::*;

    fn form() -> JobForm {
        let mut f = JobForm::blank("", "nodedb");
        f.name = "nightly".into();
        f.cron = " 0  2 * * 1 ".into();
        f.sql = Some("BEGIN INSERT INTO t (id) VALUES ('it''s'); END".into());
        f
    }

    #[test]
    fn create_sends_the_name_the_normal_cron_the_overlap_and_the_block() {
        let (sql, cron) = create(&form()).expect("builds");
        assert_eq!(cron, "0 2 * * 1");
        assert_eq!(
            sql,
            "CREATE SCHEDULE nightly CRON '0 2 * * 1' WITH (ALLOW_OVERLAP = false) AS BEGIN INSERT INTO t (id) VALUES ('it''s'); END"
        );
        let mut f = form();
        f.overlap = OverlapPolicy::Allow;
        assert!(
            create(&f)
                .expect("builds")
                .0
                .contains("ALLOW_OVERLAP = true")
        );
    }

    #[test]
    fn create_refuses_what_nodedb_would_refuse_or_ignore() {
        let mut f = form();
        f.cron = "@daily".into();
        assert!(matches!(create(&f), Err(StudioError::Refused { .. })));
        let mut f = form();
        f.sql = Some("  ".into());
        assert!(matches!(create(&f), Err(StudioError::Refused { .. })));
        let mut f = form();
        f.name = "Bad-Name".into();
        assert!(matches!(create(&f), Err(StudioError::Refused { .. })));
        let mut f = form();
        f.overlap = OverlapPolicy::Queue;
        assert!(matches!(create(&f), Err(StudioError::Unsupported { .. })));
    }

    /// The server splits a request at `;` and runs each piece. Text after
    /// the body's END, or after a `;` in a body with no block, would run at
    /// once and outside the job. A trailing comment runs nothing.
    #[test]
    fn create_refuses_sql_that_would_run_outside_the_job() {
        for body in [
            "BEGIN UPSERT INTO t (id) VALUES ('a'); END; DELETE FROM orders WHERE id = 'x'",
            "BEGIN UPSERT INTO t (id) VALUES ('a'); END; -- note\nDELETE FROM orders",
            "UPSERT INTO t (id) VALUES ('a'); DELETE FROM orders",
            // The server reads END inside a dollar quote and splits after it.
            "BEGIN UPSERT INTO t (id) VALUES ('a'); END x $$ end $$; DELETE FROM orders",
        ] {
            let mut f = form();
            f.sql = Some(body.into());
            assert!(
                matches!(&create(&f), Err(StudioError::Refused { reason }) if reason.contains("outside the job")),
                "{body}"
            );
        }
        for body in [
            "BEGIN UPSERT INTO t (id) VALUES ('a'); END; -- nightly",
            "BEGIN UPSERT INTO t (id) VALUES ('a;b'); END; /* c */",
            "BEGIN IF 1 = 1 THEN UPSERT INTO t (id) VALUES ('a'); END IF; END",
        ] {
            let mut f = form();
            f.sql = Some(body.into());
            assert!(create(&f).is_ok(), "{body}");
        }
    }

    #[test]
    fn alter_statements_check_the_name() {
        assert_eq!(
            set_cron("nightly", "0 2 * * *").expect("builds"),
            "ALTER SCHEDULE nightly SET CRON '0 2 * * *'"
        );
        assert_eq!(
            set_enabled("nightly", false).expect("builds"),
            "ALTER SCHEDULE nightly DISABLE"
        );
        assert_eq!(
            set_enabled("nightly", true).expect("builds"),
            "ALTER SCHEDULE nightly ENABLE"
        );
        assert!(set_enabled("a; DROP SCHEDULE b", true).is_err());
        assert!(set_cron("a b", "* * * * *").is_err());
    }

    #[test]
    fn an_id_acts_only_in_the_database_it_was_listed_in() {
        assert_eq!(listed_id("default", "nightly"), "default/nightly");
        assert_eq!(
            listed_in("default/nightly", "default").ok(),
            Some("nightly")
        );
        let other = listed_in("default/nightly", "sales").expect_err("another database");
        assert!(matches!(other, StudioError::Refused { .. }));
        let text = other.to_string();
        assert!(
            text.contains("from database default") && text.contains("now on sales"),
            "{text}"
        );
        assert!(matches!(
            listed_in("nightly", "default"),
            Err(StudioError::Refused { .. })
        ));
    }

    /// NodeDB keeps no revision: the refusal names what Studio compared,
    /// never a number that reads as a server revision.
    #[test]
    fn a_stale_edit_names_what_changed_and_no_number() {
        let e = stale("nightly");
        assert!(matches!(e, StudioError::Refused { .. }), "{e:?}");
        let text = e.to_string();
        assert!(!text.chars().any(|c| c.is_ascii_digit()), "{text}");
        assert!(
            text.contains("nightly") && text.contains("Nothing was saved"),
            "{text}"
        );
    }

    #[test]
    fn only_a_lost_answer_leaves_the_outcome_unknown() {
        for lost in [
            NodeDbError::deadline_exceeded(),
            NodeDbError::sync_connection_failed("I/O: early eof"),
            NodeDbError::node_unreachable("gone"),
            NodeDbError::dispatch("channel closed"),
        ] {
            assert!(unanswered(&StudioError::from(lost.clone())), "{lost}");
        }
        for answered in [
            StudioError::from(NodeDbError::bad_request("invalid cron")),
            StudioError::from(NodeDbError::authorization_denied("schedule")),
            StudioError::NotConnected,
            StudioError::TransactionOpen,
        ] {
            assert!(!unanswered(&answered), "{answered}");
        }
    }

    fn job() -> ScheduledJob {
        ScheduledJob {
            id: "nightly".into(),
            name: "nightly".into(),
            enabled: true,
            cron: "0 2 * * 1".into(),
            timezone: None,
            source: None,
            sql: None,
            owner: "nodedb".into(),
            timeout_secs: None,
            overlap: OverlapPolicy::Skip,
            retries: None,
            backoff_secs: None,
            revision: 1,
        }
    }

    fn lost() -> StudioError {
        StudioError::from(NodeDbError::deadline_exceeded())
    }

    /// A create whose answer was lost proves nothing by a matching job in
    /// the list: another session can have made it. An ALTER's end state
    /// is what the user asked for, whoever set it.
    #[test]
    fn a_lost_create_is_never_reported_as_created() {
        let created = settle(Err(lost()), Ok(Some(job())), "job nightly", false);
        assert!(
            matches!(&created, Err(StudioError::Refused { reason }) if reason.contains("unknown")),
            "{created:?}"
        );
        assert!(settle(Err(lost()), Ok(Some(job())), "enabling nightly", true).is_ok());
    }

    #[test]
    fn a_write_settles_by_its_answer_and_the_list() {
        assert!(settle(Ok(()), Ok(Some(job())), "w", false).is_ok());
        assert!(matches!(
            settle(Ok(()), Ok(None), "w", true),
            Err(StudioError::Refused { reason }) if reason.contains("does not show")
        ));
        assert!(matches!(
            settle(Ok(()), Err(StudioError::NotConnected), "w", true),
            Err(StudioError::Refused { reason }) if reason.contains("unknown")
        ));
        assert!(matches!(
            settle(Err(lost()), Ok(None), "w", true),
            Err(StudioError::Refused { reason }) if reason.contains("unknown")
        ));
        let refused = StudioError::from(NodeDbError::bad_request("invalid cron"));
        assert!(matches!(
            settle(Err(refused), Ok(Some(job())), "w", true),
            Err(StudioError::Setup(_))
        ));
    }
}
