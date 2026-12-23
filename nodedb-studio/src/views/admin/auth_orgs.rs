//! Administration → Orgs & RBAC (`nodedb-auth`): organizations, members,
//! custom roles, DNS domain verification, SAML/OIDC SSO summary, and SCIM
//! tokens (one-time plaintext display in ephemeral state, cleared on dismiss).

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::components::async_view::{AsyncView, resource_state};
use crate::components::confirm_button::ConfirmButton;
use crate::components::panel::Panel;
use crate::models::auth::{CreateRoleRequest, CreateScimTokenRequest};
use crate::models::feeds::Tone;
use crate::routes::tabs::AdminTab;
use crate::services::backend::Backend;
use crate::state::admin::AdminUi;
use crate::state::auth_admin::{MintedScim, parse_secs};
use crate::state::events::feeds::Notice;
use crate::state::workspace::Surface;
use crate::views::admin::auth_orgs_sso::AuthOrgsSsoSection;
use crate::views::events::common::{NoticeLine, StatusText};

const SURFACE: Surface = Surface::Admin(AdminTab::AuthOrgs);

#[component]
pub fn AuthOrgsTab() -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let conn = use_context::<Memo<Option<String>>>();
    let mut ui = use_context::<AdminUi>().auth_orgs;
    let mut shown_once = use_context::<MintedScim>().0;
    let epoch = use_memo(move || ui.read().epoch);
    let slug_filter = use_memo(move || ui.read().slug_filter.clone());
    let mut orgs_res = use_resource({
        let backend = backend.clone();
        move || {
            let backend = backend.clone();
            let _conn = conn();
            let _epoch = epoch();
            let slug = slug_filter();
            async move {
                let s = (!slug.trim().is_empty()).then_some(slug.trim().to_string());
                backend.search_orgs(s.as_deref(), Some(50)).await
            }
        }
    });
    let members_res = use_resource({
        let backend = backend.clone();
        move || {
            let backend = backend.clone();
            let _conn = conn();
            let _epoch = epoch();
            async move { backend.org_members().await }
        }
    });
    let roles_res = use_resource({
        let backend = backend.clone();
        move || {
            let backend = backend.clone();
            let _conn = conn();
            let _epoch = epoch();
            async move { backend.list_roles().await }
        }
    });
    let sso_res = use_resource({
        let backend = backend.clone();
        move || {
            let backend = backend.clone();
            let _conn = conn();
            let _epoch = epoch();
            async move { backend.list_sso().await }
        }
    });
    let scim_res = use_resource({
        let backend = backend.clone();
        move || {
            let backend = backend.clone();
            let _conn = conn();
            let _epoch = epoch();
            async move { backend.list_scim_tokens().await }
        }
    });

    let u = ui.read().clone();
    let orgs_state = resource_state(&orgs_res);
    let orgs = orgs_state.loaded().cloned().unwrap_or_default();
    let members = resource_state(&members_res)
        .loaded()
        .cloned()
        .unwrap_or_default();
    let roles = resource_state(&roles_res)
        .loaded()
        .cloned()
        .unwrap_or_default();
    let sso = resource_state(&sso_res)
        .loaded()
        .cloned()
        .unwrap_or_default();
    let scim_tokens = resource_state(&scim_res)
        .loaded()
        .cloned()
        .unwrap_or_default();

    let members_error = resource_state(&members_res).error_message();
    let roles_error = resource_state(&roles_res).error_message();
    let sso_error = resource_state(&sso_res).error_message();
    let scim_error = resource_state(&scim_res).error_message();

    let on_verify_domain = {
        let backend = backend.clone();
        move |_| {
            let backend = backend.clone();
            ui.write().busy = true;
            spawn_forever(async move {
                let res = backend.verify_domain().await;
                let mut w = ui.write();
                w.busy = false;
                match res {
                    Ok(dom) => {
                        w.notice = Some(Notice::ok(format!(
                            "Domain {} verified: {}.",
                            dom.domain, dom.verified
                        )));
                        w.epoch += 1;
                    }
                    Err(e) => w.notice = Some(Notice::err(e.to_string())),
                }
            });
        }
    };

    let on_create_role = {
        let backend = backend.clone();
        move |_| {
            let backend = backend.clone();
            let snap = ui.peek().clone();
            let perms: Vec<String> = snap
                .new_role_perms
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            let req = CreateRoleRequest {
                name: snap.new_role_name.trim().to_string(),
                description: (!snap.new_role_desc.trim().is_empty())
                    .then(|| snap.new_role_desc.trim().to_string()),
                permissions: perms,
            };
            ui.write().busy = true;
            spawn_forever(async move {
                let res = backend.create_role(&req).await;
                let mut w = ui.write();
                w.busy = false;
                match res {
                    Ok(role) => {
                        w.new_role_name.clear();
                        w.new_role_desc.clear();
                        w.new_role_perms.clear();
                        w.notice = Some(Notice::ok(format!("Created role `{}`.", role.name)));
                        w.epoch += 1;
                    }
                    Err(e) => w.notice = Some(Notice::err(e.to_string())),
                }
            });
        }
    };

    let on_create_scim = {
        let backend = backend.clone();
        move |_| {
            let backend = backend.clone();
            let snap = ui.peek().clone();
            let expires_in_secs = match parse_secs(&snap.new_scim_ttl_secs, "TTL") {
                Ok(secs) => secs,
                Err(e) => {
                    ui.write().notice = Some(Notice::err(e));
                    return;
                }
            };
            let permissions: Vec<String> = snap
                .new_scim_perms
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            let permissions = if permissions.is_empty() {
                vec!["scim:read".into(), "scim:write".into()]
            } else {
                permissions
            };
            let minted_on = conn.peek().clone().unwrap_or_default();
            let req = CreateScimTokenRequest {
                name: snap.new_scim_name.trim().to_string(),
                permissions,
                expires_in_secs,
            };
            ui.write().busy = true;
            spawn_forever(async move {
                let res = backend.create_scim_token(&req).await;
                let mut w = ui.write();
                w.busy = false;
                match res {
                    Ok(minted) => {
                        w.new_scim_name.clear();
                        w.new_scim_perms.clear();
                        w.new_scim_ttl_secs.clear();
                        w.notice = Some(Notice::ok(
                            "SCIM token minted. Copy the secret now: it is shown once.",
                        ));
                        shown_once.set(Some((minted_on, minted)));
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
            if let Some((minted_on, minted)) = shown_once.read().clone() {
                div { class: "callout warn", role: "alert",
                    strong { "Secret of SCIM token {minted.scim_token.name} on {minted_on} (shown once): " }
                    code { class: "mono", "{minted.token.expose()}" }
                    button {
                        class: "btn sm",
                        r#type: "button",
                        onclick: move |_| shown_once.set(None),
                        "Dismiss & Clear"
                    }
                }
            }
            Panel {
                id: "orgs",
                surface: SURFACE,
                title: "Organizations & Domain",
                div { class: "row ad-toolbar",
                    input {
                        class: "input",
                        placeholder: "Filter by slug...",
                        value: "{u.slug_filter}",
                        oninput: move |e| ui.write().slug_filter = e.value(),
                    }
                    button {
                        class: "btn sm",
                        r#type: "button",
                        disabled: u.busy,
                        onclick: on_verify_domain,
                        "Verify Current Org Domain"
                    }
                }
                AsyncView {
                    loading: orgs_state.is_loading(),
                    empty: orgs.is_empty(),
                    error: orgs_state.error_message(),
                    retriable: orgs_state.is_retriable(),
                    empty_message: "No organizations found. Configure an Auth Server operator token to search organizations.".to_string(),
                    on_retry: move |_| orgs_res.restart(),
                }
                if !orgs.is_empty() {
                    table { class: "dt cl-table",
                        thead {
                            tr {
                                th { "Name" }
                                th { "Slug" }
                                th { "Domain" }
                                th { "Verified" }
                            }
                        }
                        tbody {
                            for org in orgs {
                                tr { key: "{org.id}",
                                    td { "{org.name}" }
                                    td { class: "mono", "{org.slug}" }
                                    td { class: "mono",
                                        {org.domain.clone().unwrap_or_else(|| "—".to_string())}
                                    }
                                    td {
                                        StatusText {
                                            tone: if org.domain_verified_at.is_some() { Tone::Ok } else { Tone::Warn },
                                            text: if org.domain_verified_at.is_some() { "verified".to_string() } else { "unverified".to_string() },
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Panel {
                id: "rbac",
                surface: SURFACE,
                title: "Members, Roles, SSO & SCIM",
                div { class: "ad-section",
                    h4 { "Members" }
                    if let Some(e) = members_error {
                        p { class: "err-text", role: "alert", "Members were not read: {e}" }
                    }
                    table { class: "dt cl-table",
                        thead { tr { th { "User" } th { "Roles" } th { "MFA" } } }
                        tbody {
                            for m in members {
                                {
                                    let label = m.email.clone().or(m.name.clone()).unwrap_or_else(|| m.user_id.clone());
                                    let roles_text = m.roles.join(", ");
                                    let mfa = if m.mfa_enabled { "on" } else { "off" };
                                    rsx! {
                                        tr { key: "{m.user_id}",
                                            td { "{label}" }
                                            td { class: "mono", "{roles_text}" }
                                            td { "{mfa}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "ad-section",
                    h4 { "Roles" }
                    if let Some(e) = roles_error {
                        p { class: "err-text", role: "alert", "Roles were not read: {e}" }
                    }
                    div { class: "row ad-toolbar",
                        input {
                            class: "input",
                            placeholder: "Role name",
                            value: "{u.new_role_name}",
                            oninput: move |e| ui.write().new_role_name = e.value(),
                        }
                        input {
                            class: "input mono",
                            placeholder: "Permissions (comma-separated)",
                            value: "{u.new_role_perms}",
                            oninput: move |e| ui.write().new_role_perms = e.value(),
                        }
                        button {
                            class: "btn sm primary",
                            r#type: "button",
                            disabled: u.busy || u.new_role_name.trim().is_empty(),
                            onclick: on_create_role,
                            "Create Role"
                        }
                    }
                    table { class: "dt cl-table",
                        thead { tr { th { "Role" } th { "Permissions" } th { "" } } }
                        tbody {
                            for role in roles {
                                tr { key: "{role.id}",
                                    td { class: "mono", "{role.name}" }
                                    td { class: "mono", {role.permissions.join(", ")} }
                                    td {
                                        if !role.built_in {
                                            ConfirmButton {
                                                label: "Delete",
                                                warning: format!("Delete role `{}`? Members lose its permissions.", role.name),
                                                disabled: u.busy,
                                                onconfirm: {
                                                    let backend = backend.clone();
                                                    let rid = role.id.clone();
                                                    move |_| {
                                                        let backend = backend.clone();
                                                        let rid = rid.clone();
                                                        ui.write().busy = true;
                                                        spawn_forever(async move {
                                                            let res = backend.delete_role(&rid).await;
                                                            let mut w = ui.write();
                                                            w.busy = false;
                                                            match res {
                                                                Ok(()) => {
                                                                    w.notice = Some(Notice::ok("Role deleted."));
                                                                    w.epoch += 1;
                                                                }
                                                                Err(e) => w.notice = Some(Notice::err(e.to_string())),
                                                            }
                                                        });
                                                    }
                                                },
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                AuthOrgsSsoSection { sso, error: sso_error, ui }
                div { class: "ad-section",
                    h4 { "SCIM Tokens" }
                    if let Some(e) = scim_error {
                        p { class: "err-text", role: "alert", "SCIM tokens were not read: {e}" }
                    }
                    div { class: "row ad-toolbar",
                        input {
                            class: "input",
                            placeholder: "Token label",
                            value: "{u.new_scim_name}",
                            oninput: move |e| ui.write().new_scim_name = e.value(),
                        }
                        input {
                            class: "input mono",
                            placeholder: "scim:read,scim:write",
                            value: "{u.new_scim_perms}",
                            oninput: move |e| ui.write().new_scim_perms = e.value(),
                        }
                        input {
                            class: "input mono",
                            placeholder: "TTL secs (optional)",
                            value: "{u.new_scim_ttl_secs}",
                            oninput: move |e| ui.write().new_scim_ttl_secs = e.value(),
                        }
                        button {
                            class: "btn sm primary",
                            r#type: "button",
                            // A new secret would replace one not copied yet.
                            disabled: u.busy || shown_once.read().is_some() || u.new_scim_name.trim().is_empty(),
                            onclick: on_create_scim,
                            "Mint SCIM Token"
                        }
                    }
                    table { class: "dt cl-table",
                        thead { tr { th { "Name" } th { "Prefix" } th { "State" } th { "" } } }
                        tbody {
                            for tok in scim_tokens {
                                tr { key: "{tok.id}",
                                    td { "{tok.name}" }
                                    td { class: "mono", "{tok.prefix}" }
                                    td {
                                        if tok.revoked_at.is_some() { "revoked" } else { "active" }
                                    }
                                    td {
                                        if tok.revoked_at.is_none() {
                                            ConfirmButton {
                                                label: "Revoke",
                                                warning: format!("Revoke `{}`? A directory that uses it stops syncing.", tok.name),
                                                disabled: u.busy,
                                                onconfirm: {
                                                    let backend = backend.clone();
                                                    let tid = tok.id.clone();
                                                    move |_| {
                                                        let backend = backend.clone();
                                                        let tid = tid.clone();
                                                        ui.write().busy = true;
                                                        spawn_forever(async move {
                                                            let res = backend.revoke_scim_token(&tid).await;
                                                            let mut w = ui.write();
                                                            w.busy = false;
                                                            match res {
                                                                Ok(()) => {
                                                                    w.notice = Some(Notice::ok("SCIM token revoked."));
                                                                    w.epoch += 1;
                                                                }
                                                                Err(e) => w.notice = Some(Notice::err(e.to_string())),
                                                            }
                                                        });
                                                    }
                                                },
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
