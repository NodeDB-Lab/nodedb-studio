//! Sub-component for editable SAML 2.0 and OIDC SSO management inside
//! `Administration → Orgs & RBAC`.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::models::admin::password::Secret;
use crate::models::auth::{
    AuthSsoConnection, CreateOidcConnectionRequest, CreateSamlConnectionRequest,
};
use crate::services::backend::Backend;
use crate::state::auth_admin::AuthOrgsUi;
use crate::state::events::feeds::Notice;

#[component]
pub fn AuthOrgsSsoSection(sso: Vec<AuthSsoConnection>, mut ui: Signal<AuthOrgsUi>) -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let busy = ui.read().busy;

    // Ephemeral local form state (OIDC client_secret is never persisted in AdminUi).
    let mut mode = use_signal(|| "saml");
    let mut saml_name = use_signal(String::new);
    let mut saml_entity_id = use_signal(String::new);
    let mut saml_sso_url = use_signal(String::new);
    let mut saml_cert_pem = use_signal(String::new);
    let mut saml_email_attr = use_signal(String::new);

    let mut oidc_slug = use_signal(String::new);
    let mut oidc_display_name = use_signal(String::new);
    let mut oidc_issuer = use_signal(String::new);
    let mut oidc_client_id = use_signal(String::new);
    let mut oidc_client_secret = use_signal(String::new);
    let mut oidc_scopes = use_signal(String::new);

    let on_create_saml = {
        let backend = backend.clone();
        move |_| {
            let backend = backend.clone();
            let cert = saml_cert_pem.read().trim().to_string();
            let email_attr = saml_email_attr.read().trim().to_string();
            let req = CreateSamlConnectionRequest {
                name: saml_name.read().trim().to_string(),
                idp_entity_id: saml_entity_id.read().trim().to_string(),
                idp_sso_url: saml_sso_url.read().trim().to_string(),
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
                        saml_name.set(String::new());
                        saml_entity_id.set(String::new());
                        saml_sso_url.set(String::new());
                        saml_cert_pem.set(String::new());
                        saml_email_attr.set(String::new());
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
            let raw_scopes = oidc_scopes.read().clone();
            let scopes: Vec<String> = raw_scopes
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
                slug: oidc_slug.read().trim().to_string(),
                display_name: oidc_display_name.read().trim().to_string(),
                issuer: oidc_issuer.read().trim().to_string(),
                client_id: oidc_client_id.read().trim().to_string(),
                client_secret: Secret::new(oidc_client_secret.read().clone()),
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
                        oidc_slug.set(String::new());
                        oidc_display_name.set(String::new());
                        oidc_issuer.set(String::new());
                        oidc_client_id.set(String::new());
                        oidc_client_secret.set(String::new());
                        oidc_scopes.set(String::new());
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

    let saml_ready = !saml_name.read().trim().is_empty()
        && !saml_entity_id.read().trim().is_empty()
        && !saml_sso_url.read().trim().is_empty()
        && !saml_cert_pem.read().trim().is_empty();
    let oidc_ready = !oidc_slug.read().trim().is_empty()
        && !oidc_display_name.read().trim().is_empty()
        && !oidc_issuer.read().trim().is_empty()
        && !oidc_client_id.read().trim().is_empty()
        && !oidc_client_secret.read().is_empty();

    rsx! {
        div { class: "ad-section",
            h4 { "SAML / OIDC SSO ({sso.len()})" }
            div { class: "ad-toolbar",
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
                div { class: "ad-toolbar",
                    input {
                        class: "input",
                        placeholder: "Connection name",
                        value: "{saml_name}",
                        oninput: move |e| saml_name.set(e.value()),
                    }
                    input {
                        class: "input mono",
                        placeholder: "IdP Entity ID",
                        value: "{saml_entity_id}",
                        oninput: move |e| saml_entity_id.set(e.value()),
                    }
                    input {
                        class: "input mono",
                        placeholder: "IdP SSO URL (https://...)",
                        value: "{saml_sso_url}",
                        oninput: move |e| saml_sso_url.set(e.value()),
                    }
                    input {
                        class: "input mono",
                        placeholder: "Email attr (default: email)",
                        value: "{saml_email_attr}",
                        oninput: move |e| saml_email_attr.set(e.value()),
                    }
                }
                div { class: "ad-toolbar",
                    textarea {
                        class: "input mono",
                        placeholder: "IdP Certificate PEM (-----BEGIN CERTIFICATE-----...)",
                        rows: 2,
                        value: "{saml_cert_pem}",
                        oninput: move |e| saml_cert_pem.set(e.value()),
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
                div { class: "ad-toolbar",
                    input {
                        class: "input mono",
                        placeholder: "Slug (e.g. okta-oidc)",
                        value: "{oidc_slug}",
                        oninput: move |e| oidc_slug.set(e.value()),
                    }
                    input {
                        class: "input",
                        placeholder: "Display name",
                        value: "{oidc_display_name}",
                        oninput: move |e| oidc_display_name.set(e.value()),
                    }
                    input {
                        class: "input mono",
                        placeholder: "Issuer URL (https://...)",
                        value: "{oidc_issuer}",
                        oninput: move |e| oidc_issuer.set(e.value()),
                    }
                }
                div { class: "ad-toolbar",
                    input {
                        class: "input mono",
                        placeholder: "Client ID",
                        value: "{oidc_client_id}",
                        oninput: move |e| oidc_client_id.set(e.value()),
                    }
                    input {
                        class: "input mono",
                        r#type: "password",
                        placeholder: "Client Secret",
                        value: "{oidc_client_secret}",
                        oninput: move |e| oidc_client_secret.set(e.value()),
                    }
                    input {
                        class: "input mono",
                        placeholder: "Scopes (openid,email,profile)",
                        value: "{oidc_scopes}",
                        oninput: move |e| oidc_scopes.set(e.value()),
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
            table { class: "data-table",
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
                                        button {
                                            class: "btn sm danger",
                                            r#type: "button",
                                            disabled: busy,
                                            onclick: {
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
                                            "Delete"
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
