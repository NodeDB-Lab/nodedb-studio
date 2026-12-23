//! Administration → Ops & Delivery (`nodedb-auth`): DLQ channel tabs with
//! inspect & replay, cross-tenant audit explorer, KEK key rewrap trigger &
//! summary, and internal `/metrics` health cards.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::components::async_view::{AsyncView, resource_state};
use crate::components::panel::Panel;
use crate::models::auth::{AuthAuditQuery, DlqChannel};
use crate::routes::tabs::AdminTab;
use crate::services::backend::Backend;
use crate::state::admin::AdminUi;
use crate::state::events::feeds::Notice;
use crate::state::workspace::Surface;
use crate::views::events::common::NoticeLine;

const SURFACE: Surface = Surface::Admin(AdminTab::AuthOps);

fn fmt_metric(v: Option<f64>) -> String {
    v.map(|n| format!("{n:.0}"))
        .unwrap_or_else(|| "—".to_string())
}

#[component]
pub fn AuthOpsTab() -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let conn = use_context::<Memo<Option<String>>>();
    let mut ui = use_context::<AdminUi>().auth_ops;
    let epoch = use_memo(move || ui.read().epoch);
    let channel = use_memo(move || ui.read().channel);
    let audit_org = use_memo(move || ui.read().audit_org_id.clone());
    let audit_actor = use_memo(move || ui.read().audit_actor_id.clone());
    let audit_action = use_memo(move || ui.read().audit_action.clone());

    let mut dlq_res = use_resource({
        let backend = backend.clone();
        move || {
            let backend = backend.clone();
            let _conn = conn();
            let _epoch = epoch();
            let ch = channel();
            async move { backend.list_dlq(ch, Some(100)).await }
        }
    });
    let mut audit_res = use_resource({
        let backend = backend.clone();
        move || {
            let backend = backend.clone();
            let _conn = conn();
            let _epoch = epoch();
            let org_id = audit_org();
            let actor_id = audit_actor();
            let action = audit_action();
            async move {
                backend
                    .search_audit(&AuthAuditQuery {
                        org_id: (!org_id.trim().is_empty()).then_some(org_id.trim().to_string()),
                        actor_id: (!actor_id.trim().is_empty())
                            .then_some(actor_id.trim().to_string()),
                        action: (!action.trim().is_empty()).then_some(action.trim().to_string()),
                        limit: Some(100),
                    })
                    .await
            }
        }
    });
    let mut metrics_res = use_resource({
        let backend = backend.clone();
        move || {
            let backend = backend.clone();
            let _conn = conn();
            let _epoch = epoch();
            async move { backend.metrics_summary().await }
        }
    });

    let u = ui.read().clone();
    let dlq_state = resource_state(&dlq_res);
    let dlq_entries = dlq_state.loaded().cloned().unwrap_or_default();
    let audit_state = resource_state(&audit_res);
    let audit_entries = audit_state.loaded().cloned().unwrap_or_default();
    let metrics = resource_state(&metrics_res).loaded().cloned();

    let on_rewrap = {
        let backend = backend.clone();
        move |_| {
            let backend = backend.clone();
            ui.write().busy = true;
            spawn_forever(async move {
                let res = backend.rewrap_keys().await;
                let mut w = ui.write();
                w.busy = false;
                match res {
                    Ok(report) => {
                        w.notice = Some(Notice::ok(format!(
                            "Rewrapped {} row(s) onto KEK v{}.",
                            report.total_rewrapped, report.target_version
                        )));
                        w.last_rewrap = Some(report);
                        w.epoch += 1;
                    }
                    Err(e) => w.notice = Some(Notice::err(e.to_string())),
                }
            });
        }
    };

    rsx! {
        div { class: "ad-page",
            NoticeLine {
                notice: u.notice.clone(),
                on_dismiss: move |_| ui.write().notice = None,
            }
            Panel {
                id: "health",
                surface: SURFACE,
                title: "KEK Key Rewrap & Metrics",
                div { class: "row ad-toolbar",
                    button {
                        class: "btn sm primary",
                        r#type: "button",
                        disabled: u.busy,
                        onclick: on_rewrap,
                        "Rewrap Keys to Active KEK"
                    }
                    button {
                        class: "btn sm",
                        r#type: "button",
                        onclick: move |_| metrics_res.restart(),
                        "Scrape /metrics"
                    }
                }
                if let Some(r) = u.last_rewrap.clone() {
                    div { class: "ad-section",
                        p { "Target KEK v{r.target_version} — total rewrapped: {r.total_rewrapped}" }
                        div { class: "mono muted",
                            for (col, count) in r.by_collection {
                                span { key: "{col}", "{col}: {count}  " }
                            }
                        }
                    }
                }
                match metrics {
                    None => rsx! { p { class: "muted", "No /metrics summary loaded (configure internal Metrics URL if unavailable)." } },
                    Some(m) => rsx! {
                        div { class: "row",
                            div { class: "stat-card", span { class: "muted", "Requests" } strong { "{fmt_metric(m.http_requests_total)}" } }
                            div { class: "stat-card", span { class: "muted", "HTTP Errors" } strong { "{fmt_metric(m.http_errors_total)}" } }
                            div { class: "stat-card", span { class: "muted", "Auth Failures" } strong { "{fmt_metric(m.auth_failures_total)}" } }
                            div { class: "stat-card", span { class: "muted", "Active Sessions" } strong { "{fmt_metric(m.active_sessions)}" } }
                            div { class: "stat-card", span { class: "muted", "DLQ Depth" } strong { "{fmt_metric(m.dlq_depth)}" } }
                            div { class: "stat-card", span { class: "muted", "Lines" } strong { "{m.raw_line_count}" } }
                        }
                    }
                }
            }
            Panel {
                id: "dlq",
                surface: SURFACE,
                title: "Dead-Letter Queues & Audit Log",
                div { class: "row ad-toolbar",
                    for ch in DlqChannel::ALL {
                        button {
                            key: "{ch.as_str()}",
                            class: if u.channel == *ch { "btn sm primary" } else { "btn sm" },
                            r#type: "button",
                            onclick: {
                                let ch = *ch;
                                move |_| ui.write().channel = ch
                            },
                            "{ch.label()}"
                        }
                    }
                }
                AsyncView {
                    loading: dlq_state.is_loading(),
                    empty: dlq_entries.is_empty(),
                    error: dlq_state.error_message(),
                    retriable: dlq_state.is_retriable(),
                    empty_message: "No dead-lettered deliveries in this channel.".to_string(),
                    on_retry: move |_| dlq_res.restart(),
                }
                if !dlq_entries.is_empty() {
                    table { class: "dt cl-table",
                        thead { tr { th { "ID" } th { "Kind" } th { "Attempts" } th { "Last Error" } th { "" } } }
                        tbody {
                            for entry in dlq_entries {
                                tr { key: "{entry.id}",
                                    td { class: "mono", "{entry.id}" }
                                    td { class: "mono", "{entry.kind}" }
                                    td { "{entry.attempts}" }
                                    td {
                                        {entry.last_error.clone().unwrap_or_else(|| "—".to_string())}
                                    }
                                    td {
                                        button {
                                            class: "btn sm",
                                            r#type: "button",
                                            disabled: u.busy,
                                            onclick: {
                                                let backend = backend.clone();
                                                let ch = u.channel;
                                                let id = entry.id.clone();
                                                move |_| {
                                                    let backend = backend.clone();
                                                    let id = id.clone();
                                                    ui.write().busy = true;
                                                    spawn_forever(async move {
                                                        let res = backend.replay_dlq(ch, &id).await;
                                                        let mut w = ui.write();
                                                        w.busy = false;
                                                        match res {
                                                            Ok(r) => {
                                                                w.notice = Some(Notice::ok(format!(
                                                                    "Replayed {} {} ({}).",
                                                                    r.channel, r.id, r.status
                                                                )));
                                                                w.epoch += 1;
                                                            }
                                                            Err(e) => w.notice = Some(Notice::err(e.to_string())),
                                                        }
                                                    });
                                                }
                                            },
                                            "Replay"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "ad-section",
                    h4 { "Cross-Tenant Audit Log" }
                    div { class: "row ad-toolbar",
                        input {
                            class: "input mono",
                            placeholder: "org_id",
                            value: "{u.audit_org_id}",
                            oninput: move |e| ui.write().audit_org_id = e.value(),
                        }
                        input {
                            class: "input mono",
                            placeholder: "actor_id",
                            value: "{u.audit_actor_id}",
                            oninput: move |e| ui.write().audit_actor_id = e.value(),
                        }
                        input {
                            class: "input mono",
                            placeholder: "action",
                            value: "{u.audit_action}",
                            oninput: move |e| ui.write().audit_action = e.value(),
                        }
                        button {
                            class: "btn sm",
                            r#type: "button",
                            onclick: move |_| audit_res.restart(),
                            "Refresh"
                        }
                    }
                    AsyncView {
                        loading: audit_state.is_loading(),
                        empty: audit_entries.is_empty(),
                        error: audit_state.error_message(),
                        retriable: audit_state.is_retriable(),
                        empty_message: "No audit events. Adjust filters to inspect operator audit events.".to_string(),
                        on_retry: move |_| audit_res.restart(),
                    }
                    if !audit_entries.is_empty() {
                        table { class: "dt cl-table",
                            thead { tr { th { "Time" } th { "Actor" } th { "Action" } th { "Outcome" } th { "Org" } } }
                            tbody {
                                for ev in audit_entries {
                                    tr { key: "{ev.id}",
                                        td { class: "mono", "{ev.occurred_at}" }
                                        td { class: "mono", "{ev.actor_key}" }
                                        td { class: "mono", "{ev.action}" }
                                        td { "{ev.outcome}" }
                                        td { class: "mono",
                                            {ev.org_id.clone().unwrap_or_else(|| "—".to_string())}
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
}
