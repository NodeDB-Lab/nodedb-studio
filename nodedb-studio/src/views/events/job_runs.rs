//! A job's runs and the log of the selected run.

use std::rc::Rc;
use std::time::Duration;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::components::async_view::{AsyncView, resource_state};
use crate::components::clipboard::use_copier;
use crate::components::icon::{Ico, Icon};
use crate::components::sheet::{Sheet, SheetFooter, SheetWidth};
use crate::models::format::duration;
use crate::models::jobs::{JobRun, LogLine, RunState, ScheduledJob};
use crate::services::backend::Backend;
use crate::state::caps::jobs::{JobsCaps, jobs_caps};
use crate::state::events::EventsUi;
use crate::state::gates::use_caps;
use crate::views::events::common::StatusText;
use crate::views::events::job_tasks;

/// How often a running run is read again.
const POLL: Duration = Duration::from_millis(2000);

/// The run on screen: the chosen one while it is listed, else the newest.
pub fn effective_run<'a>(runs: &'a [JobRun], chosen: Option<&str>) -> Option<&'a JobRun> {
    chosen
        .and_then(|id| runs.iter().find(|r| r.id == id))
        .or_else(|| runs.first())
}

/// The heading over the runs of `job`, `count` of them listed.
pub fn runs_heading(job: &str, count: usize, caps: &JobsCaps) -> String {
    match caps.history_limit {
        Some(limit) if count >= limit as usize => {
            format!("The newest {limit} finished runs of {job}. The server lists no older ones.")
        }
        _ if caps.run_control => format!("Runs of {job}, newest first"),
        _ => format!("Finished runs of {job}, newest first"),
    }
}

/// `1m 22s`, `45 ms` under a second, or an en dash while the run has no
/// duration yet.
pub fn duration_label(ms: Option<u64>) -> String {
    match ms {
        None => "–".to_string(),
        Some(ms) if ms < 1000 => format!("{ms} ms"),
        Some(ms) => duration(ms / 1000),
    }
}

#[component]
pub fn RunsPanel(job: ScheduledJob) -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let conn = use_context::<Memo<Option<String>>>();
    let mut ui = use_context::<EventsUi>().jobs;
    let caps = jobs_caps(use_caps().as_ref());
    let epoch = use_memo(move || ui.read().epoch);
    let id = job.id.clone();
    let mut runs = {
        let backend = backend.clone();
        use_resource(use_reactive!(|id| {
            let backend = backend.clone();
            let (_conn, _epoch) = (conn(), epoch());
            async move { backend.job_runs(&id).await }
        }))
    };
    let state = resource_state(&runs);
    let list: Vec<JobRun> = state.loaded().cloned().unwrap_or_default();
    let running = use_memo(move || {
        runs.read()
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .is_some_and(|l| l.iter().any(|r| r.state == RunState::Running))
    });
    // A run in progress is read again until it ends.
    use_resource(move || async move {
        if !running() {
            return;
        }
        loop {
            tokio::time::sleep(POLL).await;
            ui.write().epoch += 1;
        }
    });
    let chosen = ui.read().selected_run.clone();
    let current = effective_run(&list, chosen.as_deref()).cloned();
    let cancellable = current.clone().filter(|r| r.state == RunState::Running);

    rsx! {
        div { class: "toolbar nowrap runs-bar",
            span { class: "muted", "{runs_heading(&job.name, list.len(), &caps)}" }
            div { class: "toolbar-spacer" }
            if caps.run_control {
                button {
                    class: "btn sm danger",
                    disabled: cancellable.is_none(),
                    title: match cancellable.as_ref() {
                        Some(r) => format!("Cancel the run of {} started {}. The schedule is unchanged.", job.name, r.started),
                        None => "Select a running run to cancel it".to_string(),
                    },
                    onclick: {
                        let backend = backend.clone();
                        move |_| {
                            let Some(r) = cancellable.clone() else { return };
                            let backend = backend.clone();
                            spawn_forever(async move { job_tasks::cancel_run(ui, backend, r.id).await });
                        }
                    },
                    Ico { icon: Icon::Ban, size: 16 }
                    "Cancel run"
                }
            }
        }
        AsyncView {
            loading: state.is_loading(),
            empty: state.is_empty(),
            error: state.error_message(),
            retriable: state.is_retriable(),
            on_retry: move |_| runs.restart(),
            empty_message: if caps.run_control {
                "This job has not run yet."
            } else {
                "No finished run is listed. The server lists finished runs only, the newest 50, so a run in progress does not show."
            },
        }
        if !list.is_empty() {
            div { class: "dt-wrap",
                table { class: "dt",
                    thead {
                        tr {
                            // NodeDB 0.7.0 records a failed run when it fails.
                            th { if caps.run_control { "Started (UTC)" } else { "Started, or failed (UTC)" } }
                            th { "State" }
                            th { "Duration" }
                            th { "Message" }
                        }
                    }
                    tbody {
                        for r in list.iter() {
                            {
                                let rid = r.id.clone();
                                let is_selected = current.as_ref().is_some_and(|c| c.id == r.id);
                                rsx! {
                                    tr {
                                        key: "{r.id}",
                                        class: if is_selected { "clickable selected" } else { "clickable" },
                                        "aria-selected": "{is_selected}",
                                        tabindex: "0",
                                        onclick: {
                                            let rid = rid.clone();
                                            move |_| ui.write().selected_run = Some(rid.clone())
                                        },
                                        onkeydown: move |e| {
                                            if e.key() == Key::Enter {
                                                ui.write().selected_run = Some(rid.clone());
                                            }
                                        },
                                        td { class: "mono", "{r.started}" }
                                        td { StatusText { tone: r.state.tone(), text: r.state.label().to_string() } }
                                        td { "{duration_label(r.duration_ms)}" }
                                        td { "{r.message}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The lines of a log, numbered, with their timestamps.
#[component]
fn LogLines(lines: Vec<LogLine>) -> Element {
    rsx! {
        div { class: "run-log", role: "log", "aria-label": "Run log",
            for (i, l) in lines.iter().enumerate() {
                div { key: "{i}", class: "log-line",
                    span { class: "log-no", "{i + 1}" }
                    span { class: "log-at", "{l.at}" }
                    span { class: if l.text.starts_with("ERROR") { "log-text err" } else { "log-text" }, "{l.text}" }
                }
            }
        }
    }
}

/// The log of the selected run, in the panel or, with `full`, in a sheet.
#[component]
pub fn LogPanel(job: ScheduledJob, full: bool) -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let conn = use_context::<Memo<Option<String>>>();
    let mut ui = use_context::<EventsUi>().jobs;
    let copier = use_copier();
    let epoch = use_memo(move || ui.read().epoch);
    let id = job.id.clone();
    let runs = {
        let backend = backend.clone();
        use_resource(use_reactive!(|id| {
            let backend = backend.clone();
            let (_conn, _epoch) = (conn(), epoch());
            async move { backend.job_runs(&id).await }
        }))
    };
    let list: Vec<JobRun> = runs
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .cloned()
        .unwrap_or_default();
    let chosen = ui.read().selected_run.clone();
    let current = effective_run(&list, chosen.as_deref()).cloned();
    let run_id = current.as_ref().map(|r| r.id.clone());
    let log = {
        let backend = backend.clone();
        use_resource(use_reactive!(|run_id| {
            let backend = backend.clone();
            let (_conn, _epoch) = (conn(), epoch());
            async move {
                match run_id {
                    Some(id) => backend.job_log(&id).await,
                    None => Ok(Vec::new()),
                }
            }
        }))
    };
    let state = resource_state(&log);
    let lines: Vec<LogLine> = state.loaded().cloned().unwrap_or_default();
    let text = lines
        .iter()
        .map(|l| format!("{} {}", l.at, l.text))
        .collect::<Vec<_>>()
        .join("\n");
    let body = rsx! {
        AsyncView {
            loading: state.is_loading(),
            empty: current.is_some() && state.is_empty(),
            error: state.error_message(),
            retriable: false,
            empty_message: "This run wrote no log lines.",
        }
        if current.is_none() {
            div { class: "async-empty", "Select a run to read its log." }
        }
        if !lines.is_empty() {
            LogLines { lines: lines.clone() }
        }
    };
    if !full {
        return body;
    }
    let title = match current.as_ref() {
        Some(r) => format!("Run log — {} · {}", job.name, r.started),
        None => format!("Run log — {}", job.name),
    };
    rsx! {
        Sheet {
            title,
            width: SheetWidth::Medium,
            class: "log-sheet",
            on_close: move |_| ui.write().log_open = false,
            footer: rsx! {
                SheetFooter { error: None, hint: Some(format!("{} lines", lines.len())),
                    button {
                        class: "btn",
                        disabled: lines.is_empty(),
                        onclick: move |_| copier.copy(text.clone()),
                        Ico { icon: Icon::Copy, size: 16 }
                        "Copy log"
                    }
                    button { class: "btn", onclick: move |_| ui.write().log_open = false, "Close" }
                }
            },
            {body}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::MockConnectionService;
    use crate::services::job_data::JobData;

    #[tokio::test]
    async fn the_newest_run_shows_until_one_is_chosen() {
        let runs = MockConnectionService::ready()
            .job_runs("job_01")
            .await
            .expect("runs");
        assert_eq!(
            effective_run(&runs, None).map(|r| r.id.as_str()),
            Some("job_01_run5")
        );
        assert_eq!(
            effective_run(&runs, Some("job_01_run4")).map(|r| r.id.as_str()),
            Some("job_01_run4")
        );
        // A chosen run that is gone falls back, never shows stale.
        assert_eq!(
            effective_run(&runs, Some("job_99_run1")).map(|r| r.id.as_str()),
            Some("job_01_run5")
        );
        assert_eq!(effective_run(&[], None), None);
    }

    #[test]
    fn a_run_without_a_duration_shows_a_dash() {
        assert_eq!(duration_label(Some(82_000)), "1m 22s");
        assert_eq!(duration_label(Some(45)), "45 ms");
        assert_eq!(duration_label(None), "–");
    }

    /// A list as long as the server's cap can be cut: the heading says so.
    #[test]
    fn a_history_at_the_server_cap_says_it_is_cut() {
        let n = JobsCaps::nodedb_0_7();
        assert_eq!(
            runs_heading("nightly", 50, &n),
            "The newest 50 finished runs of nightly. The server lists no older ones."
        );
        assert_eq!(
            runs_heading("nightly", 49, &n),
            "Finished runs of nightly, newest first"
        );
        assert_eq!(
            runs_heading("nightly", 50, &JobsCaps::all()),
            "Runs of nightly, newest first"
        );
    }
}
