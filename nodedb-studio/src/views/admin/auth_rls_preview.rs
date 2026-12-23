//! Administration → RLS Preview (`nodedb-auth`): pick User + Org + Collection
//! to inspect exact `$auth.*` claim JSON (highlighting `None` fail-closed fields).
//! Live row inspection NEVER auto-runs — requires explicit click on
//! "Run Audited Impersonated Preview".

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::components::async_view::resource_state;
use crate::components::panel::Panel;
use crate::models::auth::RlsPreviewRequest;
use crate::routes::tabs::AdminTab;
use crate::services::backend::Backend;
use crate::state::admin::AdminUi;
use crate::state::events::feeds::Notice;
use crate::state::workspace::Surface;
use crate::views::events::common::NoticeLine;

const SURFACE: Surface = Surface::Admin(AdminTab::AuthRlsPreview);

#[component]
pub fn AuthRlsPreviewTab() -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let conn = use_context::<Memo<Option<String>>>();
    let mut ui = use_context::<AdminUi>().auth_rls;
    let epoch = use_memo(move || ui.read().epoch);

    let users_res = use_resource({
        let backend = backend.clone();
        move || {
            let backend = backend.clone();
            let _conn = conn();
            let _epoch = epoch();
            async move { backend.search_users(None, None, Some(100)).await }
        }
    });
    let orgs_res = use_resource({
        let backend = backend.clone();
        move || {
            let backend = backend.clone();
            let _conn = conn();
            let _epoch = epoch();
            async move { backend.search_orgs(None, Some(100)).await }
        }
    });

    let users = resource_state(&users_res)
        .loaded()
        .cloned()
        .unwrap_or_default();
    let orgs = resource_state(&orgs_res)
        .loaded()
        .cloned()
        .unwrap_or_default();
    let u = ui.read().clone();

    let run_preview = {
        let backend = backend.clone();
        move |execute_live: bool| {
            let backend = backend.clone();
            let snap = ui.peek().clone();
            let user_id = if snap.user_id.trim().is_empty() {
                users.first().map(|x| x.id.clone()).unwrap_or_default()
            } else {
                snap.user_id.trim().to_string()
            };
            if user_id.is_empty() {
                ui.write().notice = Some(Notice::err("Select a user first."));
                return;
            }
            let org_id = (!snap.org_id.trim().is_empty()).then(|| snap.org_id.trim().to_string());
            let collection = snap.collection.trim().to_string();
            let audit_reason = (!snap.audit_reason.trim().is_empty())
                .then(|| snap.audit_reason.trim().to_string());
            let req = RlsPreviewRequest {
                user_id,
                org_id,
                collection,
                execute_live,
                audit_reason,
            };
            ui.write().busy = true;
            spawn_forever(async move {
                let res = backend.preview_rls(&req).await;
                let mut w = ui.write();
                w.busy = false;
                match res {
                    Ok(preview) => {
                        w.notice = Some(Notice::ok(if preview.executed_live {
                            "Audited impersonated preview completed."
                        } else {
                            "Claim JSON built without impersonation or database read."
                        }));
                        w.last_result = Some(preview);
                    }
                    Err(e) => w.notice = Some(Notice::err(e.to_string())),
                }
            });
        }
    };

    let mut run_claims_only = run_preview.clone();
    let mut run_live = run_preview;

    rsx! {
        div { class: "ad-page",
            NoticeLine {
                notice: u.notice.clone(),
                on_dismiss: move |_| ui.write().notice = None,
            }
            Panel {
                id: "claims",
                surface: SURFACE,
                title: "Exact $auth.* Claim Preview",
                div { class: "ad-toolbar",
                    input {
                        class: "input mono",
                        placeholder: "User ID (e.g. usr_hana)",
                        value: "{u.user_id}",
                        oninput: move |e| ui.write().user_id = e.value(),
                    }
                    input {
                        class: "input mono",
                        placeholder: "Org ID (optional)",
                        value: "{u.org_id}",
                        oninput: move |e| ui.write().org_id = e.value(),
                    }
                    input {
                        class: "input mono",
                        placeholder: "Collection (e.g. orders)",
                        value: "{u.collection}",
                        oninput: move |e| ui.write().collection = e.value(),
                    }
                    input {
                        class: "input",
                        placeholder: "Audit reason (optional)",
                        value: "{u.audit_reason}",
                        oninput: move |e| ui.write().audit_reason = e.value(),
                    }
                }
                if !orgs.is_empty() {
                    p { class: "muted mono",
                        "Orgs: "
                        for o in orgs {
                            span { key: "{o.id}", "{o.id} ({o.slug})  " }
                        }
                    }
                }
                div { class: "ad-row",
                    button {
                        class: "btn sm",
                        r#type: "button",
                        disabled: u.busy,
                        onclick: move |_| run_claims_only(false),
                        "Build Claim JSON (No Side Effects)"
                    }
                    button {
                        class: "btn sm primary",
                        r#type: "button",
                        disabled: u.busy || u.collection.trim().is_empty(),
                        onclick: move |_| run_live(true),
                        "Run Audited Impersonated Preview"
                    }
                }
                p { class: "form-note",
                    "Live preview never auto-runs. Clicking \"Run Audited Impersonated Preview\" mints a short-lived impersonation token, runs `SELECT * FROM <collection> LIMIT 25` via a transient bearer connection, and closes the session immediately."
                }
                if let Some(preview) = u.last_result.clone() {
                    for warning in preview.warnings {
                        div { key: "{warning}", class: "ad-banner warn", role: "alert", "{warning}" }
                    }
                    if !preview.none_fields.is_empty() {
                        div { class: "ad-banner warn",
                            strong { "Fail-closed (None) fields: " }
                            span { class: "mono", {preview.none_fields.join(", ")} }
                        }
                    }
                    pre { class: "code-block mono", "{preview.claims_json}" }
                }
            }
            Panel {
                id: "rows",
                surface: SURFACE,
                title: "Live Visible Rows",
                match u.last_result {
                    Some(preview) if preview.executed_live => rsx! {
                        if let Some(note) = preview.audit_note {
                            p { class: "muted mono", "{note}" }
                        }
                        if preview.rows.is_empty() {
                            p { class: "muted", "Zero rows visible under these claims." }
                        } else {
                            table { class: "data-table",
                                thead {
                                    tr {
                                        for col in preview.columns {
                                            th { key: "{col}", "{col}" }
                                        }
                                    }
                                }
                                tbody {
                                    for (idx, row) in preview.rows.iter().enumerate() {
                                        tr { key: "r{idx}",
                                            for (cidx, cell) in row.cells.iter().enumerate() {
                                                td { key: "c{idx}_{cidx}", class: "mono", "{cell}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    _ => rsx! {
                        p { class: "muted", "Click \"Run Audited Impersonated Preview\" above to query visible rows." }
                    },
                }
            }
        }
    }
}
