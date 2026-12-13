//! Scheduled jobs page state: the selection, the edit buffer, and the
//! review step.

use crate::models::jobs::{JobForm, ScheduledJob};
use crate::services::error::StudioError;
use crate::state::events::feeds::Notice;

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
    /// The job whose Enable waits for the person to confirm it.
    pub confirm_enable: Option<String>,
    /// Bumps after a write, so reads run again.
    pub epoch: u32,
}

impl JobsUi {
    /// Record how a create or save of the editor's job ended. Either way the
    /// list is read again: a change whose answer was lost can have applied.
    pub fn saved(&mut self, target: &Editing, result: Result<ScheduledJob, StudioError>) {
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
        self.epoch += 1;
    }

    /// Record how an enable or disable ended. Either way the list is read
    /// again, so the job shows the state the server holds. `catch_up`: the
    /// server runs a job once at Enable when its schedule matched a minute
    /// since it last ran.
    pub fn enabled_set(
        &mut self,
        enabled: bool,
        catch_up: bool,
        result: Result<ScheduledJob, StudioError>,
    ) {
        self.notice = Some(match result {
            Ok(job) if enabled && catch_up => Notice::ok(format!(
                "Enabled {}. NodeDB can run it once at once: it does when its schedule matched a minute since it last ran or was created, and since NodeDB last started. Then it runs on its schedule.",
                job.name
            )),
            Ok(job) if enabled => Notice::ok(format!(
                "Enabled {}. It runs on its schedule again.",
                job.name
            )),
            Ok(job) => Notice::ok(format!("Disabled {}. Its history stays.", job.name)),
            Err(e) => Notice::err(e.to_string()),
        });
        self.epoch += 1;
    }

    /// Show job `id` with no edit open and nothing pending.
    pub fn select(&mut self, id: String) {
        self.discard();
        self.selected = Some(id);
        self.selected_run = None;
    }

    /// Drop the open edit, and the switch and confirm it can have pending.
    pub fn discard(&mut self) {
        self.editor = None;
        self.switch_to = None;
        self.confirm_enable = None;
    }

    /// What a click on Enable or Disable of job `id` sends: the state to
    /// set, or `None` when Enable waits for a confirm. `catch_up` as in
    /// `enabled_set`: then Enable records `id` in `confirm_enable`.
    pub fn toggle(&mut self, id: &str, enabled: bool, catch_up: bool) -> Option<bool> {
        if catch_up && !enabled {
            self.confirm_enable = Some(id.to_string());
            return None;
        }
        Some(!enabled)
    }

    /// The job the details show, from the `listed` jobs: the selected one,
    /// else the first. None while drafting, and none while an edit's job is
    /// not listed: an action must not land on another job.
    pub fn shown(&self, listed: &[ScheduledJob]) -> Option<String> {
        let is_listed = |id: &String| listed.iter().any(|j| &j.id == id);
        match self.editor.as_ref().map(|e| &e.target) {
            Some(Editing::New) => None,
            Some(Editing::Job { id, .. }) => Some(id.clone()).filter(is_listed),
            None => self
                .selected
                .clone()
                .filter(is_listed)
                .or_else(|| listed.first().map(|j| j.id.clone())),
        }
    }

    /// The name of the job an open edit is on, when `listed` no longer has
    /// it.
    pub fn gone(&self, listed: &[ScheduledJob]) -> Option<String> {
        let e = self.editor.as_ref()?;
        match &e.target {
            Editing::Job { id, .. } if !listed.iter().any(|j| &j.id == id) => {
                Some(e.form.name.trim().to_string())
            }
            Editing::Job { .. } | Editing::New => None,
        }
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
        ui.saved(&target, Err(lost()));
        assert_eq!(ui.epoch, 1);
        assert!(
            ui.editor
                .as_ref()
                .is_some_and(|e| e.error.is_some() && !e.busy)
        );
        ui.enabled_set(false, false, Err(lost()));
        assert_eq!(ui.epoch, 2);
        assert!(ui.notice.as_ref().is_some_and(|n| n.error));
        ui.saved(&target, Ok(job()));
        assert_eq!(ui.epoch, 3);
        assert!(ui.editor.is_none());
    }

    /// NodeDB 0.7.0 runs a job once at Enable when its schedule matched a
    /// minute since it last ran. The mock does not.
    #[test]
    fn an_enable_notice_says_nodedb_can_run_the_job_at_once() {
        let mut ui = JobsUi::default();
        ui.enabled_set(true, true, Ok(job()));
        let text = ui
            .notice
            .as_ref()
            .map(|n| n.text.clone())
            .unwrap_or_default();
        assert!(text.contains("NodeDB can run it once at once"), "{text}");
        // The marker is in memory: a restart forgets the minutes before it.
        assert!(text.contains("since NodeDB last started"), "{text}");
        ui.enabled_set(true, false, Ok(job()));
        let text = ui
            .notice
            .as_ref()
            .map(|n| n.text.clone())
            .unwrap_or_default();
        assert!(text.contains("It runs on its schedule again"), "{text}");
    }

    /// An edit whose job is no longer listed keeps no fallback: an action
    /// must not land on the next job in the list.
    #[test]
    fn an_edit_of_a_job_that_is_gone_shows_no_other_job() {
        let mut others = crate::data::mock::seeded_jobs().jobs;
        let edited = others.remove(0);
        let ui = editing(JobForm::of(&edited));
        assert_eq!(ui.shown(&others), None);
        assert_eq!(ui.gone(&others), Some(edited.name.clone()));
        let listed = [edited.clone()];
        assert_eq!(ui.shown(&listed), Some(edited.id.clone()));
        assert_eq!(ui.gone(&listed), None);
        // With no edit open the first listed job shows.
        let idle = JobsUi::default();
        assert_eq!(idle.shown(&others), others.first().map(|j| j.id.clone()));
        assert_eq!(idle.gone(&others), None);
    }

    /// On NodeDB, Enable sends nothing until it is confirmed. Disable, and
    /// Enable on the mock, send at once.
    #[test]
    fn enable_on_nodedb_waits_for_a_confirm() {
        let mut ui = JobsUi::default();
        assert_eq!(ui.toggle("a", false, true), None);
        assert_eq!(ui.confirm_enable.as_deref(), Some("a"));
        let mut ui = JobsUi::default();
        assert_eq!(ui.toggle("a", true, true), Some(false));
        assert_eq!(ui.toggle("a", false, false), Some(true));
        assert_eq!(ui.confirm_enable, None);
    }

    /// Discard and a switch to another job leave no confirm or switch
    /// pending: going back to a job must not reopen "Enable A?".
    #[test]
    fn discard_and_select_leave_nothing_pending() {
        let mut ui = editing(JobForm::of(&job()));
        ui.switch_to = Some("b".into());
        ui.confirm_enable = Some("a".into());
        ui.discard();
        assert_eq!(
            (ui.editor.is_none(), &ui.switch_to, &ui.confirm_enable),
            (true, &None, &None)
        );
        let mut ui = editing(JobForm::of(&job()));
        ui.switch_to = Some("b".into());
        ui.confirm_enable = Some("a".into());
        ui.select("b".into());
        assert_eq!(ui.selected.as_deref(), Some("b"));
        assert_eq!(
            (ui.editor.is_none(), &ui.switch_to, &ui.confirm_enable),
            (true, &None, &None)
        );
    }
}
