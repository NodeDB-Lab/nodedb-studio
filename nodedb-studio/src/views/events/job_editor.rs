//! Job details: the schedule, the SQL, and the policy of the selected job,
//! as an editor. Edits stay in a draft until Review changes saves them.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::components::code_editor::CodeEditor;
use crate::components::icon::{Ico, Icon};
use crate::models::cron::{CronDialect, no_run_label};
use crate::models::feeds::Tone;
use crate::models::format::date_second;
use crate::models::jobs::{
    BACKOFFS, JobField, JobForm, JobIssue, ListClock, OverlapPolicy, ScheduledJob, TIMEOUTS,
    secs_label,
};
use crate::models::workbench::console::Protocol;
use crate::models::zone::Zone;
use crate::services::backend::Backend;
use crate::state::caps::jobs::{JobsCaps, jobs_caps};
use crate::state::events::EventsUi;
use crate::state::events::jobs::{Editing, JobEditor, JobsUi};
use crate::state::gates::use_caps;
use crate::views::events::common::{FormField, StatusBadge};
use crate::views::events::job_enable::EnableConfirm;
use crate::views::events::job_tasks;

/// Shown for a fact the server does not report.
const NOT_REPORTED: &str = "Not reported";
/// The heading of a next-run preview. Studio computes it in UTC. NodeDB
/// evaluates cron in a server-wide `scheduler.cron_timezone` offset, UTC
/// unless configured, and no statement reports it.
pub fn next_runs_label(caps: &JobsCaps) -> &'static str {
    if caps.full_definition {
        "Next executions (UTC)"
    } else {
        "Next executions (UTC, if the server uses its default time zone)"
    }
}

/// Shown instead of next runs while no job list is read: no clock to count
/// from, and never the epoch.
pub const NO_CLOCK: &str = "Next runs show once the job list is read.";

/// Shown instead of next runs for a disabled job: the server runs nothing.
pub const DISABLED_NO_RUNS: &str = "Disabled: no runs. Enable the job to run it on this schedule.";

/// Shown for a stored job whose SQL the server does not report.
pub const SQL_NOT_REPORTED: &str =
    "Not reported. NodeDB does not return a job's SQL, and Studio keeps no copy of it.";

/// Apply `change` to the form, starting an edit of `job` first when none is
/// open.
fn edit(mut ui: Signal<JobsUi>, job: Option<&ScheduledJob>, change: impl FnOnce(&mut JobForm)) {
    let mut w = ui.write();
    if w.editor.is_none() {
        let Some(job) = job else { return };
        w.editor = Some(JobEditor {
            target: Editing::Job {
                id: job.id.clone(),
                revision: job.revision,
            },
            form: JobForm::of(job),
            tried: false,
            review: false,
            busy: false,
            error: None,
        });
    }
    if let Some(e) = w.editor.as_mut() {
        change(&mut e.form);
        e.error = None;
    }
}

fn issue_at(issues: &[JobIssue], at: JobField, show: bool) -> Option<String> {
    show.then(|| {
        issues
            .iter()
            .find(|i| i.at == at)
            .map(|i| i.message.clone())
    })
    .flatten()
}

fn cls(error: &Option<String>, base: &str) -> String {
    if error.is_some() {
        format!("{base} invalid")
    } else {
        base.to_string()
    }
}

/// A select over `values` that also offers `current` when it is not listed.
fn secs_options(values: &[u32], current: u32) -> Vec<u32> {
    let mut v = values.to_vec();
    if !v.contains(&current) {
        v.push(current);
        v.sort_unstable();
    }
    v
}

#[component]
pub fn JobDetails(
    job: Option<ScheduledJob>,
    editor: Option<JobEditor>,
    clock: Option<ListClock>,
    sources: Vec<String>,
    switch_to: Option<String>,
    jobs: Vec<ScheduledJob>,
) -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let mut ui = use_context::<EventsUi>().jobs;
    let caps = jobs_caps(use_caps().as_ref());
    let drafting = matches!(editor.as_ref().map(|e| &e.target), Some(Editing::New));
    // What the editor may change: a new job's definition, and a stored
    // job's only where the server changes it.
    let definition = drafting || caps.full_definition;
    let form = match (&editor, &job) {
        (Some(e), _) => e.form.clone(),
        (None, Some(j)) => JobForm::of(j),
        (None, None) => return rsx! {},
    };
    let dirty = ui.read().dirty(job.as_ref());
    let tried = editor.as_ref().is_some_and(|e| e.tried);
    let issues = form.issues(&jobs, job.as_ref().map(|j| j.id.as_str()), &caps);
    let name = form.name.trim().to_string();
    let next = clock.map(|c| form.next_runs(c.now(), 3, &caps));
    let schedule_error = issue_at(&issues, JobField::Schedule, true);
    let zone_error = issue_at(&issues, JobField::Timezone, true);
    let owner_error = issue_at(&issues, JobField::Owner, tried);
    let retries_error = issue_at(&issues, JobField::Retries, true);
    let name_error = issue_at(&issues, JobField::Name, tried || !form.name.is_empty());
    let sql_error = issue_at(&issues, JobField::Sql, tried);
    let enabled = job.as_ref().is_some_and(|j| j.enabled);
    // NodeDB runs a job once at Enable when its schedule matched a minute
    // since it last ran, so Enable asks first.
    let catch_up = caps.cron == CronDialect::NodeDb;
    let confirming = job
        .as_ref()
        .is_some_and(|j| ui.read().confirm_enable.as_ref() == Some(&j.id));
    let job_for_edit = job.clone();
    let timeouts = secs_options(&TIMEOUTS, form.timeout_secs);
    let backoffs = secs_options(&BACKOFFS, form.backoff_secs);
    let switch_name = switch_to
        .as_ref()
        .and_then(|id| jobs.iter().find(|j| &j.id == id))
        .map(|j| j.name.clone());

    let overlaps: Vec<OverlapPolicy> = OverlapPolicy::ALL
        .into_iter()
        .filter(|p| caps.full_definition || *p != OverlapPolicy::Queue)
        .collect();
    let review = move |_| {
        let mut w = ui.write();
        if let Some(e) = w.editor.as_mut() {
            e.tried = true;
            if issues_free(&e.form, &jobs, job.as_ref(), &caps) {
                e.review = true;
            }
        }
    };

    rsx! {
        div { class: "job-details",
            if let Some(target) = switch_name {
                div { class: "callout warn switch-bar", role: "alertdialog", "aria-label": "Unsaved changes",
                    Ico { icon: Icon::TriangleAlert, size: 16 }
                    div { class: "stack",
                        strong { "{name} has unsaved changes." }
                        span { "Switching to {target} needs you to save or discard them." }
                        div { class: "row",
                            button {
                                class: "btn sm primary",
                                onclick: move |_| {
                                    let mut w = ui.write();
                                    w.switch_to = None;
                                    if let Some(e) = w.editor.as_mut() { e.tried = true; }
                                },
                                "Keep editing to review and save"
                            }
                            button {
                                class: "btn sm danger",
                                onclick: move |_| {
                                    let mut w = ui.write();
                                    if let Some(id) = w.switch_to.take() {
                                        w.selected = Some(id);
                                        w.selected_run = None;
                                        w.editor = None;
                                    }
                                },
                                "Discard changes"
                            }
                            button { class: "btn sm", onclick: move |_| ui.write().switch_to = None, "Cancel" }
                        }
                    }
                }
            }
            div { class: "job-head",
                if drafting {
                    div { class: "field name-field",
                        label { r#for: "jd-name", "Job name" }
                        input {
                            id: "jd-name",
                            class: cls(&name_error, "input mono"),
                            value: "{form.name}",
                            placeholder: "hourly_sales_check",
                            spellcheck: "false",
                            "aria-invalid": "{name_error.is_some()}",
                            oninput: {
                                let j = job_for_edit.clone();
                                move |e| edit(ui, j.as_ref(), |f| f.name = e.value())
                            },
                        }
                        if let Some(m) = name_error.clone() {
                            div { class: "error", role: "alert", "{m}" }
                        }
                    }
                    StatusBadge { tone: Tone::Warn, text: "Draft".to_string() }
                } else {
                    h3 { class: "job-name", "{name}" }
                    StatusBadge {
                        tone: if enabled { Tone::Ok } else { Tone::Idle },
                        text: if enabled { "Enabled".to_string() } else { "Disabled".to_string() },
                    }
                }
                div { class: "toolbar-spacer" }
                if caps.run_control {
                    button {
                        class: "btn",
                        disabled: drafting,
                        title: if drafting { "Create the job first".to_string() } else if dirty { format!("Run the saved definition of {name} now. Your unsaved edits are not used.") } else { format!("Run {name} now, outside its schedule") },
                        onclick: {
                            let (backend, id, name) = (backend.clone(), job_for_edit.as_ref().map(|j| j.id.clone()), name.clone());
                            move |_| {
                                let Some(id) = id.clone() else { return };
                                let (backend, name) = (backend.clone(), name.clone());
                                spawn_forever(async move { job_tasks::run_now(ui, backend, id, name).await });
                            }
                        },
                        Ico { icon: Icon::Play, size: 16 }
                        "Run now"
                    }
                }
                button {
                    class: "btn",
                    disabled: drafting || confirming,
                    title: if drafting { "Create the job first".to_string() } else if enabled { format!("Disable the schedule of {name}. Its history stays.") } else { format!("Enable the schedule of {name}") },
                    onclick: {
                        let (backend, id) = (backend.clone(), job_for_edit.as_ref().map(|j| j.id.clone()));
                        move |_| {
                            let Some(id) = id.clone() else { return };
                            if catch_up && !enabled {
                                ui.write().confirm_enable = Some(id);
                                return;
                            }
                            let backend = backend.clone();
                            spawn_forever(async move { job_tasks::set_enabled(ui, backend, id, !enabled, catch_up).await });
                        }
                    },
                    if enabled {
                        Ico { icon: Icon::Ban, size: 16 }
                        "Disable"
                    } else {
                        Ico { icon: Icon::Play, size: 16 }
                        "Enable"
                    }
                }
                button {
                    class: "btn primary",
                    disabled: !dirty,
                    title: if dirty { if drafting { "Review the new job before creating it" } else { "Review your changes before saving them" } } else { "No changes to review" },
                    onclick: review,
                    if drafting { "Review new job" } else { "Review changes" }
                }
            }
            if let (true, Some(j)) = (confirming, job_for_edit.as_ref()) {
                EnableConfirm { id: j.id.clone(), name: j.name.clone() }
            }
            div { class: "job-form",
                FormField { label: "Schedule (cron)", id: "jd-cron", error: schedule_error.clone(),
                    input {
                        id: "jd-cron",
                        class: cls(&schedule_error, "input mono"),
                        value: "{form.cron}",
                        spellcheck: "false",
                        "aria-invalid": "{schedule_error.is_some()}",
                        oninput: {
                            let j = job_for_edit.clone();
                            move |e| edit(ui, j.as_ref(), |f| f.cron = e.value())
                        },
                    }
                }
                if caps.full_definition {
                    FormField { label: "Source", id: "jd-source",
                        select {
                            id: "jd-source",
                            class: "select native",
                            onchange: {
                                let j = job_for_edit.clone();
                                move |e| edit(ui, j.as_ref(), |f| f.source = e.value())
                            },
                            for s in sources.iter() {
                                option { key: "{s}", value: "{s}", selected: *s == form.source, "{s}" }
                            }
                            if !sources.contains(&form.source) {
                                option { value: "{form.source}", selected: true, "{form.source}" }
                            }
                        }
                    }
                }
                if definition {
                    FormField { label: "Overlap policy", id: "jd-overlap",
                        select {
                            id: "jd-overlap",
                            class: "select native",
                            title: "{form.overlap.hint()}",
                            onchange: {
                                let j = job_for_edit.clone();
                                move |e| {
                                    let p = OverlapPolicy::ALL.into_iter().find(|p| p.label() == e.value()).unwrap_or(OverlapPolicy::Skip);
                                    edit(ui, j.as_ref(), |f| f.overlap = p);
                                }
                            },
                            for p in overlaps.iter().copied() {
                                option { key: "{p.label()}", value: "{p.label()}", selected: form.overlap == p, title: "{p.hint()}", "{p.label()}" }
                            }
                        }
                    }
                } else {
                    ReadOnly { label: "Overlap policy", value: form.overlap.label().to_string(), title: form.overlap.hint().to_string() }
                }
                if caps.full_definition {
                    FormField { label: "Timezone", id: "jd-zone", error: zone_error.clone(),
                        select {
                            id: "jd-zone",
                            class: "select native",
                            onchange: {
                                let j = job_for_edit.clone();
                                move |e| edit(ui, j.as_ref(), |f| f.timezone = e.value())
                            },
                            for z in Zone::ALL {
                                option { key: "{z.name()}", value: "{z.name()}", selected: z.name() == form.timezone, "{z.name()}" }
                            }
                            if form.zone().is_none() {
                                option { value: "{form.timezone}", selected: true, "{form.timezone}" }
                            }
                        }
                    }
                    FormField { label: "Owner", id: "jd-owner", error: owner_error.clone(),
                        input {
                            id: "jd-owner",
                            class: cls(&owner_error, "input"),
                            value: "{form.owner}",
                            spellcheck: "false",
                            title: "The role the SQL runs as",
                            oninput: {
                                let j = job_for_edit.clone();
                                move |e| edit(ui, j.as_ref(), |f| f.owner = e.value())
                            },
                        }
                    }
                    FormField { label: "Retry attempts", id: "jd-retries", error: retries_error.clone(),
                        input {
                            id: "jd-retries",
                            class: cls(&retries_error, "input"),
                            inputmode: "numeric",
                            value: "{form.retries}",
                            oninput: {
                                let j = job_for_edit.clone();
                                move |e| edit(ui, j.as_ref(), |f| f.retries = e.value())
                            },
                        }
                    }
                } else {
                    ReadOnly {
                        label: "Timezone",
                        value: NOT_REPORTED.to_string(),
                        title: "NodeDB evaluates every schedule in one server-wide offset, UTC unless its config sets another, and does not report it.".to_string(),
                    }
                    if !form.owner.is_empty() {
                        ReadOnly {
                            label: "Owner",
                            value: form.owner.clone(),
                            title: format!("NodeDB runs the SQL as a superuser, under {}'s name.", form.owner),
                        }
                    }
                }
                div { class: "field next-runs",
                    span { class: "field-label", "{next_runs_label(&caps)}" }
                    if !drafting && !enabled {
                        span { class: "muted", "{DISABLED_NO_RUNS}" }
                    } else {
                        match next.clone() {
                            None => rsx! { span { class: "muted", "{NO_CLOCK}" } },
                            Some(Ok(runs)) if runs.is_empty() => rsx! { span { class: "muted", "{no_run_label()}" } },
                            Some(Ok(runs)) => rsx! {
                                ul { class: "next-list",
                                    for t in runs {
                                        li { key: "{t}", class: "mono", "{date_second(t, 0)}" }
                                    }
                                }
                            },
                            Some(Err(_)) => rsx! { span { class: "muted", "Fix the schedule to see its next runs." } },
                        }
                    }
                }
                if caps.full_definition {
                    FormField { label: "Timeout", id: "jd-timeout",
                        select {
                            id: "jd-timeout",
                            class: "select native",
                            onchange: {
                                let j = job_for_edit.clone();
                                move |e| {
                                    if let Ok(n) = e.value().parse::<u32>() {
                                        edit(ui, j.as_ref(), |f| f.timeout_secs = n);
                                    }
                                }
                            },
                            for t in timeouts.iter().copied() {
                                option { key: "{t}", value: "{t}", selected: t == form.timeout_secs, "{secs_label(t)}" }
                            }
                        }
                    }
                    FormField { label: "Backoff interval", id: "jd-backoff",
                        select {
                            id: "jd-backoff",
                            class: "select native",
                            onchange: {
                                let j = job_for_edit.clone();
                                move |e| {
                                    if let Ok(n) = e.value().parse::<u32>() {
                                        edit(ui, j.as_ref(), |f| f.backoff_secs = n);
                                    }
                                }
                            },
                            for b in backoffs.iter().copied() {
                                option { key: "{b}", value: "{b}", selected: b == form.backoff_secs, "{secs_label(b)}" }
                            }
                        }
                    }
                }
            }
            div { class: "field sql-field",
                span { class: "field-label", id: "jd-sql-label", "SQL" }
                if let (true, Some(sql)) = (definition, form.sql.clone()) {
                    div { class: if sql_error.is_some() { "sql-box invalid" } else { "sql-box" },
                        CodeEditor {
                            value: sql,
                            protocol: Protocol::Sql,
                            label: "SQL the job runs",
                            placeholder: if caps.block_body { "BEGIN\n  INSERT INTO sales_daily SELECT …;\nEND" } else { "INSERT INTO sales_daily SELECT …" },
                            on_input: {
                                let j = job_for_edit.clone();
                                move |t: String| edit(ui, j.as_ref(), |f| f.sql = Some(t))
                            },
                        }
                    }
                    if let Some(m) = sql_error.clone() {
                        div { class: "error", role: "alert", "{m}" }
                    } else if caps.block_body {
                        div { class: "hint", "One BEGIN … END block, with nothing after its END but a `;`. NodeDB runs a statement after it at once, outside the job, and fails the create on a comment alone, so Studio refuses any text there. The server checks the block when the job is created." }
                    }
                } else {
                    div { class: "sql-box muted", "aria-labelledby": "jd-sql-label", "{SQL_NOT_REPORTED}" }
                }
            }
        }
    }
}

/// A setting the server reports but does not change, or does not report.
#[component]
fn ReadOnly(label: String, value: String, title: String) -> Element {
    rsx! {
        div { class: "field", title: "{title}",
            span { class: "field-label", "{label}" }
            span { class: if value == NOT_REPORTED { "muted" } else { "" }, "{value}" }
        }
    }
}

/// Whether the form has no issue, so the review can open.
fn issues_free(
    form: &JobForm,
    jobs: &[ScheduledJob],
    job: Option<&ScheduledJob>,
    caps: &JobsCaps,
) -> bool {
    form.issues(jobs, job.map(|j| j.id.as_str()), caps)
        .is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::MockConnectionService;
    use crate::state::connection::ActiveConnection;
    use crate::state::gates::test_caps;

    /// The editor on a stored job as NodeDB 0.7.0 lists it, or as the mock
    /// does, with that server's flags.
    fn render(caps: JobsCaps) -> String {
        render_job(caps, "0 2 * * *", true, 0)
    }

    /// The editor on a stored job with `cron`, enabled or not, at `now`.
    fn render_job(caps: JobsCaps, cron: &str, enabled: bool, now: i64) -> String {
        #[derive(Clone, PartialEq)]
        struct Seed(JobsCaps, String, bool, i64);
        fn app(seed: Seed) -> Element {
            use_context_provider(|| Rc::new(MockConnectionService::ready()) as Rc<dyn Backend>);
            EventsUi::provide();
            use_context_provider(|| {
                Signal::new(Some(ActiveConnection {
                    name: "probe".into(),
                    sub: String::new(),
                    display_name: "nodedb".into(),
                    user: "nodedb".into(),
                    role: "superuser".into(),
                    capabilities: crate::state::connection::Capabilities {
                        jobs: seed.0,
                        ..test_caps()
                    },
                    current_database: "default".into(),
                }))
            });
            // What the mock reports, or what NodeDB 0.7.0 lists.
            let full = seed.0.full_definition;
            let job = ScheduledJob {
                id: "daily_sales_rollup".into(),
                name: "daily_sales_rollup".into(),
                enabled: seed.2,
                cron: seed.1.clone(),
                timezone: full.then(|| "UTC".to_string()),
                source: full.then(|| "analytics.sales".to_string()),
                sql: full.then(|| "SELECT 1;".to_string()),
                owner: "rollup_service".into(),
                timeout_secs: full.then_some(300),
                overlap: OverlapPolicy::Skip,
                retries: full.then_some(3),
                backoff_secs: full.then_some(30),
                revision: 6,
            };
            rsx! {
                JobDetails {
                    job: Some(job.clone()),
                    editor: None,
                    clock: Some(ListClock {
                        observed_at: seed.3,
                        read_at: std::time::Instant::now(),
                    }),
                    sources: vec![],
                    switch_to: None,
                    jobs: vec![job],
                }
            }
        }
        let mut dom = VirtualDom::new_with_props(app, Seed(caps, cron.to_string(), enabled, now));
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn on_nodedb_a_stored_job_shows_what_is_not_reported_and_edits_only_its_cron() {
        let html = render(JobsCaps::nodedb_0_7());
        assert!(html.contains("id=\"jd-cron\""), "the cron is editable");
        assert!(
            html.contains("NodeDB does not return a job&#39;s SQL")
                || html.contains("NodeDB does not return a job's SQL"),
            "{html}"
        );
        assert!(html.contains("Not reported"));
        for gone in [
            "jd-source",
            "jd-zone",
            "jd-owner",
            "jd-retries",
            "jd-timeout",
            "jd-backoff",
            "jd-overlap",
            "Run now",
        ] {
            assert!(!html.contains(gone), "{gone} shows");
        }
        assert!(html.contains("rollup_service"), "the owner shows read-only");
    }

    #[test]
    fn on_the_mock_every_field_is_offered() {
        let html = render(JobsCaps::all());
        for id in [
            "jd-cron",
            "jd-source",
            "jd-zone",
            "jd-owner",
            "jd-retries",
            "jd-timeout",
            "jd-backoff",
            "jd-overlap",
            "Run now",
        ] {
            assert!(html.contains(id), "{id} is missing");
        }
        assert!(!html.contains("Not reported"));
    }

    /// The 29th of February that is a Sunday comes in 2032: past the
    /// search, but not never.
    #[test]
    fn a_schedule_with_no_run_in_the_search_says_so_not_never() {
        let now = crate::models::format::epoch(2026, 11, 22, 0, 0, 0);
        let html = render_job(JobsCaps::nodedb_0_7(), "0 0 29 2 0", true, now);
        assert!(!html.contains("never runs"), "{html}");
        assert!(html.contains("No run in the next 5 years."), "{html}");
    }

    /// NodeDB evaluates cron in a server-wide offset no statement reports.
    #[test]
    fn the_preview_says_it_assumes_the_default_time_zone() {
        let html = render(JobsCaps::nodedb_0_7());
        assert!(
            html.contains("Next executions (UTC, if the server uses its default time zone)"),
            "{html}"
        );
        assert!(render(JobsCaps::all()).contains("Next executions (UTC)<"));
    }

    /// The server runs nothing for a disabled job.
    #[test]
    fn a_disabled_job_lists_no_next_runs() {
        let now = crate::models::format::epoch(2026, 11, 22, 0, 0, 0);
        let html = render_job(JobsCaps::nodedb_0_7(), "0 2 * * *", false, now);
        assert!(html.contains("Disabled: no runs."), "{html}");
        assert!(!html.contains("2026-11-22 02:00:00"), "{html}");
        let on = render_job(JobsCaps::nodedb_0_7(), "0 2 * * *", true, now);
        assert!(on.contains("2026-11-22 02:00:00"), "{on}");
    }
}
