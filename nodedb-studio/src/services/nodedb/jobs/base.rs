//! Scheduled jobs against a NodeDB 0.7.0 server.
//!
//! Wired: the list, run history, create, a schedule change, and enable or
//! disable. NodeDB has no run log, run now, or cancel: those return
//! `Unsupported`, and `JobsCaps` hides them. A stored job's SQL cannot be
//! read back, so an edit changes its schedule only.
//!
//! Every change is refused while a Query transaction is open: it would run
//! outside it, and `ALTER SCHEDULE` is not undone by a ROLLBACK. Every
//! change needs a superuser or tenant administrator: the server checks this
//! for CREATE but not for ALTER, so Studio checks it for both. After a
//! change, Studio reads the job list back and reports a change the list
//! does not show.

use std::rc::Rc;

use async_trait::async_trait;

use crate::models::cron::normalized;
use crate::models::jobs::{JobForm, JobList, JobRun, LogLine, ScheduledJob};
use crate::services::error::StudioError;
use crate::services::job_data::JobData;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::admin::access;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::explorer::records::table;
use crate::services::nodedb::jobs::decode;
use crate::services::nodedb::jobs::write::{self, listed_in, unanswered};
use crate::services::nodedb::sql::ident;
use crate::state::caps::jobs::JobsCaps;

fn unavailable(what: &str) -> StudioError {
    StudioError::Unsupported {
        what: format!("NodeDB 0.7.2 {what}"),
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

impl NodeDbConnectionService {
    /// The session's database now, and its client. One operation runs on
    /// this client from start to end.
    pub(in crate::services::nodedb) fn here(
        &self,
    ) -> Result<(Rc<NativeClient>, String), StudioError> {
        let database = self
            .session
            .borrow()
            .as_ref()
            .ok_or(StudioError::NotConnected)?
            .database
            .clone();
        Ok((self.client(Some(&database))?, database))
    }
}

async fn listed_jobs(c: &NativeClient, database: &str) -> Result<Vec<ScheduledJob>, StudioError> {
    decode::jobs(&table(c, "SHOW SCHEDULES").await?, database)
}

/// Whether the session may change a job: a superuser or tenant
/// administrator. A job's SQL runs as a superuser.
async fn may_change_jobs(c: &NativeClient) -> Result<(), StudioError> {
    let caller = access::session(&table(c, "SHOW SESSION").await?)?;
    if caller.admin {
        Ok(())
    } else {
        Err(StudioError::Refused {
            reason: "Only a superuser or a tenant administrator can create or change a scheduled job: its SQL runs with superuser rights.".to_string(),
        })
    }
}

/// Send `sql` on `c`, then read the jobs of `database` back. `applied`
/// says whether the listed job `name` shows the change. `lost_settles`:
/// whether a list that shows the change settles a lost answer (see
/// `write::settle`).
async fn write_job(
    c: &NativeClient,
    database: &str,
    sql: &str,
    name: &str,
    what: &str,
    lost_settles: bool,
    applied: impl Fn(&ScheduledJob) -> bool,
) -> Result<ScheduledJob, StudioError> {
    let sent = c.query(sql).await.map(drop).map_err(StudioError::from);
    if let Err(e) = &sent
        && !unanswered(e)
    {
        return Err(e.clone());
    }
    let shown = listed_jobs(c, database)
        .await
        .map(|jobs| jobs.into_iter().find(|j| j.name == name && applied(j)));
    write::settle(sent, shown, what, lost_settles)
}

#[async_trait(?Send)]
impl JobData for NodeDbConnectionService {
    async fn scheduled_jobs(&self) -> Result<JobList, StudioError> {
        let (c, database) = self.here()?;
        Ok(JobList {
            observed_at: now(),
            jobs: listed_jobs(&c, &database).await?,
        })
    }

    async fn job_runs(&self, job: &str) -> Result<Vec<JobRun>, StudioError> {
        let (c, database) = self.here()?;
        let name = ident(listed_in(job, &database)?, "job")?;
        let table = table(&c, &format!("SHOW SCHEDULE HISTORY {name}")).await?;
        decode::runs(&table, job)
    }

    async fn job_log(&self, _run: &str) -> Result<Vec<LogLine>, StudioError> {
        Err(unavailable("keeps no log of a job run"))
    }

    /// Every change holds the write guard from start to end: no BEGIN, no
    /// connect and no database switch runs meanwhile. It is refused while a
    /// Query transaction is open, and ends at the answer limit.
    async fn create_job(&self, form: &JobForm) -> Result<ScheduledJob, StudioError> {
        let _write = self.outside_tx()?;
        let (c, database) = self.here()?;
        self.limited(async {
            may_change_jobs(&c).await?;
            let (sql, cron) = write::create(form)?;
            let name = form.name.trim();
            // A free name before the send: after a lost answer a job of this
            // name in the list is no proof Studio made it.
            if listed_jobs(&c, &database)
                .await?
                .iter()
                .any(|j| j.name == name)
            {
                return Err(write::name_taken(name));
            }
            write_job(
                &c,
                &database,
                &sql,
                name,
                &format!("job {name}"),
                false,
                |j| j.cron == cron && j.overlap == form.overlap && j.enabled,
            )
            .await
        })
        .await
    }

    async fn save_job(
        &self,
        id: &str,
        revision: u64,
        form: &JobForm,
    ) -> Result<ScheduledJob, StudioError> {
        let _write = self.outside_tx()?;
        let (c, database) = self.here()?;
        let name = ident(listed_in(id, &database)?, "job")?;
        self.limited(async {
            may_change_jobs(&c).await?;
            let current = listed_jobs(&c, &database)
                .await?
                .into_iter()
                .find(|j| j.id == id)
                .ok_or_else(|| StudioError::UnknownObject {
                    kind: "scheduled job",
                    id: id.to_string(),
                })?;
            if current.revision != revision {
                return Err(write::stale(name));
            }
            let fixed: Vec<&str> = form
                .changes_from(&current)
                .into_iter()
                .map(|(label, _, _)| label)
                .filter(|label| *label != "Schedule")
                .collect();
            if !fixed.is_empty() {
                return Err(unavailable(&format!(
                    "changes only a job's schedule and whether it runs, not: {}",
                    fixed.join(", ")
                )));
            }
            let caps = JobsCaps::nodedb_0_7();
            if let Some(issue) = form.issues(&[], Some(name), &caps).into_iter().next() {
                return Err(StudioError::Refused {
                    reason: issue.message,
                });
            }
            let cron = normalized(&form.cron);
            if cron == current.cron {
                return Ok(current);
            }
            let sql = write::set_cron(name, &cron)?;
            let what = format!("the schedule of {name}");
            write_job(&c, &database, &sql, name, &what, true, |j| j.cron == cron).await
        })
        .await
    }

    async fn set_job_enabled(&self, id: &str, enabled: bool) -> Result<ScheduledJob, StudioError> {
        let _write = self.outside_tx()?;
        let (c, database) = self.here()?;
        let name = ident(listed_in(id, &database)?, "job")?;
        let what = if enabled { "enabling" } else { "disabling" };
        self.limited(async {
            may_change_jobs(&c).await?;
            let sql = write::set_enabled(name, enabled)?;
            let what = format!("{what} {name}");
            write_job(&c, &database, &sql, name, &what, true, |j| {
                j.enabled == enabled
            })
            .await
        })
        .await
    }

    async fn run_job_now(&self, _id: &str) -> Result<JobRun, StudioError> {
        Err(unavailable("cannot start a job outside its schedule"))
    }

    async fn cancel_job_run(&self, _run: &str) -> Result<JobRun, StudioError> {
        Err(unavailable("cannot cancel a job run"))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::models::cron::{CronDialect, NODEDB_CRON_CASES, Schedule};
    use crate::models::format::date_second;
    use crate::models::jobs::{OverlapPolicy, RunState};
    use crate::models::workbench::TxAccess;
    use crate::models::zone::Zone;
    use crate::services::decode::decode_rows;
    use crate::services::nodedb::service::{live, live_as};
    use crate::services::nodedb::sql::literal;
    use crate::services::workbench_data::WorkbenchData;

    #[tokio::test]
    async fn what_nodedb_cannot_do_is_unsupported_without_a_session() {
        let svc = NodeDbConnectionService::default();
        assert!(matches!(
            svc.job_log("j@2026-11-21 16:44:05").await,
            Err(StudioError::Unsupported { .. })
        ));
        assert!(matches!(
            svc.run_job_now("j").await,
            Err(StudioError::Unsupported { .. })
        ));
        assert!(matches!(
            svc.cancel_job_run("j@2026-11-21 16:44:05").await,
            Err(StudioError::Unsupported { .. })
        ));
        assert!(matches!(
            svc.scheduled_jobs().await,
            Err(StudioError::NotConnected)
        ));
    }

    /// The id of `name` listed on the default database.
    fn id(name: &str) -> String {
        format!("default/{name}")
    }

    async fn run(svc: &NodeDbConnectionService, sql: &str) -> Result<(), StudioError> {
        Ok(svc.client(None)?.query(sql).await.map(drop)?)
    }

    async fn listed(svc: &NodeDbConnectionService, name: &str) -> Option<ScheduledJob> {
        svc.scheduled_jobs()
            .await
            .expect("lists")
            .jobs
            .into_iter()
            .find(|j| j.name == name)
    }

    /// A disabled schedule whose cron the tests change. It never runs.
    async fn seed_disabled(svc: &NodeDbConnectionService, name: &str) {
        let _ = run(svc, "CREATE COLLECTION jb7_log").await;
        let _ = run(
            svc,
            &format!("CREATE SCHEDULE {name} CRON '0 3 * * *' AS BEGIN UPSERT INTO jb7_log (id, n) VALUES ('{name}', 1); END"),
        )
        .await;
        run(svc, &format!("ALTER SCHEDULE {name} DISABLE"))
            .await
            .expect("disables");
    }

    /// Every form in `NODEDB_CRON_CASES` goes to the server through ALTER
    /// SCHEDULE SET CRON, which parses a cron as CREATE SCHEDULE does. The
    /// server and Studio's NodeDB dialect must give the same verdict, and
    /// the server's next run must be Studio's.
    #[tokio::test]
    #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
    async fn live_jobs_cron_dialect_matches_the_server() {
        let svc = live().await;
        let name = "jb7_cron";
        seed_disabled(&svc, name).await;
        let mut disagree = Vec::new();
        for (expr, accepted) in NODEDB_CRON_CASES {
            let server = run(
                &svc,
                &format!("ALTER SCHEDULE {name} SET CRON {}", literal(expr)),
            )
            .await
            .is_ok();
            let studio = Schedule::parse(expr, CronDialect::NodeDb).is_ok();
            if server != *accepted || studio != server {
                disagree.push(format!(
                    "`{expr}`: server {server}, Studio {studio}, table {accepted}"
                ));
            }
        }
        // Next run: the 15th that is a Monday, never fires before 2027.
        run(
            &svc,
            &format!("ALTER SCHEDULE {name} SET CRON '0 0 15 * 1'"),
        )
        .await
        .expect("sets");
        run(&svc, &format!("ALTER SCHEDULE {name} ENABLE"))
            .await
            .expect("enables");
        let shown = svc.table("SHOW SCHEDULES").await.expect("lists");
        run(&svc, &format!("ALTER SCHEDULE {name} DISABLE"))
            .await
            .expect("disables");
        assert!(disagree.is_empty(), "{disagree:#?}");
        // No column holds the job's SQL, its time zone or a revision.
        assert_eq!(
            shown.columns,
            [
                "name",
                "cron",
                "scope",
                "target",
                "overlap",
                "missed_policy",
                "enabled",
                "last_status",
                "next_run",
                "owner"
            ]
        );
        let next = decode_rows(&shown, &["name", "next_run"], |r| {
            Ok((
                r.field("name")?.to_string(),
                r.field("next_run")?.to_string(),
            ))
        })
        .expect("decodes")
        .into_iter()
        .find(|(n, _)| n == name)
        .map(|(_, next)| next);
        let first = |dialect| {
            Schedule::parse("0 0 15 * 1", dialect)
                .expect("parses")
                .next_runs(now(), Zone::Utc, 1)
                .first()
                .map(|t| format!("{}Z", date_second(*t, 0).replace(' ', "T")))
        };
        assert_eq!(
            next,
            first(CronDialect::NodeDb),
            "the server's next run is Studio's"
        );
        // Vixie, the mock's dialect, reads the text as the 15th or any
        // Monday: an earlier run.
        assert!(first(CronDialect::Vixie) < next);
    }

    #[tokio::test]
    #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
    async fn live_jobs_create_change_and_read_back() {
        let svc = live().await;
        let name = "jb7_made";
        let _ = run(&svc, &format!("DROP SCHEDULE IF EXISTS {name}")).await;
        let _ = run(&svc, "CREATE COLLECTION jb7_log").await;
        let mut form = JobForm::blank("", "nodedb");
        form.name = name.into();
        // Feb 30th never comes, so the job never runs.
        form.cron = "0  0 30 2 *".into();
        form.overlap = OverlapPolicy::Skip;
        form.sql = Some("BEGIN\n  UPSERT INTO jb7_log (id, n) VALUES ('made', 1);\nEND".into());
        // A body that is no block reaches the server's parser, which
        // refuses it before anything is stored.
        let mut bare = form.clone();
        bare.sql = Some("UPSERT INTO jb7_log (id, n) VALUES ('made', 1)".into());
        let refused = svc.create_job(&bare).await;
        assert!(
            matches!(&refused, Err(StudioError::Setup(e)) if e.to_string().contains("expected Begin")),
            "{refused:?}"
        );
        assert!(listed(&svc, name).await.is_none(), "nothing was created");
        let made = svc.create_job(&form).await.expect("creates");
        assert_eq!(
            (
                made.cron.as_str(),
                made.overlap,
                made.enabled,
                made.sql.as_deref()
            ),
            ("0 0 30 2 *", OverlapPolicy::Skip, true, None),
            "the cron as sent, and the SQL not reported"
        );
        let again = svc.create_job(&form).await;
        assert!(
            matches!(&again, Err(StudioError::Refused { reason }) if reason.contains("exists")),
            "the name is checked before the send: {again:?}"
        );

        let job = listed(&svc, name).await.expect("listed");
        let mut edit = JobForm::of(&job);
        edit.cron = "0 0 31 2 *".into();
        let saved = svc
            .save_job(&job.id, job.revision, &edit)
            .await
            .expect("saves");
        assert_eq!(saved.cron, "0 0 31 2 *");
        assert_ne!(saved.revision, job.revision);
        let stale = svc.save_job(&job.id, job.revision, &edit).await;
        assert!(
            matches!(&stale, Err(StudioError::Refused { reason })
                if !reason.replace(name, "").chars().any(|c| c.is_ascii_digit())),
            "a stale edit names no revision number: {stale:?}"
        );
        let mut other = JobForm::of(&saved);
        other.overlap = OverlapPolicy::Allow;
        assert!(matches!(
            svc.save_job(&saved.id, saved.revision, &other).await,
            Err(StudioError::Unsupported { .. })
        ));
        let mut bad = JobForm::of(&saved);
        bad.cron = "@daily".into();
        assert!(matches!(
            svc.save_job(&saved.id, saved.revision, &bad).await,
            Err(StudioError::Refused { .. })
        ));
        assert_eq!(listed(&svc, name).await.expect("listed").cron, "0 0 31 2 *");

        // The user's own Disable leaves an open edit saveable.
        let off = svc
            .set_job_enabled(&id(name), false)
            .await
            .expect("disables");
        assert!(!off.enabled);
        let mut after = JobForm::of(&saved);
        after.cron = "0 0 30 2 *".into();
        let resaved = svc
            .save_job(&saved.id, saved.revision, &after)
            .await
            .expect("the open edit still saves");
        assert_eq!(resaved.cron, "0 0 30 2 *");
        assert!(!listed(&svc, name).await.expect("listed").enabled);
        assert!(
            svc.set_job_enabled(&id(name), true)
                .await
                .expect("enables")
                .enabled
        );
        assert!(matches!(
            svc.set_job_enabled(&id("jb7_nosuch"), true).await,
            Err(StudioError::NotFound(_))
        ));
        run(&svc, &format!("DROP SCHEDULE {name}"))
            .await
            .expect("drops");
    }

    /// The server lets a readonly user and a transaction's ROLLBACK leave an
    /// ALTER SCHEDULE in place. Studio refuses both before sending it.
    #[tokio::test]
    #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
    async fn live_jobs_changes_are_refused_to_a_reader_and_inside_a_transaction() {
        let admin = live().await;
        let name = "jb7_guard";
        seed_disabled(&admin, name).await;
        let _ = run(
            &admin,
            "CREATE USER jb7_ro WITH PASSWORD 'jro12345' ROLE readonly",
        )
        .await;
        let (ro, _) = live_as("jb7_ro", "jro12345").await;
        assert!(matches!(
            ro.set_job_enabled(&id(name), true).await,
            Err(StudioError::Refused { .. })
        ));
        assert!(
            !listed(&ro, name).await.expect("listed").enabled,
            "nothing reached the server"
        );
        // Why Studio checks: under the default `ddl_authorization = open`
        // the server runs a reader's ALTER SCHEDULE.
        let raw = run(&ro, &format!("ALTER SCHEDULE {name} ENABLE")).await;
        run(&admin, &format!("ALTER SCHEDULE {name} DISABLE"))
            .await
            .expect("disables");
        assert!(raw.is_ok(), "the server now checks ALTER SCHEDULE: {raw:?}");

        admin
            .begin_transaction(TxAccess::ReadWrite)
            .await
            .expect("begins");
        let inside = admin.set_job_enabled(&id(name), true).await;
        admin.rollback_transaction().await.expect("rolls back");
        assert!(
            matches!(inside, Err(StudioError::TransactionOpen)),
            "{inside:?}"
        );
        assert!(!listed(&admin, name).await.expect("listed").enabled);
    }

    /// A job change and a view refresh hold the write guard until they
    /// end, so no BEGIN, connect or database switch runs meanwhile. With no
    /// answer they end at their limit and let go of it.
    #[tokio::test]
    async fn a_job_change_and_a_refresh_hold_the_write_guard() {
        use std::task::Poll;

        use crate::services::matview_data::MatViewData;
        let (_server, svc) = crate::services::nodedb::service::silent();
        let enable = svc.set_job_enabled("default/nightly", true);
        let refresh = svc.refresh_view("default/totals");
        for change in [
            Box::pin(async { enable.await.map(drop) })
                as std::pin::Pin<Box<dyn Future<Output = Result<(), StudioError>>>>,
            Box::pin(async { refresh.await.map(drop) }),
        ] {
            let mut change = change;
            let first = std::future::poll_fn(|cx| Poll::Ready(change.as_mut().poll(cx))).await;
            assert!(first.is_pending());
            assert_eq!(svc.writes.get(), 1);
            let answer = change.await;
            assert!(
                matches!(&answer, Err(e) if e.to_string().contains("can have run")),
                "{answer:?}"
            );
            assert_eq!(svc.writes.get(), 0);
        }
    }

    /// Schedules and views are per database. A list read on one database
    /// must not act on a same-named object of the database the connection
    /// switched to.
    #[tokio::test]
    #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
    async fn live_jobs_an_action_on_another_databases_list_is_refused() {
        use crate::services::connection_service::ConnectionService;
        use crate::services::matview_data::MatViewData;
        let svc = live().await;
        let name = "jb7_twin";
        let _ = run(&svc, "CREATE DATABASE jb7_db2").await;
        seed_disabled(&svc, name).await;
        let _ = run(&svc, "CREATE COLLECTION jb7_src").await;
        let _ = run(
            &svc,
            "CREATE MATERIALIZED VIEW jb7_mv ON jb7_src AS SELECT id, n FROM jb7_src",
        )
        .await;
        let job = listed(&svc, name).await.expect("listed in default");
        // A job created only in default.
        seed_disabled(&svc, "jb7_solo").await;
        listed(&svc, "jb7_solo").await.expect("listed in default");
        let view = svc
            .materialized_views()
            .await
            .expect("views")
            .into_iter()
            .find(|v| v.name == "jb7_mv")
            .expect("a view in default");
        svc.select_database("jb7_db2").await.expect("switches");
        // The other database lists neither default's job nor its view.
        assert!(
            listed(&svc, "jb7_solo").await.is_none(),
            "schedules are per database"
        );
        let _ = run(&svc, &format!("DROP SCHEDULE IF EXISTS {name}")).await;
        let views = svc.materialized_views().await.expect("views");
        assert!(
            views.iter().all(|v| v.name != "jb7_mv"),
            "views are per database"
        );
        seed_disabled(&svc, name).await;
        let acted = svc.set_job_enabled(&job.id, true).await;
        let refreshed = svc.refresh_view(&view.id).await;
        let twin = listed(&svc, name).await.expect("listed in db2");
        if twin.enabled {
            run(&svc, &format!("ALTER SCHEDULE {name} DISABLE"))
                .await
                .expect("disables");
        }
        svc.select_database("default").await.expect("switches back");
        for outcome in [acted.map(drop), refreshed.map(drop)] {
            assert!(
                matches!(&outcome, Err(StudioError::Refused { reason })
                    if reason.contains("default") && reason.contains("jb7_db2")),
                "{outcome:?}"
            );
        }
        assert!(!twin.enabled, "the other database's job is unchanged");
    }

    /// Runs come back newest first, finished only, with their errors. A
    /// schedule with no run yet is enabled until it has one, then disabled.
    #[tokio::test]
    #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
    async fn live_jobs_history_lists_finished_runs() {
        let svc = live().await;
        let _ = run(&svc, "CREATE COLLECTION jb7_log").await;
        let jobs = [
            (
                "jb7_ok",
                "UPSERT INTO jb7_log (id, n) VALUES ('tick', 1)",
                RunState::Success,
            ),
            (
                "jb7_fail",
                "INSERT INTO jb7_nosuch (id) VALUES ('t')",
                RunState::Failed,
            ),
        ];
        for (name, body, want) in jobs {
            let _ = run(
                &svc,
                &format!("CREATE SCHEDULE {name} CRON '* * * * *' AS BEGIN {body}; END"),
            )
            .await;
            let mut runs = svc.job_runs(&id(name)).await.expect("history");
            if runs.is_empty() {
                run(&svc, &format!("ALTER SCHEDULE {name} ENABLE"))
                    .await
                    .expect("enables");
                for _ in 0..16 {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    runs = svc.job_runs(&id(name)).await.expect("history");
                    if !runs.is_empty() {
                        break;
                    }
                }
            }
            run(&svc, &format!("ALTER SCHEDULE {name} DISABLE"))
                .await
                .expect("disables");
            let first = runs.first().expect("a finished run within 80 s");
            assert_eq!(first.state, want, "{first:?}");
            // NodeDB records no duration for a failed run.
            assert_eq!(first.duration_ms.is_some(), want == RunState::Success);
            assert!(first.id.starts_with(&format!("default/{name}@")));
            if want == RunState::Failed {
                assert!(first.message.contains("not found"), "{}", first.message);
            }
            let mut ids: Vec<_> = runs.iter().map(|r| r.id.as_str()).collect();
            let n = ids.len();
            ids.sort_unstable();
            ids.dedup();
            assert_eq!(ids.len(), n, "unique run ids");
            assert!(runs.windows(2).all(|w| w[0].started >= w[1].started));
        }
        assert!(matches!(
            svc.job_runs(&id("jb7_nosuch")).await,
            Err(StudioError::NotFound(_))
        ));
    }
}
