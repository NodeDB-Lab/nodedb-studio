//! Scheduled jobs against a NodeDB 0.6.2 server.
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

use async_trait::async_trait;

use crate::models::cron::normalized;
use crate::models::jobs::{JobForm, JobList, JobRun, LogLine, ScheduledJob};
use crate::services::error::StudioError;
use crate::services::job_data::JobData;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::admin::access;
use crate::services::nodedb::jobs::decode;
use crate::services::nodedb::jobs::write::{self, not_applied, outcome_unknown, unanswered};
use crate::services::nodedb::sql::ident;
use crate::state::caps::jobs::JobsCaps;

fn unavailable(what: &str) -> StudioError {
    StudioError::Unsupported {
        what: format!("NodeDB 0.6.2 {what}"),
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

impl NodeDbConnectionService {
    async fn listed_jobs(&self) -> Result<Vec<ScheduledJob>, StudioError> {
        decode::jobs(&self.table("SHOW SCHEDULES").await?)
    }

    /// Whether the session may change a job: no open transaction, and a
    /// superuser or tenant administrator. A job's SQL runs as a superuser.
    async fn may_change_jobs(&self) -> Result<(), StudioError> {
        self.outside_tx()?;
        let caller = access::session(&self.table("SHOW SESSION").await?)?;
        if caller.admin {
            Ok(())
        } else {
            Err(StudioError::Refused {
                reason: "Only a superuser or a tenant administrator can create or change a scheduled job: its SQL runs with superuser rights.".to_string(),
            })
        }
    }

    /// Send `sql`, then read the jobs back. `applied` says whether the
    /// listed job `name` shows the change. A lost answer is settled by the
    /// read: the change shows, or the outcome is unknown.
    async fn write_job(
        &self,
        sql: &str,
        name: &str,
        what: &str,
        applied: impl Fn(&ScheduledJob) -> bool,
    ) -> Result<ScheduledJob, StudioError> {
        let sent = self
            .client(None)?
            .query(sql)
            .await
            .map(drop)
            .map_err(StudioError::from);
        if let Err(e) = &sent
            && !unanswered(e)
        {
            return Err(e.clone());
        }
        let listed = self.listed_jobs().await;
        let shown = listed
            .as_ref()
            .ok()
            .and_then(|jobs| jobs.iter().find(|j| j.name == name && applied(j)))
            .cloned();
        match (shown, sent, listed) {
            (Some(job), _, _) => Ok(job),
            (None, Ok(()), Ok(_)) => Err(not_applied(what)),
            (None, Ok(()), Err(e)) | (None, Err(e), _) => Err(outcome_unknown(what, &e)),
        }
    }
}

#[async_trait(?Send)]
impl JobData for NodeDbConnectionService {
    async fn scheduled_jobs(&self) -> Result<JobList, StudioError> {
        Ok(JobList {
            observed_at: now(),
            jobs: self.listed_jobs().await?,
        })
    }

    async fn job_runs(&self, job: &str) -> Result<Vec<JobRun>, StudioError> {
        let name = ident(job, "job")?;
        let table = self.table(&format!("SHOW SCHEDULE HISTORY {name}")).await?;
        decode::runs(&table, name)
    }

    async fn job_log(&self, _run: &str) -> Result<Vec<LogLine>, StudioError> {
        Err(unavailable("keeps no log of a job run"))
    }

    async fn create_job(&self, form: &JobForm) -> Result<ScheduledJob, StudioError> {
        self.may_change_jobs().await?;
        let (sql, cron) = write::create(form)?;
        let name = form.name.trim();
        self.write_job(&sql, name, &format!("job {name}"), |j| {
            j.cron == cron && j.overlap == form.overlap && j.enabled
        })
        .await
    }

    async fn save_job(
        &self,
        id: &str,
        revision: u64,
        form: &JobForm,
    ) -> Result<ScheduledJob, StudioError> {
        self.may_change_jobs().await?;
        let name = ident(id, "job")?;
        let current = self
            .listed_jobs()
            .await?
            .into_iter()
            .find(|j| j.id == name)
            .ok_or_else(|| StudioError::UnknownObject {
                kind: "scheduled job",
                id: id.to_string(),
            })?;
        if current.revision != revision {
            return Err(StudioError::StaleRevision {
                object: format!("job `{name}`"),
                expected: revision,
                stored: current.revision,
            });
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
        let caps = JobsCaps::nodedb_0_6();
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
        self.write_job(&sql, name, &format!("the schedule of {name}"), |j| {
            j.cron == cron
        })
        .await
    }

    async fn set_job_enabled(&self, id: &str, enabled: bool) -> Result<ScheduledJob, StudioError> {
        self.may_change_jobs().await?;
        let name = ident(id, "job")?;
        let what = if enabled { "enabling" } else { "disabling" };
        self.write_job(
            &write::set_enabled(name, enabled)?,
            name,
            &format!("{what} {name}"),
            |j| j.enabled == enabled,
        )
        .await
    }

    async fn run_job_now(&self, _id: &str) -> Result<JobRun, StudioError> {
        Err(unavailable("cannot start a job outside its schedule"))
    }

    async fn cancel_job_run(&self, _run: &str) -> Result<JobRun, StudioError> {
        Err(unavailable("cannot cancel a job run"))
    }
}
