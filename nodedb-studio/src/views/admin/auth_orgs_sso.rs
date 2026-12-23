//! Sub-component for editable SAML 2.0 and OIDC SSO management inside
//! `Administration → Orgs & RBAC`.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::components::confirm_button::ConfirmButton;
use crate::models::admin::password::Secret;
use crate::models::auth::{
    AuthSsoConnection, CreateOidcConnectionRequest, CreateSamlConnectionRequest,
};
use crate::services::backend::Backend;
use crate::state::auth_admin::{AuthOrgsUi, OidcForm, SamlForm};
use crate::state::events::feeds::Notice;

#[component]
pub fn AuthOrgsSsoSection(
    sso: Vec<AuthSsoConnection>,
    error: Option<String>,
    mut ui: Signal<AuthOrgsUi>,
) -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let busy = ui.read().busy;

    let mut mode = use_signal(|| "saml");
    let SamlForm {
        name,
        entity_id,
        sso_url,
        cert_pem,
        email_attr,
    } = ui.read().saml.clone();
    let OidcForm {
        slug,
        display_name,
        issuer,
        client_id,
        client_secret,
        scopes,
    } = ui.read().oidc.clone();

    let on_create_saml = {
        let backend = backend.clone();
        move |_| {
            let backend = backend.clone();
            let sent = ui.peek().saml.clone();
            let cert = sent.cert_pem.trim().to_string();
            let email_attr = sent.email_attr.trim().to_string();
            let req = CreateSamlConnectionRequest {
                name: sent.name.trim().to_string(),
                idp_entity_id: sent.entity_id.trim().to_string(),
                idp_sso_url: sent.sso_url.trim().to_string(),
                idp_certificates_pem: if cert.is_empty() {
                    Vec::new()
                } else {
                    vec![cert]
                },
                attribute_email: (!email_attr.is_empty()).then_some(email_attr),
                attribute_name: None,
                enabled: true,
            };
            ui.write().busy = true;
            spawn_forever(async move {
                let res = backend.create_saml_connection(&req).await;
                let mut w = ui.write();
                w.busy = false;
                match res {
                    Ok(conn) => {
                        // Text typed while the server answered stays.
                        if w.saml == sent {
                            w.saml = SamlForm::default();
                        }
                        w.notice = Some(Notice::ok(format!(
                            "Created SAML connection `{}`.",
                            conn.label
                        )));
                        w.epoch += 1;
                    }
                    Err(e) => w.notice = Some(Notice::err(e.to_string())),
                }
            });
        }
    };

    let on_create_oidc = {
        let backend = backend.clone();
        move |_| {
            let backend = backend.clone();
            let sent = ui.peek().oidc.clone();
            let scopes: Vec<String> = sent
                .scopes
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            let scopes = if scopes.is_empty() {
                vec!["openid".into(), "email".into(), "profile".into()]
            } else {
                scopes
            };
            let req = CreateOidcConnectionRequest {
                slug: sent.slug.trim().to_string(),
                display_name: sent.display_name.trim().to_string(),
                issuer: sent.issuer.trim().to_string(),
                client_id: sent.client_id.trim().to_string(),
                client_secret: sent.client_secret.clone(),
                scopes,
                use_discovery: true,
                enabled: true,
            };
            ui.write().busy = true;
            spawn_forever(async move {
                let res = backend.create_oidc_connection(&req).await;
                let mut w = ui.write();
                w.busy = false;
                match res {
                    Ok(conn) => {
                        if w.oidc == sent {
                            w.oidc = OidcForm::default();
                        }
                        w.notice = Some(Notice::ok(format!(
                            "Created OIDC provider `{}`.",
                            conn.label
                        )));
                        w.epoch += 1;
                    }
                    Err(e) => w.notice = Some(Notice::err(e.to_string())),
                }
            });
        }
    };

    let filled = |fields: &[&str]| fields.iter().all(|f| !f.trim().is_empty());
    let saml_ready = filled(&[&name, &entity_id, &sso_url, &cert_pem]);
    let oidc_ready =
        filled(&[&slug, &display_name, &issuer, &client_id]) && !client_secret.is_empty();

    rsx! {
        div { class: "ad-section",
            h4 { "SAML / OIDC SSO" }
            if let Some(e) = error {
                p { class: "err-text", role: "alert", "SSO connections were not read: {e}" }
            }
            div { class: "row ad-toolbar",
                button {
                    class: if *mode.read() == "saml" { "btn sm primary" } else { "btn sm" },
                    r#type: "button",
                    onclick: move |_| mode.set("saml"),
                    "Add SAML 2.0"
                }
                button {
                    class: if *mode.read() == "oidc" { "btn sm primary" } else { "btn sm" },
                    r#type: "button",
                    onclick: move |_| mode.set("oidc"),
                    "Add OIDC"
                }
            }
            if *mode.read() == "saml" {
                div { class: "row ad-toolbar",
                    input {
                        class: "input",
                        placeholder: "Connection name",
                        value: "{name}",
                        oninput: move |e| ui.write().saml.name = e.value(),
                    }
                    input {
                        class: "input mono",
                        placeholder: "IdP Entity ID",
                        value: "{entity_id}",
                        oninput: move |e| ui.write().saml.entity_id = e.value(),
                    }
                    input {
                        class: "input mono",
                        placeholder: "IdP SSO URL (https://...)",
                        value: "{sso_url}",
                        oninput: move |e| ui.write().saml.sso_url = e.value(),
                    }
                    input {
                        class: "input mono",
                        placeholder: "Email attr (default: email)",
                        value: "{email_attr}",
                        oninput: move |e| ui.write().saml.email_attr = e.value(),
                    }
                }
                div { class: "row ad-toolbar",
                    textarea {
                        class: "input mono",
                        placeholder: "IdP Certificate PEM (-----BEGIN CERTIFICATE-----...)",
                        rows: 2,
                        value: "{cert_pem}",
                        oninput: move |e| ui.write().saml.cert_pem = e.value(),
                    }
                    button {
                        class: "btn sm primary",
                        r#type: "button",
                        disabled: busy || !saml_ready,
                        onclick: on_create_saml,
                        "Create SAML Connection"
                    }
                }
            } else {
                div { class: "row ad-toolbar",
                    input {
                        class: "input mono",
                        placeholder: "Slug (e.g. okta-oidc)",
                        value: "{slug}",
                        oninput: move |e| ui.write().oidc.slug = e.value(),
                    }
                    input {
                        class: "input",
                        placeholder: "Display name",
                        value: "{display_name}",
                        oninput: move |e| ui.write().oidc.display_name = e.value(),
                    }
                    input {
                        class: "input mono",
                        placeholder: "Issuer URL (https://...)",
                        value: "{issuer}",
                        oninput: move |e| ui.write().oidc.issuer = e.value(),
                    }
                }
                div { class: "row ad-toolbar",
                    input {
                        class: "input mono",
                        placeholder: "Client ID",
                        value: "{client_id}",
                        oninput: move |e| ui.write().oidc.client_id = e.value(),
                    }
                    input {
                        class: "input mono",
                        r#type: "password",
                        placeholder: "Client Secret",
                        value: "{client_secret.expose()}",
                        oninput: move |e| ui.write().oidc.client_secret = Secret::new(e.value()),
                    }
                    input {
                        class: "input mono",
                        placeholder: "Scopes (openid,email,profile)",
                        value: "{scopes}",
                        oninput: move |e| ui.write().oidc.scopes = e.value(),
                    }
                    button {
                        class: "btn sm primary",
                        r#type: "button",
                        disabled: busy || !oidc_ready,
                        onclick: on_create_oidc,
                        "Create OIDC Provider"
                    }
                }
            }
            table { class: "dt cl-table",
                thead { tr { th { "Protocol" } th { "Label" } th { "Issuer" } th { "State" } th { "" } } }
                tbody {
                    for conn in sso {
                        {
                            let state_label = if conn.enabled { "enabled" } else { "disabled" };
                            let protocol = conn.protocol.clone();
                            let cid = conn.id.clone();
                            rsx! {
                                tr { key: "{conn.protocol}:{conn.id}",
                                    td { class: "mono", "{conn.protocol}" }
                                    td { "{conn.label}" }
                                    td { class: "mono", "{conn.issuer}" }
                                    td { "{state_label}" }
                                    td {
                                        ConfirmButton {
                                            label: "Delete",
                                            warning: format!("Delete `{}`? People who sign in through it are locked out.", conn.label),
                                            disabled: busy,
                                            onconfirm: {
                                                let backend = backend.clone();
                                                move |_| {
                                                    let backend = backend.clone();
                                                    let protocol = protocol.clone();
                                                    let cid = cid.clone();
                                                    ui.write().busy = true;
                                                    spawn_forever(async move {
                                                        let res = if protocol == "saml" {
                                                            backend.delete_saml_connection(&cid).await
                                                        } else {
                                                            backend.delete_oidc_connection(&cid).await
                                                        };
                                                        let mut w = ui.write();
                                                        w.busy = false;
                                                        match res {
                                                            Ok(()) => {
                                                                w.notice = Some(Notice::ok(format!(
                                                                    "Deleted {protocol} SSO connection `{cid}`."
                                                                )));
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
