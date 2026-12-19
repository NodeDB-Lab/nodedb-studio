//! `Administration → Push` view for FCM provider configuration, test pushes,
//! registered devices, and delivery outbox inspection.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::models::push::{
    FcmProviderView, PushDeliveryRow, PushDeviceRow, TestPushRequest, TestPushResult,
    TestPushTarget,
};
use crate::services::backend::Backend;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PushSubTab {
    Devices,
    Deliveries,
}

#[component]
pub fn PushTab() -> Element {
    let backend = use_context::<Rc<dyn Backend>>();

    let mut provider = use_signal(FcmProviderView::default);
    let mut devices = use_signal(Vec::<PushDeviceRow>::new);
    let mut deliveries = use_signal(Vec::<PushDeliveryRow>::new);
    let mut epoch = use_signal(|| 0u64);
    let mut busy = use_signal(|| false);
    let mut notice = use_signal(|| Option::<(bool, String)>::None);

    // Ephemeral local signal: never persisted in AdminUi, history, or logs.
    let mut sa_json = use_signal(String::new);

    let mut target_mode = use_signal(|| "user");
    let mut target_value = use_signal(String::new);
    let mut title = use_signal(String::new);
    let mut body = use_signal(String::new);
    let mut data_json = use_signal(String::new);
    let mut test_result = use_signal(|| Option::<TestPushResult>::None);

    let mut sub_tab = use_signal(|| PushSubTab::Devices);
    let mut device_user_filter = use_signal(String::new);
    let mut delivery_status_filter = use_signal(String::new);

    use_effect({
        let backend = backend.clone();
        move || {
            let _ = *epoch.read();
            let user_filter = {
                let s = device_user_filter.read().trim().to_string();
                (!s.is_empty()).then_some(s)
            };
            let status_filter = {
                let s = delivery_status_filter.read().trim().to_string();
                (!s.is_empty()).then_some(s)
            };
            let backend = backend.clone();
            spawn_forever(async move {
                if let Ok(p) = backend.get_fcm_provider().await {
                    provider.set(p);
                }
                if let Ok(rows) = backend.list_push_devices(user_filter, 100).await {
                    devices.set(rows);
                }
                if let Ok(rows) = backend.list_push_deliveries(status_filter, 100).await {
                    deliveries.set(rows);
                }
            });
        }
    });

    let on_save_provider = {
        let backend = backend.clone();
        move |_| {
            let payload = sa_json.read().clone();
            sa_json.set(String::new());
            if payload.trim().is_empty() {
                notice.set(Some((
                    false,
                    "Paste a Service Account JSON document.".into(),
                )));
                return;
            }
            let backend = backend.clone();
            busy.set(true);
            spawn_forever(async move {
                match backend.put_fcm_provider(payload).await {
                    Ok(view) => {
                        provider.set(view);
                        notice.set(Some((true, "FCM provider saved and verified.".into())));
                        let next = *epoch.read() + 1;
                        epoch.set(next);
                    }
                    Err(e) => notice.set(Some((false, e.to_string()))),
                }
                busy.set(false);
            });
        }
    };

    let on_delete_provider = {
        let backend = backend.clone();
        move |_| {
            let backend = backend.clone();
            busy.set(true);
            spawn_forever(async move {
                match backend.delete_fcm_provider().await {
                    Ok(()) => {
                        provider.set(FcmProviderView::default());
                        notice.set(Some((true, "FCM provider removed.".into())));
                        let next = *epoch.read() + 1;
                        epoch.set(next);
                    }
                    Err(e) => notice.set(Some((false, e.to_string()))),
                }
                busy.set(false);
            });
        }
    };

    let on_send_test = {
        let backend = backend.clone();
        move |_| {
            let target_str = target_value.read().trim().to_string();
            if target_str.is_empty() {
                notice.set(Some((false, "Enter a User ID or FCM token.".into())));
                return;
            }
            let target = if *target_mode.read() == "token" {
                TestPushTarget::Token(target_str)
            } else {
                TestPushTarget::User(target_str)
            };
            let data = {
                let s = data_json.read().trim().to_string();
                (!s.is_empty()).then_some(s)
            };
            let req = TestPushRequest {
                target,
                title: title.read().trim().to_string(),
                body: body.read().trim().to_string(),
                data_json: data,
            };
            let backend = backend.clone();
            busy.set(true);
            spawn_forever(async move {
                match backend.send_test_push(req).await {
                    Ok(res) => {
                        test_result.set(Some(res));
                        let next = *epoch.read() + 1;
                        epoch.set(next);
                    }
                    Err(e) => notice.set(Some((false, e.to_string()))),
                }
                busy.set(false);
            });
        }
    };

    let on_replay_dlq = {
        let backend = backend.clone();
        move |_| {
            let backend = backend.clone();
            busy.set(true);
            spawn_forever(async move {
                match backend.replay_push_dlq(Some(100)).await {
                    Ok(n) => {
                        notice.set(Some((true, format!("Requeued {n} DLQ deliveries."))));
                        let next = *epoch.read() + 1;
                        epoch.set(next);
                    }
                    Err(e) => notice.set(Some((false, e.to_string()))),
                }
                busy.set(false);
            });
        }
    };

    let p = provider.read().clone();
    let badge_label = if p.last_error.is_some() {
        "Auth error"
    } else if p.configured {
        "Configured"
    } else {
        "Not configured"
    };
    let badge_class = if p.last_error.is_some() {
        "badge err"
    } else if p.configured {
        "badge ok"
    } else {
        "badge"
    };

    rsx! {
        div { class: "admin-page",
            if let Some((ok, msg)) = notice.read().clone() {
                div { class: if ok { "notice ok" } else { "notice err" }, "{msg}" }
            }

            // Card 1: FCM Provider
            section { class: "card",
                div { class: "card-head",
                    h3 { "FCM Provider" }
                    span { class: "{badge_class}", "{badge_label}" }
                }
                if p.configured {
                    div { class: "meta-grid",
                        span { class: "label", "Project ID" }
                        code { "{p.project_id}" }
                        span { class: "label", "Client email" }
                        code { "{p.client_email}" }
                        span { class: "label", "Last OK" }
                        span {
                            {p.last_ok_at_ms.map_or_else(|| "—".to_string(), |ms| ms.to_string())}
                        }
                        if let Some(err) = p.last_error.as_deref() {
                            span { class: "label", "Last error" }
                            span { class: "err-text", "{err}" }
                        }
                    }
                }
                textarea {
                    class: "code-input",
                    rows: "4",
                    placeholder: "Paste Firebase Service Account JSON (cleared immediately on save)",
                    value: "{sa_json}",
                    oninput: move |e| sa_json.set(e.value()),
                }
                div { class: "actions",
                    button {
                        class: "btn primary",
                        disabled: *busy.read(),
                        onclick: on_save_provider,
                        "Save & Verify"
                    }
                    button {
                        class: "btn danger",
                        disabled: *busy.read() || !p.configured,
                        onclick: on_delete_provider,
                        "Remove"
                    }
                }
            }

            // Card 2: Send Test Push
            section { class: "card",
                div { class: "card-head",
                    h3 { "Send Test Push" }
                    div { class: "segmented",
                        button {
                            class: if *target_mode.read() == "user" { "btn active" } else { "btn" },
                            onclick: move |_| target_mode.set("user"),
                            "User ID"
                        }
                        button {
                            class: if *target_mode.read() == "token" { "btn active" } else { "btn" },
                            onclick: move |_| target_mode.set("token"),
                            "FCM Token"
                        }
                    }
                }
                div { class: "form-grid",
                    input {
                        placeholder: if *target_mode.read() == "token" { "FCM registration token" } else { "User ID" },
                        value: "{target_value}",
                        oninput: move |e| target_value.set(e.value()),
                    }
                    input {
                        placeholder: "Title",
                        value: "{title}",
                        oninput: move |e| title.set(e.value()),
                    }
                    input {
                        placeholder: "Body",
                        value: "{body}",
                        oninput: move |e| body.set(e.value()),
                    }
                    input {
                        placeholder: "Optional JSON data (e.g. {{\"k\":\"v\"}})",
                        value: "{data_json}",
                        oninput: move |e| data_json.set(e.value()),
                    }
                }
                div { class: "actions",
                    button {
                        class: "btn primary",
                        disabled: *busy.read(),
                        onclick: on_send_test,
                        "Send Test"
                    }
                }
                if let Some(res) = test_result.read().clone() {
                    div {
                        class: if res.error_code.is_some() { "notice err" } else { "notice ok" },
                        span { "Status: {res.status}" }
                        if let Some(id) = &res.fcm_message_id {
                            code { " · {id}" }
                        }
                        if let Some(err) = &res.error_code {
                            code { " · {err}" }
                        }
                    }
                }
            }

            // Card 3: Devices & Deliveries
            section { class: "card",
                div { class: "card-head",
                    div { class: "segmented",
                        button {
                            class: if *sub_tab.read() == PushSubTab::Devices { "btn active" } else { "btn" },
                            onclick: move |_| sub_tab.set(PushSubTab::Devices),
                            "Devices"
                        }
                        button {
                            class: if *sub_tab.read() == PushSubTab::Deliveries { "btn active" } else { "btn" },
                            onclick: move |_| sub_tab.set(PushSubTab::Deliveries),
                            "Deliveries"
                        }
                    }
                    if *sub_tab.read() == PushSubTab::Devices {
                        input {
                            placeholder: "Filter by user_id",
                            value: "{device_user_filter}",
                            oninput: move |e| {
                                device_user_filter.set(e.value());
                                let next = *epoch.read() + 1;
                                epoch.set(next);
                            },
                        }
                    } else {
                        div { class: "actions",
                            input {
                                placeholder: "Filter by status",
                                value: "{delivery_status_filter}",
                                oninput: move |e| {
                                    delivery_status_filter.set(e.value());
                                    let next = *epoch.read() + 1;
                                    epoch.set(next);
                                },
                            }
                            button {
                                class: "btn",
                                disabled: *busy.read(),
                                onclick: on_replay_dlq,
                                "Replay DLQ"
                            }
                        }
                    }
                }

                if *sub_tab.read() == PushSubTab::Devices {
                    table { class: "data-table",
                        thead {
                            tr {
                                th { "User" }
                                th { "Device" }
                                th { "Platform" }
                                th { "Token" }
                                th { "Status" }
                                th { "Updated" }
                            }
                        }
                        tbody {
                            for row in devices.read().iter() {
                                tr {
                                    td { "{row.user_id}" }
                                    td { code { "{row.device_id}" } }
                                    td { "{row.platform}" }
                                    td { code { "…{row.token_suffix}" } }
                                    td {
                                        span {
                                            class: if row.invalidated_at.is_some() { "badge err" } else { "badge ok" },
                                            if row.invalidated_at.is_some() { "Unregistered" } else { "Active" }
                                        }
                                    }
                                    td { "{row.updated_at}" }
                                }
                            }
                        }
                    }
                } else {
                    table { class: "data-table",
                        thead {
                            tr {
                                th { "Outbox ID" }
                                th { "Target" }
                                th { "Status" }
                                th { "Attempts" }
                                th { "Message / Error" }
                                th { "Updated" }
                            }
                        }
                        tbody {
                            for row in deliveries.read().iter() {
                                tr {
                                    td { code { "{row.outbox_id}" } }
                                    td { "{row.target_key}" }
                                    td { span { class: "badge", "{row.status}" } }
                                    td { "{row.attempts}" }
                                    td {
                                        if let Some(id) = row.fcm_message_id.as_deref() {
                                            code { "{id}" }
                                        } else if let Some(err) = row.error_code.as_deref() {
                                            code { class: "err-text", "{err}" }
                                        } else {
                                            span { "—" }
                                        }
                                    }
                                    td { "{row.updated_at}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
