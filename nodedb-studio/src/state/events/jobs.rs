//! Scheduled jobs page state: the selection, the edit buffer, and the
//! review step.

use dioxus::prelude::*;

use crate::models::jobs::{JobForm, ScheduledJob};
use crate::services::error::StudioError;
use crate::state::connection::ActiveConnection;
use crate::state::events::feeds::Notice;

/// The connection and database a list was read on. Schedules and
/// materialized views are per database, so a list belongs to both.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Scope {
    pub connection: Option<String>,
    pub database: Option<String>,
}

impl Scope {
    /// `On database x: ` before a notice from another scope.
    fn prefix(&self) -> String {
        match &self.database {
            Some(db) => format!("On database {db}: "),
            None => String::new(),
        }
    }
}

/// The connection name and its current database, read reactively. A read
/// of per-database data depends on it, so a database switch reads again.
pub fn use_scope() -> Memo<Scope> {
    let conn = use_context::<Memo<Option<String>>>();
    let active = use_context::<Signal<Option<ActiveConnection>>>();
    use_memo(move || Scope {
        connection: conn(),
        database: active.read().as_ref().map(|c| c.current_database.clone()),
    })
}

/// What the editor holds: edits to one job, or a new job.
#[derive(Debug, Clone, PartialEq)]
pub enum Editing {
    /// Job `id`, read at `revision`.
    Job {
        id: String,
        revision: u64,
    },
    New,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JobEditor {
    pub target: Editing,
    pub form: JobForm,
    /// Review changes was pressed, so the form shows every issue.
    pub tried: bool,
    /// The review step is open.
    pub review: bool,
    pub busy: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct JobsUi {
    pub selected: Option<String>,
    pub filter: String,
    /// Edits in progress. `None` shows the stored job.
    pub editor: Option<JobEditor>,
    pub selected_run: Option<String>,
    /// The run log is open at full size.
    pub log_open: bool,
    /// A job the person asked to select while edits are unsaved. The editor
    /// asks to review, discard, or cancel first.
    pub switch_to: Option<String>,
    pub notice: Option<crate::state::events::feeds::Notice>,
    /// Bumps after a write, so reads run again.
    pub epoch: u32,
    /// The scope the state above belongs to.
    pub scope: Option<Scope>,
}

impl JobsUi {
    /// Enter `scope`. A change of connection or database clears what names
    /// a server object: the selection, the editor and its review, the run,
    /// the log and the notice. The filter stays.
    pub fn enter(&mut self, scope: &Scope) {
        // The first scope a state sees is its own: nothing was read before.
        if self.scope.is_none() {
            self.scope = Some(scope.clone());
            return;
        }
        if self.scope.as_ref() == Some(scope) {
            return;
        }
        *self = JobsUi {
            filter: std::mem::take(&mut self.filter),
            epoch: self.epoch,
            scope: Some(scope.clone()),
            ..JobsUi::default()
        };
    }

    /// Record how a create or save of the editor's job, started in
    /// `started_in`, ended. Either way the list is read again: a change
    /// whose answer was lost can have applied. When the scope changed
    /// meanwhile, only the notice says it, named by its database.
    pub fn saved(
        &mut self,
        started_in: &Option<Scope>,
        target: &Editing,
        result: Result<ScheduledJob, StudioError>,
    ) {
        self.epoch += 1;
        if self.scope != *started_in {
            let prefix = started_in.as_ref().map(Scope::prefix).unwrap_or_default();
            self.notice = Some(match result {
                Ok(job) => Notice::ok(format!("{prefix}saved {}.", job.name)),
                Err(e) => Notice::err(format!("{prefix}{e}")),
            });
            return;
        }
        match result {
            Ok(job) => {
                self.notice = Some(Notice::ok(match target {
                    Editing::New => format!("Created job {} ({}).", job.name, job.id),
                    Editing::Job { .. } => format!("Saved {}.", job.name),
                }));
                self.selected = Some(job.id);
                self.editor = None;
                self.selected_run = None;
            }
            Err(e) => {
                if let Some(ed) = self.editor.as_mut() {
                    ed.busy = false;
                    ed.error = Some(e.to_string());
                }
            }
        }
    }

    /// Record how an enable or disable started in `started_in` ended.
    /// Either way the list is read again, so the job shows the state the
    /// server holds.
    pub fn enabled_set(
        &mut self,
        started_in: &Option<Scope>,
        enabled: bool,
        result: Result<ScheduledJob, StudioError>,
    ) {
        let prefix = match self.scope != *started_in {
            true => started_in.as_ref().map(Scope::prefix).unwrap_or_default(),
            false => String::new(),
        };
        self.notice = Some(match result {
            Ok(job) if enabled => Notice::ok(format!(
                "{prefix}Enabled {}. It runs on its schedule again.",
                job.name
            )),
            Ok(job) => Notice::ok(format!("{prefix}Disabled {}. Its history stays.", job.name)),
            Err(e) => Notice::err(format!("{prefix}{e}")),
        });
        self.epoch += 1;
    }

    /// Whether the editor holds edits `stored` does not: a new job, or a form
    /// that differs from the job it edits.
    pub fn dirty(&self, stored: Option<&crate::models::jobs::ScheduledJob>) -> bool {
        match (&self.editor, stored) {
            (Some(e), _) if e.target == Editing::New => true,
            (Some(e), Some(job)) => e.form != JobForm::of(job),
            (Some(_), None) | (None, _) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> crate::models::jobs::ScheduledJob {
        crate::data::mock::seeded_jobs().jobs.remove(0)
    }

    fn editing(form: JobForm) -> JobsUi {
        let j = job();
        JobsUi {
            editor: Some(JobEditor {
                target: Editing::Job {
                    id: j.id,
                    revision: j.revision,
                },
                form,
                tried: false,
                review: false,
                busy: false,
                error: None,
            }),
            ..JobsUi::default()
        }
    }

    #[test]
    fn an_untouched_editor_is_not_dirty() {
        let j = job();
        assert!(!editing(JobForm::of(&j)).dirty(Some(&j)));
        assert!(!JobsUi::default().dirty(Some(&j)));
    }

    #[test]
    fn an_edit_makes_the_editor_dirty_and_undoing_it_does_not() {
        let j = job();
        let mut f = JobForm::of(&j);
        f.cron = "30 2 * * *".into();
        assert!(editing(f.clone()).dirty(Some(&j)));
        f.cron = j.cron.clone();
        assert!(!editing(f).dirty(Some(&j)));
    }

    #[test]
    fn a_new_job_is_always_dirty() {
        let mut ui = editing(JobForm::blank("analytics.sales", "rollup_service"));
        if let Some(e) = ui.editor.as_mut() {
            e.target = Editing::New;
        }
        assert!(ui.dirty(None));
    }

    /// A failed write can have applied (a lost answer) or left the list
    /// stale: the list is read again after every outcome.
    #[test]
    fn a_failed_save_or_enable_reads_the_list_again() {
        let lost = || StudioError::Refused {
            reason: "The outcome of the schedule of j is unknown".into(),
        };
        let mut ui = editing(JobForm::of(&job()));
        let target = ui
            .editor
            .as_ref()
            .map(|e| e.target.clone())
            .expect("an edit");
        ui.saved(&None, &target, Err(lost()));
        assert_eq!(ui.epoch, 1);
        assert!(
            ui.editor
                .as_ref()
                .is_some_and(|e| e.error.is_some() && !e.busy)
        );
        ui.enabled_set(&None, false, Err(lost()));
        assert_eq!(ui.epoch, 2);
        assert!(ui.notice.as_ref().is_some_and(|n| n.error));
        ui.saved(&None, &target, Ok(job()));
        assert_eq!(ui.epoch, 3);
        assert!(ui.editor.is_none());
    }

    fn scope(db: &str) -> Scope {
        Scope {
            connection: Some("probe".into()),
            database: Some(db.into()),
        }
    }

    /// A list read on one database names objects of that database only. A
    /// switch clears every reference to them, and keeps the filter.
    #[test]
    fn a_database_switch_clears_what_names_its_objects() {
        let mut ui = editing(JobForm::of(&job()));
        ui.enter(&scope("default"));
        ui.selected = Some("default/nightly".into());
        ui.selected_run = Some("default/nightly@2026-11-21 16:44:05".into());
        ui.filter = "night".into();
        ui.notice = Some(Notice::ok("Saved nightly."));
        ui.enter(&scope("default"));
        assert!(ui.editor.is_some(), "the same scope keeps everything");
        ui.enter(&scope("sales"));
        assert_eq!(
            (&ui.selected, &ui.selected_run, &ui.notice),
            (&None, &None, &None)
        );
        assert!(ui.editor.is_none(), "no edit of another database's job");
        assert_eq!(ui.filter, "night");
        assert_eq!(ui.scope, Some(scope("sales")));
    }

    /// A save that finished after a switch must not select or close
    /// anything in the new scope: it reports where it happened.
    #[test]
    fn a_write_that_ends_after_a_switch_only_reports() {
        let mut ui = editing(JobForm::of(&job()));
        ui.enter(&scope("sales"));
        let target = ui
            .editor
            .as_ref()
            .map(|e| e.target.clone())
            .expect("an edit");
        ui.saved(&Some(scope("default")), &target, Ok(job()));
        assert!(ui.editor.is_some(), "the open editor is not closed");
        assert_eq!(ui.selected, None);
        let text = ui
            .notice
            .as_ref()
            .map(|n| n.text.clone())
            .unwrap_or_default();
        assert!(text.starts_with("On database default: "), "{text}");
    }
}
