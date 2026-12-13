//! Recent events: the events of the selected feed and Studio's tail.
//!
//! Start tail, Stop tail, and Pause display act on this window's observation
//! session only. The feed delivers to its consumers either way.

use std::rc::Rc;
use std::time::Duration;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::components::async_view::{AsyncView, resource_state};
use crate::components::clipboard::use_copier;
use crate::components::icon::{Ico, Icon};
use crate::models::feeds::{ChangeFeed, FeedEvent, TailStart, export_jsonl};
use crate::services::backend::Backend;
use crate::services::error::StudioError;
use crate::state::caps::streams::{reads_feed_history, shows_feed_delivery};
use crate::state::events::EventsUi;
use crate::state::events::feeds::{Notice, TAIL_LIMIT, TailBusy};
use crate::state::gates::use_caps;
use crate::views::events::common::StatusText;
use crate::views::events::feed_tasks;

/// How often a running tail reads.
const POLL: Duration = Duration::from_millis(1500);

/// The most events one read of the tail returns.
const BATCH: usize = 20;

/// What a running tail does after a read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The backend ended the tail.
    Stop,
    /// Read again after `POLL`.
    Wait,
    /// Read again at once.
    Again,
}

/// The step after a read of `read` events by a tail from `start`, and its
/// commit (`None`: an empty read commits nothing). A full batch of a tail
/// from now leaves more behind. A tail from the oldest change keeps the
/// poll's pace, so the user can watch its backlog arrive oldest first. A
/// failed commit waits, because the next read returns the same events.
pub fn next_step(read: usize, start: TailStart, commit: Option<&Result<(), StudioError>>) -> Step {
    match commit {
        Some(Err(StudioError::Refused { .. })) => Step::Stop,
        Some(Err(_)) => Step::Wait,
        Some(Ok(())) | None if read == BATCH && start == TailStart::Now => Step::Again,
        Some(Ok(())) | None => Step::Wait,
    }
}

/// The events on screen: what the tail shows, then what the feed retained.
pub fn displayed(tail_shown: &[FeedEvent], retained: &[FeedEvent]) -> Vec<FeedEvent> {
    let mut out: Vec<FeedEvent> = tail_shown.to_vec();
    for e in retained {
        if !out.iter().any(|x| x.id == e.id) {
            out.push(e.clone());
        }
    }
    out
}

/// What the panel says when it shows no event. One empty read is not proof
/// that a feed has no events: the server can show a change seconds after it
/// is written.
pub fn empty_label(history: bool, running: bool) -> &'static str {
    match (history, running) {
        (true, _) => "This feed has retained no events.",
        (false, true) => {
            "No new events yet. The server can show a change a few seconds after it is written."
        }
        (false, false) => {
            "Start the tail to read this feed's events. This server reads a feed only through Studio's tail."
        }
    }
}

/// Which changes the tail shows, by where it started.
pub fn since_label(start: TailStart, opened_at: &str) -> String {
    match start {
        TailStart::Now => format!(
            "Showing changes since {opened_at} UTC, when this tail opened. The server still holds earlier changes (up to 24 h or 1,000,000 events), and Studio does not show them."
        ),
        TailStart::Oldest => format!(
            "Showing changes from the oldest one the server still held when this tail opened at {opened_at} UTC."
        ),
    }
}

/// What the status line says about the tail.
pub fn status_label(
    busy: Option<TailBusy>,
    running: bool,
    stopped_with_events: bool,
    paused: bool,
    held: usize,
) -> String {
    match busy {
        Some(TailBusy::Opening) => return "Opening…".to_string(),
        Some(TailBusy::Stopping) => return "Stopping…".to_string(),
        None => {}
    }
    match (running, paused) {
        (true, false) => "Receiving…".to_string(),
        (true, true) => format!("Display paused · {held} new"),
        (false, _) if stopped_with_events => "Tail stopped".to_string(),
        (false, _) => "Not tailing".to_string(),
    }
}

#[component]
pub fn EventsPanel(feeds: Vec<ChangeFeed>, selected: Option<ChangeFeed>) -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let conn = use_context::<Memo<Option<String>>>();
    let mut ui = use_context::<EventsUi>().feeds;
    let copier = use_copier();
    let mut export_open = use_signal(|| false);
    let epoch = use_memo(move || ui.read().epoch);
    let selected_id = selected.as_ref().map(|f| f.id.clone());
    let caps = use_caps();
    // Without a history read, the tail is the only read of a feed.
    let history = reads_feed_history(caps.as_ref());
    let offers_delivery = shows_feed_delivery(caps.as_ref());

    // The retained events of the selected feed.
    let mut retained = {
        let backend = backend.clone();
        let id = selected_id.clone();
        use_resource(use_reactive!(|id| {
            let backend = backend.clone();
            let (_conn, _epoch) = (conn(), epoch());
            async move {
                match id {
                    Some(id) => backend.recent_events(&id).await,
                    None => Ok(Vec::new()),
                }
            }
        }))
    };

    // A running tail reads on a timer. The resource restarts when the session
    // changes, which drops the old loop.
    let session = use_memo(move || ui.read().tail.session.clone());
    {
        let backend = backend.clone();
        use_resource(move || {
            let backend = backend.clone();
            let session = session();
            async move {
                let Some(session) = session else { return };
                let start = ui.peek().tail.start;
                // A Stop or a new Start can land during any wait: then this
                // loop writes nothing more.
                let ours = {
                    let session = session.clone();
                    move || ui.peek().tail.holds(&session)
                };
                let mut step = Step::Wait;
                loop {
                    if step == Step::Wait {
                        tokio::time::sleep(POLL).await;
                    }
                    let read = backend.read_feed_events(&session, BATCH).await;
                    if !ours() {
                        return;
                    }
                    match read {
                        Ok(events) => {
                            let read = events.len();
                            {
                                let mut w = ui.write();
                                w.tail.error = None;
                                w.tail.receive(events);
                            }
                            // Commit only once the events are on screen, and
                            // never after an empty read. A commit this loop
                            // drops leaves the events to be read again, and
                            // `receive` shows each once.
                            let commit = match read {
                                0 => None,
                                _ => Some(backend.commit_feed_offsets(&session).await),
                            };
                            if !ours() {
                                return;
                            }
                            step = next_step(read, start, commit.as_ref());
                            if let Some(Err(e)) = commit {
                                let mut w = ui.write();
                                if step == Step::Stop {
                                    w.tail.stop();
                                    w.tail.error = Some(e.to_string());
                                    return;
                                }
                                w.tail.error = Some(format!(
                                    "The tail read events but could not commit its position: {e} It reads them again and shows each once."
                                ));
                            }
                        }
                        // The backend no longer holds this tail: stop here.
                        Err(e @ StudioError::Refused { .. }) => {
                            let mut w = ui.write();
                            w.tail.stop();
                            w.tail.error = Some(e.to_string());
                            return;
                        }
                        Err(e) => {
                            step = Step::Wait;
                            ui.write().tail.error = Some(format!(
                                "The tail could not read: {e} The events below are from before the error."
                            ));
                        }
                    }
                }
            }
        });
    }

    let state = resource_state(&retained);
    // A server without a history read answers `Unsupported`: the panel then
    // shows only what the tail read.
    let retained_events: Vec<FeedEvent> = if history {
        state.loaded().cloned().unwrap_or_default()
    } else {
        Vec::new()
    };
    let (tail, chosen_event) = {
        let u = ui.read();
        (u.tail.clone(), u.selected_event.clone())
    };
    let own_tail = selected.as_ref().is_some_and(|f| tail.is_for(&f.id));
    let shown_by_tail: &[FeedEvent] = if own_tail { &tail.shown } else { &[] };
    let events = displayed(shown_by_tail, &retained_events);
    let selected_event = chosen_event
        .filter(|id| events.iter().any(|e| &e.id == id))
        .or_else(|| events.first().map(|e| e.id.clone()));
    let running = own_tail && tail.running();
    let busy = ui.read().busy;
    let label = status_label(
        busy,
        running,
        own_tail && !tail.shown.is_empty(),
        own_tail && tail.paused,
        tail.held.len(),
    );
    let feed_name = selected
        .as_ref()
        .map(|f| f.name.clone())
        .unwrap_or_default();
    let export_text = export_jsonl(&events);
    let export_count = events.len();

    rsx! {
        div { class: "toolbar nowrap",
            label { class: "toolbar-select",
                span { class: "sr-only", "Feed" }
                select {
                    class: "select native",
                    "aria-label": "Feed",
                    onchange: {
                        let backend = backend.clone();
                        move |e| {
                            let (backend, id) = (backend.clone(), e.value());
                            spawn_forever(async move { feed_tasks::select(ui, backend, id).await });
                        }
                    },
                    for f in feeds.iter() {
                        option {
                            key: "{f.id}",
                            value: "{f.id}",
                            selected: selected_id.as_deref() == Some(f.id.as_str()),
                            "{f.name}"
                        }
                    }
                }
            }
            span { class: "status tail-status", role: "status",
                span { class: if running && !tail.paused { "status-dot ok" } else if running { "status-dot warn" } else { "status-dot idle" } }
                "{label}"
            }
            div { class: "toolbar-spacer" }
            if running {
                button {
                    class: "btn",
                    title: "Close Studio's session. {feed_name} keeps delivering.",
                    onclick: {
                        let backend = backend.clone();
                        move |_| {
                            if !feed_tasks::claim(ui, TailBusy::Stopping) { return; }
                            let backend = backend.clone();
                            spawn_forever(async move { feed_tasks::stop_claimed(ui, backend).await });
                        }
                    },
                    Ico { icon: Icon::Square, size: 16 }
                    "Stop tail"
                }
            } else {
                button {
                    class: "btn",
                    disabled: selected.is_none() || busy.is_some(),
                    title: "Open a Studio session on {feed_name}, starting after the newest change",
                    onclick: {
                        let backend = backend.clone();
                        let id = selected_id.clone();
                        move |_| {
                            let Some(id) = id.clone() else { return };
                            if !feed_tasks::claim(ui, TailBusy::Opening) { return; }
                            let backend = backend.clone();
                            spawn_forever(async move { feed_tasks::start_tail(ui, backend, id, TailStart::Now).await });
                        }
                    },
                    Ico { icon: Icon::Play, size: 16 }
                    "Start tail"
                }
                button {
                    class: "btn",
                    disabled: selected.is_none() || busy.is_some(),
                    title: "Open a Studio session on {feed_name}, starting at the oldest change the server still holds",
                    onclick: {
                        let backend = backend.clone();
                        let id = selected_id.clone();
                        move |_| {
                            let Some(id) = id.clone() else { return };
                            if !feed_tasks::claim(ui, TailBusy::Opening) { return; }
                            let backend = backend.clone();
                            spawn_forever(async move { feed_tasks::start_tail(ui, backend, id, TailStart::Oldest).await });
                        }
                    },
                    Ico { icon: Icon::History, size: 16 }
                    "Start from the oldest retained change"
                }
            }
            button {
                class: "btn",
                disabled: !running,
                title: if running { "Freeze this table. The session keeps reading and the feed keeps delivering." } else { "Start the tail to pause its display" },
                onclick: move |_| {
                    let mut w = ui.write();
                    if w.tail.paused {
                        w.tail.resume();
                    } else {
                        w.tail.paused = true;
                    }
                },
                if tail.paused {
                    Ico { icon: Icon::Play, size: 16 }
                    "Resume display"
                } else {
                    Ico { icon: Icon::Pause, size: 16 }
                    "Pause display"
                }
            }
            div { class: "anchor",
                button {
                    class: "btn",
                    "aria-haspopup": "menu",
                    "aria-expanded": "{export_open()}",
                    onclick: move |e| { e.stop_propagation(); export_open.set(!export_open()); },
                    Ico { icon: Icon::Download, size: 16 }
                    "Export"
                }
                if export_open() {
                    div {
                        class: "popover align-right",
                        role: "menu",
                        onclick: move |e| e.stop_propagation(),
                        onkeydown: move |e| { if e.key() == Key::Escape { export_open.set(false); } },
                        button {
                            class: "menu-item",
                            role: "menuitem",
                            disabled: export_count == 0,
                            onclick: {
                                let text = export_text.clone();
                                move |_| {
                                    copier.copy(text.clone());
                                    export_open.set(false);
                                    ui.write().notice = Some(Notice::ok(format!(
                                        "Copied {export_count} displayed events as JSON Lines."
                                    )));
                                }
                            },
                            Ico { icon: Icon::Copy, size: 16 }
                            "Copy displayed events ({export_count})"
                        }
                        button {
                            class: "menu-item",
                            role: "menuitem",
                            disabled: true,
                            title: "Exporting a retained range of the feed is not designed yet",
                            Ico { icon: Icon::History, size: 16 }
                            "Export a retained range…"
                        }
                        button {
                            class: "menu-item",
                            role: "menuitem",
                            disabled: true,
                            title: "Export jobs need a server transport that is not designed yet",
                            Ico { icon: Icon::Upload, size: 16 }
                            "Start a new export job…"
                        }
                    }
                }
            }
        }
        if own_tail && !history && !tail.opened_at.is_empty() {
            div { class: "insp-note tail-since", "{since_label(tail.start, &tail.opened_at)}" }
        }
        if let Some(e) = tail.error.clone() {
            div { class: "callout warn notice-line", role: "alert",
                Ico { icon: Icon::TriangleAlert, size: 16 }
                span { class: "notice-text", "{e}" }
            }
        }
        if history {
            AsyncView {
                loading: state.is_loading(),
                empty: state.is_empty() && shown_by_tail.is_empty(),
                error: state.error_message(),
                retriable: state.is_retriable(),
                on_retry: move |_| retained.restart(),
                empty_message: empty_label(true, running),
            }
        } else if events.is_empty() {
            div { class: "async-empty", "{empty_label(false, running)}" }
        }
        if !events.is_empty() {
            div { class: "dt-wrap",
                table { class: "dt",
                    thead {
                        tr {
                            th { "Received (UTC)" }
                            th { "Operation" }
                            th { "Record" }
                            if offers_delivery {
                                th { "Delivery" }
                            }
                        }
                    }
                    tbody {
                        for e in events.iter() {
                            {
                                let id = e.id.clone();
                                let is_selected = selected_event.as_deref() == Some(e.id.as_str());
                                rsx! {
                                    tr {
                                        key: "{e.id}",
                                        class: if is_selected { "clickable selected" } else { "clickable" },
                                        "aria-selected": "{is_selected}",
                                        tabindex: "0",
                                        onclick: {
                                            let id = id.clone();
                                            move |_| {
                                                let mut w = ui.write();
                                                w.selected_event = Some(id.clone());
                                                w.attempts_for_event = false;
                                            }
                                        },
                                        onkeydown: move |k| {
                                            if k.key() == Key::Enter {
                                                ui.write().selected_event = Some(id.clone());
                                            }
                                        },
                                        td { class: "mono", "{e.received_at}" }
                                        td { "{e.op.label()}" }
                                        td { class: "mono", "{e.record_id}" }
                                        if offers_delivery {
                                            match e.delivery {
                                                Some(d) => rsx! { td { StatusText { tone: d.tone(), text: d.label().to_string() } } },
                                                None => rsx! { td { class: "muted", "Not reported" } },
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
        div { class: "panel-footer note-footer",
            Ico { icon: Icon::Info, size: 16 }
            span {
                "Display pause does not stop delivery."
                if tail.skipped > 0 {
                    " {tail.skipped} events were not held while the display was paused."
                }
                if own_tail && tail.dropped > 0 {
                    " {tail.dropped} earlier events were read and are no longer shown. The panel keeps the newest {TAIL_LIMIT}."
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::MockConnectionService;
    use crate::services::feed_data::FeedData;

    #[tokio::test]
    async fn tail_events_sit_above_the_retained_ones_without_repeats() {
        let svc = MockConnectionService::ready();
        let retained = svc.recent_events("feed_01").await.expect("events");
        let session = svc
            .open_feed_session("feed_01", crate::models::feeds::TailStart::Now)
            .await
            .expect("session");
        let live = svc.read_feed_events(&session, 2).await.expect("read");
        let all = displayed(&live, &retained);
        assert_eq!(all.len(), 5);
        assert_eq!(all[0].id, live[0].id);
        // An event in both lists shows once.
        assert_eq!(displayed(&retained, &retained).len(), 3);
    }

    #[test]
    fn an_empty_tail_never_says_the_feed_has_no_events() {
        for running in [true, false] {
            let text = empty_label(false, running);
            assert!(!text.contains("no events"), "{text}");
            assert!(!text.contains("retained"), "{text}");
        }
        assert!(empty_label(false, true).starts_with("No new events yet"));
    }

    #[test]
    fn the_panel_says_where_the_tail_started() {
        let now = since_label(TailStart::Now, "13:40:04");
        assert!(now.starts_with("Showing changes since 13:40:04 UTC, when this tail opened."));
        assert!(now.contains("Studio does not show them"));
        assert!(since_label(TailStart::Oldest, "13:40:04").contains("oldest"));
    }

    /// After a read: stop when the backend ended the tail, read again at
    /// once after a full batch, and wait otherwise. A failed commit waits:
    /// the next read returns the same events.
    #[test]
    fn the_tail_stops_waits_or_reads_again_by_what_the_read_did() {
        let refused = || -> Result<(), StudioError> {
            Err(StudioError::Refused {
                reason: "ended".into(),
            })
        };
        let failed = || -> Result<(), StudioError> { Err(StudioError::NotConnected) };
        assert_eq!(next_step(BATCH, TailStart::Now, Some(&Ok(()))), Step::Again);
        assert_eq!(
            next_step(BATCH - 1, TailStart::Now, Some(&Ok(()))),
            Step::Wait
        );
        assert_eq!(next_step(0, TailStart::Now, None), Step::Wait);
        assert_eq!(
            next_step(BATCH, TailStart::Now, Some(&failed())),
            Step::Wait
        );
        assert_eq!(
            next_step(BATCH, TailStart::Now, Some(&refused())),
            Step::Stop
        );
        assert_eq!(
            next_step(1, TailStart::Oldest, Some(&refused())),
            Step::Stop
        );
        // From the oldest change, the backlog arrives at the poll's pace,
        // oldest first, where the user can watch it.
        assert_eq!(
            next_step(BATCH, TailStart::Oldest, Some(&Ok(()))),
            Step::Wait
        );
    }

    #[test]
    fn the_status_names_every_tail_state() {
        assert_eq!(status_label(None, true, true, false, 0), "Receiving…");
        assert_eq!(
            status_label(None, true, true, true, 4),
            "Display paused · 4 new"
        );
        assert_eq!(status_label(None, false, true, false, 0), "Tail stopped");
        assert_eq!(status_label(None, false, false, false, 0), "Not tailing");
        let opening = Some(TailBusy::Opening);
        assert_eq!(status_label(opening, false, true, false, 0), "Opening…");
        let stopping = Some(TailBusy::Stopping);
        assert_eq!(status_label(stopping, false, true, false, 0), "Stopping…");
    }
}
