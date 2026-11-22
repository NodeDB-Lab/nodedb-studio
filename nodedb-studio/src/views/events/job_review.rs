//! The job review: what Save or Create will change, what the server will
//! run, and when. Nothing is written until the button in the footer.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::components::icon::{Ico, Icon};
use crate::components::sheet::{Sheet, SheetFooter, SheetWidth};
use crate::models::cron::no_run_label;
use crate::models::format::date_second;
use crate::models::jobs::{ScheduledJob, secs_label};
use crate::services::backend::Backend;
use crate::state::caps::jobs::jobs_caps;
use crate::state::events::EventsUi;
use crate::state::events::jobs::{Editing, JobEditor};
use crate::state::gates::use_caps;
use crate::views::events::common::SqlBlock;
use crate::views::events::job_editor::{DISABLED_NO_RUNS, SQL_NOT_REPORTED, next_runs_label};
use crate::views::events::job_tasks;

#[component]
pub fn ReviewSheet(
    editor: JobEditor,
    job: Option<ScheduledJob>,
    jobs: Vec<ScheduledJob>,
    now: i64,
) -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let mut ui = use_context::<EventsUi>().jobs;
    let caps = jobs_caps(use_caps().as_ref());
    let form = editor.form.clone();
    let name = form.name.trim().to_string();
    let creating = editor.target == Editing::New;
    let changes = job
        .as_ref()
        .map(|j| form.changes_from(j))
        .unwrap_or_default();
    let issues = form.issues(&jobs, job.as_ref().map(|j| j.id.as_str()), &caps);
    let next = form.next_runs(now, 3, &caps).unwrap_or_default();
    // An edit leaves a disabled job disabled: the server runs nothing.
    let disabled = !creating && job.as_ref().is_some_and(|j| !j.enabled);
    let save_label = if creating {
        format!("Create job {name}")
    } else {
        format!("Save changes to {name}")
    };
    let mut close = move || {
        if let Some(e) = ui.write().editor.as_mut() {
            e.review = false;
        }
    };
    rsx! {
        Sheet {
            title: if creating { format!("Review new job {name}") } else { format!("Review changes to {name}") },
            width: SheetWidth::Medium,
            on_close: move |_| close(),
            footer: rsx! {
                SheetFooter {
                    error: editor.error.clone(),
                    hint: Some(if creating {
                        "The job is created enabled and runs on its schedule.".to_string()
                    } else {
                        "A saved schedule takes effect at once. It does not run the job.".to_string()
                    }),
                    button { class: "btn", disabled: editor.busy, onclick: move |_| close(), "Back to edit" }
                    button {
                        class: "btn primary",
                        disabled: editor.busy || !issues.is_empty(),
                        onclick: move |_| {
                            let backend = backend.clone();
                            spawn_forever(async move { job_tasks::save(ui, backend).await });
                        },
                        "{save_label}"
                    }
                }
            },
            div { class: "review-feed",
                if creating {
                    div { class: "review-block",
                        h3 { class: "section-title", "{name} will run" }
                        if caps.full_definition {
                            div { class: "kv",
                                div { class: "kv-row", span { "Schedule" } span { class: "mono", "{form.cron} · {form.timezone}" } }
                                div { class: "kv-row", span { "Source" } span { class: "mono", "{form.source}" } }
                                div { class: "kv-row", span { "Owner" } span { "{form.owner}" } }
                                div { class: "kv-row", span { "Timeout" } span { "{secs_label(form.timeout_secs)}" } }
                                div { class: "kv-row", span { "Overlap policy" } span { "{form.overlap.label()}" } }
                                div { class: "kv-row", span { "Retries" } span { "{form.retries}, {secs_label(form.backoff_secs)} apart" } }
                            }
                        } else {
                            div { class: "kv",
                                div { class: "kv-row", span { "Schedule" } span { class: "mono", "{form.cron}" } }
                                div { class: "kv-row", span { "Time zone" } span { class: "muted", "Not reported: the server's own offset, UTC by default" } }
                                div { class: "kv-row", span { "Overlap policy" } span { "{form.overlap.label()}" } }
                            }
                        }
                    }
                } else {
                    div { class: "review-block",
                        h3 { class: "section-title", "Changes" }
                        if changes.is_empty() {
                            div { class: "insp-sub", "No field differs from the saved job." }
                        }
                        div { class: "kv",
                            for (label, was, now_value) in changes {
                                div { key: "{label}", class: "kv-row",
                                    span { "{label}" }
                                    span { class: "change-values",
                                        span { class: "was", "{was}" }
                                        Ico { icon: Icon::ChevronRight, size: 16 }
                                        span { class: "now", "{now_value}" }
                                    }
                                }
                            }
                        }
                        if let Editing::Job { .. } = &editor.target {
                            div { class: "insp-sub",
                                if caps.full_definition {
                                    "If someone else changed {name} since you opened it, the save is refused and nothing is overwritten."
                                } else {
                                    "Studio checks that the schedule, overlap, owner and scope of {name} have not changed since you opened it, and refuses the save if they have. NodeDB does not report the SQL, so a changed SQL is not caught."
                                }
                            }
                        }
                    }
                }
                if creating && form.runs_this_minute(now, &caps) {
                    div { class: "callout warn",
                        Ico { icon: Icon::TriangleAlert, size: 16 }
                        span {
                            "{form.cron} matches the current minute. NodeDB runs a new job in the minute it is created, so {name} can run at once, before the first run listed below."
                        }
                    }
                }
                div { class: "review-block",
                    h3 { class: "section-title", "{next_runs_label(&caps)}" }
                    if disabled {
                        div { class: "insp-sub", "{DISABLED_NO_RUNS}" }
                    } else if next.is_empty() {
                        div { class: "insp-sub", "{no_run_label()}" }
                    }
                    if !caps.full_definition {
                        div { class: "insp-sub",
                            "A server configured with another cron offset runs the job at other times. NodeDB does not report its offset."
                        }
                    }
                    ul { class: "next-list",
                        for t in next.iter().copied().filter(|_| !disabled) {
                            li { key: "{t}", class: "mono", "{date_second(t, 0)}" }
                        }
                    }
                }
                div { class: "review-block",
                    h3 { class: "section-title", "SQL" }
                    if let Some(sql) = form.sql.clone() {
                        SqlBlock { sql, class: "review-sql" }
                    } else {
                        div { class: "insp-sub", "{SQL_NOT_REPORTED}" }
                    }
                }
                if caps.full_definition {
                    div { class: "callout info",
                        Ico { icon: Icon::Info, size: 16 }
                        span {
                            "The SQL runs as {form.owner} against {form.source}, with that role's permissions. A schedule is not a stream: each run ends and leaves a run in the history."
                        }
                    }
                } else {
                    div { class: "callout warn",
                        Ico { icon: Icon::TriangleAlert, size: 16 }
                        span {
                            "NodeDB runs the SQL as a superuser under {form.owner}'s name, whatever {form.owner}'s own rights are. "
                            if creating {
                                "After the job is created, Studio cannot show this SQL again: NodeDB does not return it, and Studio keeps no copy."
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::jobs::{JobForm, OverlapPolicy};
    use crate::services::MockConnectionService;
    use crate::state::caps::jobs::JobsCaps;
    use crate::state::connection::{ActiveConnection, Capabilities};
    use crate::state::gates::test_caps;

    /// A job as NodeDB 0.6.2 lists it: no SQL.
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

    /// The review of a cron edit to `listed()`, with the NodeDB 0.6 flags.
    fn render_edit() -> String {
        fn app() -> Element {
            use_context_provider(|| Rc::new(MockConnectionService::ready()) as Rc<dyn Backend>);
            EventsUi::provide();
            use_context_provider(|| {
                Signal::new(Some(ActiveConnection {
                    name: "probe".into(),
                    sub: String::new(),
                    display_name: "nodedb".into(),
                    user: "nodedb".into(),
                    role: "superuser".into(),
                    capabilities: Capabilities {
                        jobs: JobsCaps::nodedb_0_6(),
                        ..test_caps()
                    },
                    current_database: "default".into(),
                }))
            });
            let job = listed();
            let mut form = JobForm::of(&job);
            form.cron = "30 2 * * *".into();
            let editor = JobEditor {
                target: Editing::Job {
                    id: job.id.clone(),
                    revision: job.revision,
                },
                form,
                tried: true,
                review: true,
                busy: false,
                error: None,
            };
            rsx! {
                ReviewSheet { editor, job: Some(job.clone()), jobs: vec![job], now: 0 }
            }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn the_review_of_a_stored_job_says_its_sql_is_not_reported() {
        let html = render_edit();
        assert!(
            html.contains("Not reported. NodeDB does not return a job"),
            "{html}"
        );
        assert!(!html.contains("review-sql"), "no empty SQL box");
        assert!(
            html.contains(
                "A server configured with another cron offset runs the job at other times"
            ),
            "{html}"
        );
        assert!(
            html.contains("a changed SQL is not caught"),
            "the review says what the stale check covers: {html}"
        );
    }
}
