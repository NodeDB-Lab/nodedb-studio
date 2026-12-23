//! Administration → Users & Sessions (`nodedb-auth`): search users,
//! ban/unban with reason & expiry, audited impersonation, and revoke sessions.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::components::async_view::{AsyncView, resource_state};
use crate::components::panel::{Panel, PanelSize, region_style};
use crate::models::auth::{AuthUserRow, BanUserRequest, ImpersonateRequest};
use crate::models::feeds::Tone;
use crate::routes::tabs::AdminTab;
use crate::services::backend::Backend;
use crate::state::admin::AdminUi;
use crate::state::auth_admin::parse_secs;
use crate::state::connection::Stamp;
use crate::state::events::feeds::Notice;
use crate::state::workspace::{Surface, Workspace};
use crate::views::events::common::{NoticeLine, StatusText};

const SURFACE: Surface = Surface::Admin(AdminTab::AuthUsers);
const SIDE_SIZE: PanelSize = PanelSize::width(380.0, 300.0, 620.0);

#[component]
pub fn AuthUsersTab() -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let conn = use_context::<Memo<Option<String>>>();
    let mut ui = use_context::<AdminUi>().auth_users;
    let layout = use_context::<Signal<Workspace>>();
    let epoch = use_memo(move || ui.read().epoch);
    let search_email = use_memo(move || ui.read().search_email.clone());
    let status_filter = use_memo(move || ui.read().status_filter.clone());

    let mut users_res = use_resource({
        let backend = backend.clone();
        move || {
            let backend = backend.clone();
            let _conn = conn();
            let _epoch = epoch();
            let email = search_email();
            let status = status_filter();
            async move {
                let email_opt = (!email.trim().is_empty()).then_some(email.trim().to_string());
                let status_opt = (!status.trim().is_empty()).then_some(status.trim().to_string());
                backend
                    .search_users(email_opt.as_deref(), status_opt.as_deref(), Some(100))
                    .await
            }
        }
    });

    let mut imp_res = use_resource({
        let backend = backend.clone();
        move || {
            let backend = backend.clone();
            let _conn = conn();
            let _epoch = epoch();
            async move { backend.active_impersonation().await }
        }
    });

    let state = resource_state(&users_res);
    let users = state.loaded().cloned().unwrap_or_default();
    let active_imp = resource_state(&imp_res).loaded().cloned().flatten();
    let u = ui.read().clone();
    let selected: Option<AuthUserRow> = u
        .selected_user_id
        .as_deref()
        .and_then(|id| users.iter().find(|r| r.id == id))
        .or_else(|| users.first())
        .cloned();
    let side_visible = layout.read().is_visible(SURFACE, "actions");
    let side_style = region_style(&layout.read(), SURFACE, "actions", SIDE_SIZE);

    let stop_imp = {
        let backend = backend.clone();
        move |_| {
            let backend = backend.clone();
            ui.write().busy = true;
            spawn_forever(async move {
                let res = backend.stop_impersonating().await;
                let mut w = ui.write();
                w.busy = false;
                match res {
                    Ok(()) => {
                        w.notice = Some(Notice::ok("Impersonation session ended."));
                        w.epoch += 1;
                    }
                    Err(e) => w.notice = Some(Notice::err(e.to_string())),
                }
            });
        }
    };

    rsx! {
        div { class: "ad-page",
            if let Some(grant) = active_imp {
                div { class: "callout warn", role: "alert",
                    strong { "AUDITED IMPERSONATION ACTIVE: " }
                    span {
                        "acting as {grant.target_label} (session {grant.session_id}, TTL {grant.expires_in_secs}s, reason: {grant.reason})"
                    }
                    button {
                        class: "btn sm",
                        r#type: "button",
                        disabled: u.busy,
                        onclick: stop_imp,
                        "Stop Impersonating"
                    }
                }
            }
            NoticeLine {
                notice: u.notice.clone(),
                on_dismiss: move |_| ui.write().notice = None,
            }
            div { class: "ad-split",
                Panel {
                    id: "users",
                    surface: SURFACE,
                    title: "Users & Sessions",
                    div { class: "row ad-toolbar",
                        input {
                            class: "input",
                            placeholder: "Filter by email...",
                            value: "{u.search_email}",
                            "aria-label": "Filter users by email",
                            oninput: move |e| ui.write().search_email = e.value(),
                        }
                        select {
                            class: "select native",
                            value: "{u.status_filter}",
                            "aria-label": "Filter users by status",
                            onchange: move |e| ui.write().status_filter = e.value(),
                            option { value: "", "All statuses" }
                            option { value: "active", "Active" }
                            option { value: "banned", "Banned" }
                        }
                        button {
                            class: "btn sm",
                            r#type: "button",
                            onclick: move |_| users_res.restart(),
                            "Refresh"
                        }
                    }
                    AsyncView {
                        loading: state.is_loading(),
                        empty: users.is_empty(),
                        error: state.error_message(),
                        retriable: state.is_retriable(),
                        empty_message: "No users matched. Adjust filters or configure an Auth Server operator token.".to_string(),
                        on_retry: move |_| {
                            users_res.restart();
                            imp_res.restart();
                        },
                    }
                    if !users.is_empty() {
                        table { class: "dt cl-table",
                            thead {
                                tr {
                                    th { "User" }
                                    th { "Status" }
                                    th { "Banned Until" }
                                }
                            }
                            tbody {
                                for row in users {
                                    tr {
                                        key: "{row.id}",
                                        class: if selected.as_ref().is_some_and(|s| s.id == row.id) { "selected" } else { "" },
                                        onclick: {
                                            let id = row.id.clone();
                                            move |_| ui.write().selected_user_id = Some(id.clone())
                                        },
                                        td {
                                            div { "{row.display_label()}" }
                                            div { class: "muted mono", "{row.id}" }
                                        }
                                        td {
                                            StatusText {
                                                tone: if row.is_banned() { Tone::Err } else { Tone::Ok },
                                                text: row.status.clone(),
                                            }
                                        }
                                        td { class: "mono",
                                            {row.banned_until.clone().unwrap_or_else(|| "—".to_string())}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if side_visible {
                    div { style: "{side_style}",
                        Panel {
                            id: "actions",
                            surface: SURFACE,
                            title: "User Actions",
                            match selected {
                                None => rsx! { p { class: "muted", "Select a user to manage bans, impersonation, or sessions." } },
                                Some(user) => {
                                    let user_id = user.id.clone();
                                    let is_banned = user.is_banned();
                                    let backend_ban = backend.clone();
                                    let backend_unban = backend.clone();
                                    let backend_imp = backend.clone();
                                    let backend_rev = backend.clone();
                                    rsx! {
                                        div { class: "ad-section",
                                            h4 { "{user.display_label()}" }
                                            p { class: "muted mono", "ID: {user.id}" }
                                            if let Some(reason) = &user.ban_reason {
                                                p { class: "muted", "Ban reason: {reason}" }
                                            }
                                        }
                                        div { class: "ad-section",
                                            h4 { "Ban / Unban" }
                                            input {
                                                class: "input",
                                                placeholder: "Reason (recorded in audit log)",
                                                value: "{u.ban_reason}",
                                                oninput: move |e| ui.write().ban_reason = e.value(),
                                            }
                                            input {
                                                class: "input mono",
                                                placeholder: "Duration secs (empty = indefinite)",
                                                value: "{u.ban_duration_secs}",
                                                oninput: move |e| ui.write().ban_duration_secs = e.value(),
                                            }
                                            div { class: "row",
                                                if is_banned {
                                                    button {
                                                        class: "btn sm",
                                                        r#type: "button",
                                                        disabled: u.busy,
                                                        onclick: {
                                                            let uid = user_id.clone();
                                                            move |_| {
                                                                let backend = backend_unban.clone();
                                                                let uid = uid.clone();
                                                                ui.write().busy = true;
                                                                spawn_forever(async move {
                                                                    let res = backend.unban_user(&uid).await;
                                                                    let mut w = ui.write();
                                                                    w.busy = false;
                                                                    match res {
                                                                        Ok(_) => {
                                                                            w.notice = Some(Notice::ok("User unbanned."));
                                                                            w.epoch += 1;
                                                                        }
                                                                        Err(e) => w.notice = Some(Notice::err(e.to_string())),
                                                                    }
                                                                });
                                                            }
                                                        },
                                                        "Unban User"
                                                    }
                                                } else {
                                                    button {
                                                        class: "btn sm danger",
                                                        r#type: "button",
                                                        disabled: u.busy,
                                                        onclick: {
                                                            let uid = user_id.clone();
                                                            move |_| {
                                                                let backend = backend_ban.clone();
                                                                let snap = ui.peek().clone();
                                                                let duration_secs = match parse_secs(&snap.ban_duration_secs, "Ban duration") {
                                                                    Ok(secs) => secs,
                                                                    Err(e) => {
                                                                        ui.write().notice = Some(Notice::err(e));
                                                                        return;
                                                                    }
                                                                };
                                                                let reason = (!snap.ban_reason.trim().is_empty())
                                                                    .then(|| snap.ban_reason.trim().to_string());
                                                                let req = BanUserRequest {
                                                                    user_id: uid.clone(),
                                                                    reason,
                                                                    duration_secs,
                                                                };
                                                                ui.write().busy = true;
                                                                spawn_forever(async move {
                                                                    let res = backend.ban_user(&req).await;
                                                                    let mut w = ui.write();
                                                                    w.busy = false;
                                                                    match res {
                                                                        Ok(_) => {
                                                                            w.notice = Some(Notice::ok("User banned and sessions revoked."));
                                                                            w.epoch += 1;
                                                                        }
                                                                        Err(e) => w.notice = Some(Notice::err(e.to_string())),
                                                                    }
                                                                });
                                                            }
                                                        },
                                                        "Ban User"
                                                    }
                                                }
                                                button {
                                                    class: "btn sm",
                                                    r#type: "button",
                                                    disabled: u.busy,
                                                    onclick: {
                                                        let uid = user_id.clone();
                                                        move |_| {
                                                            let backend = backend_rev.clone();
                                                            let uid = uid.clone();
                                                            ui.write().busy = true;
                                                            spawn_forever(async move {
                                                                let res = backend.revoke_member_sessions(&uid).await;
                                                                let mut w = ui.write();
                                                                w.busy = false;
                                                                match res {
                                                                    Ok(()) => {
                                                                        w.notice = Some(Notice::ok("Member sessions revoked."));
                                                                        w.epoch += 1;
                                                                    }
                                                                    Err(e) => w.notice = Some(Notice::err(e.to_string())),
                                                                }
                                                            });
                                                        }
                                                    },
                                                    "Revoke Sessions"
                                                }
                                            }
                                        }
                                        div { class: "ad-section",
                                            h4 { "Audited Impersonation" }
                                            p { class: "form-note", "Mints a short-lived non-refreshable session (max 900s) and writes an audit event." }
                                            input {
                                                class: "input",
                                                placeholder: "Audit reason (required)",
                                                value: "{u.impersonate_reason}",
                                                oninput: move |e| ui.write().impersonate_reason = e.value(),
                                            }
                                            input {
                                                class: "input mono",
                                                placeholder: "TTL seconds (default 900)",
                                                value: "{u.impersonate_ttl_secs}",
                                                oninput: move |e| ui.write().impersonate_ttl_secs = e.value(),
                                            }
                                            button {
                                                class: "btn sm primary",
                                                r#type: "button",
                                                disabled: u.busy || u.impersonate_reason.trim().is_empty(),
                                                onclick: {
                                                    let uid = user_id;
                                                    move |_| {
                                                        let backend = backend_imp.clone();
                                                        let snap = ui.peek().clone();
                                                        let ttl_secs = match parse_secs(&snap.impersonate_ttl_secs, "TTL") {
                                                            Ok(secs) => secs,
                                                            Err(e) => {
                                                                ui.write().notice = Some(Notice::err(e));
                                                                return;
                                                            }
                                                        };
                                                        let req = ImpersonateRequest {
                                                            user_id: uid.clone(),
                                                            reason: snap.impersonate_reason.trim().to_string(),
                                                            ttl_secs,
                                                        };
                                                        ui.write().busy = true;
                                                        let stamp = Stamp::session();
                                                        spawn_forever(async move {
                                                            let res = backend.impersonate_user(&req).await;
                                                            // The user disconnected meanwhile: no page lists this session.
                                                            if res.is_ok() && !stamp.live() {
                                                                if let Err(e) = backend.stop_impersonating().await {
                                                                    tracing::warn!("an impersonation session stays open until its time limit: {e}");
                                                                }
                                                                return;
                                                            }
                                                            let mut w = ui.write();
                                                            w.busy = false;
                                                            match res {
                                                                Ok(grant) => {
                                                                    w.notice = Some(Notice::ok(format!(
                                                                        "Impersonating {} (session {}).",
                                                                        grant.target_label, grant.session_id
                                                                    )));
                                                                    w.epoch += 1;
                                                                }
                                                                Err(e) => w.notice = Some(Notice::err(e.to_string())),
                                                            }
                                                        });
                                                    }
                                                },
                                                "Impersonate"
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
}
