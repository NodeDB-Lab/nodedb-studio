//! `Administration → Push` view for FCM provider configuration, test pushes,
//! registered devices, and delivery outbox inspection.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::models::push::{FcmProviderView, TestPushRequest, TestPushResult, TestPushTarget};
use crate::services::backend::Backend;
use crate::views::admin::push_tables::{
    DeliveriesTable, DevicesTable, MAX_LIMIT, PAGE_SIZE, commit_filter_now, format_epoch_ms,
    opt_filter, use_debounced_filter,
};

const MAX_SA_JSON_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PushSubTab {
    Devices,
    Deliveries,
}

#[component]
pub fn PushTab() -> Element {
    let backend = use_context::<Rc<dyn Backend>>();

    let mut provider = use_signal(FcmProviderView::default);
    let mut provider_err = use_signal(|| Option::<String>::None);
    let mut provider_epoch = use_signal(|| 0u64);
    let mut provider_req_id = use_signal(|| 0u64);
    let devices_epoch = use_signal(|| 0u64);
    let mut deliveries_epoch = use_signal(|| 0u64);
    let mut busy = use_signal(|| false);
    let mut notice = use_signal(|| Option::<(bool, String)>::None);

    // Ephemeral local signal: never persisted in AdminUi, history, or logs.
    let mut sa_json = use_signal(String::new);
    let mut sa_pick_gen = use_signal(|| 0u64);

    let mut target_mode = use_signal(|| "user");
    let mut target_value = use_signal(String::new);
    let mut title = use_signal(String::new);
    let mut body = use_signal(String::new);
    let mut data_json = use_signal(String::new);
    let mut test_result = use_signal(|| Option::<TestPushResult>::None);

    let mut sub_tab = use_signal(|| PushSubTab::Devices);
    let mut device_user_filter = use_signal(String::new);
    let device_query = use_signal(String::new);
    let mut device_limit = use_signal(|| PAGE_SIZE);
    let device_filter_gen = use_debounced_filter(device_user_filter, device_query, device_limit);

    let mut delivery_status_filter = use_signal(String::new);
    let delivery_query = use_signal(String::new);
    let mut delivery_limit = use_signal(|| PAGE_SIZE);
    let delivery_filter_gen =
        use_debounced_filter(delivery_status_filter, delivery_query, delivery_limit);

    // Provider: loaded once on mount and after test push (save/delete update directly).
    let _provider_res = use_resource({
        let backend = backend.clone();
        move || {
            let _ep = provider_epoch();
            let req = *provider_req_id.peek() + 1;
            provider_req_id.set(req);
            let backend = backend.clone();
            async move {
                let res = backend.get_fcm_provider().await;
                if *provider_req_id.peek() == req {
                    match &res {
                        Ok(p) => {
                            provider.set(p.clone());
                            provider_err.set(None);
                        }
                        Err(e) => {
                            provider_err.set(Some(format!("Failed to load FCM provider: {e}")));
                        }
                    }
                }
                res
            }
        }
    });

    // Devices: fetched automatically when committed filter, limit, or epoch changes.
    let devices_res = use_resource({
        let backend = backend.clone();
        move || {
            let _ep = devices_epoch();
            let user_filter = opt_filter(&device_query.read());
            let limit = *device_limit.read();
            let backend = backend.clone();
            async move { backend.list_push_devices(user_filter, limit).await }
        }
    });

    // Deliveries: fetched automatically when committed filter, limit, or epoch changes.
    let deliveries_res = use_resource({
        let backend = backend.clone();
        move || {
            let _ep = deliveries_epoch();
            let status_filter = opt_filter(&delivery_query.read());
            let limit = *delivery_limit.read();
            let backend = backend.clone();
            async move { backend.list_push_deliveries(status_filter, limit).await }
        }
    });

    let device_rows = match devices_res.read().as_ref() {
        Some(Ok(rows)) => rows.clone(),
        _ => Vec::new(),
    };
    let delivery_rows = match deliveries_res.read().as_ref() {
        Some(Ok(rows)) => rows.clone(),
        _ => Vec::new(),
    };
    let load_error = provider_err
        .read()
        .clone()
        .or_else(|| match devices_res.read().as_ref() {
            Some(Err(e)) => Some(format!("Failed to load push devices: {e}")),
            _ => None,
        })
        .or_else(|| match deliveries_res.read().as_ref() {
            Some(Err(e)) => Some(format!("Failed to load push deliveries: {e}")),
            _ => None,
        });

    let on_pick_sa_file = move |evt: FormEvent| {
        let Some(file) = evt.files().into_iter().next() else {
            return;
        };
        if file.size() > MAX_SA_JSON_BYTES {
            notice.set(Some((
                false,
                "Service Account JSON file exceeds 64 KiB limit.".into(),
            )));
            return;
        }
        let pick_gen = *sa_pick_gen.peek() + 1;
        sa_pick_gen.set(pick_gen);
        spawn_forever(async move {
            match file.read_string().await {
                Ok(text) if sa_pick_gen.try_read().is_ok_and(|g| *g == pick_gen) => {
                    if let Ok(mut s) = sa_json.try_write() {
                        *s = text;
                    }
                }
                Err(e) if sa_pick_gen.try_read().is_ok_and(|g| *g == pick_gen) => {
                    if let Ok(mut n) = notice.try_write() {
                        *n = Some((false, format!("Failed to read JSON file: {e}")));
                    }
                }
                _ => {}
            }
        });
    };

    let on_save_provider = {
        let backend = backend.clone();
        move |_| {
            let next_gen = *sa_pick_gen.peek() + 1;
            sa_pick_gen.set(next_gen);
            let payload = std::mem::take(&mut *sa_json.write());
            let trimmed = payload.trim();
            if trimmed.is_empty() {
                notice.set(Some((
                    false,
                    "Paste or load a Service Account JSON document.".into(),
                )));
                return;
            }
            if trimmed.len() as u64 > MAX_SA_JSON_BYTES {
                notice.set(Some((
                    false,
                    "Service Account JSON exceeds 64 KiB limit.".into(),
                )));
                return;
            }
            let backend = backend.clone();
            busy.set(true);
            spawn_forever(async move {
                match backend.put_fcm_provider(payload).await {
                    Ok(view) => {
                        if let Ok(mut req) = provider_req_id.try_write() {
                            *req += 1;
                        }
                        if let Ok(mut p) = provider.try_write() {
                            *p = view;
                        }
                        if let Ok(mut pe) = provider_err.try_write() {
                            *pe = None;
                        }
                        if let Ok(mut n) = notice.try_write() {
                            *n = Some((true, "FCM provider saved and verified.".into()));
                        }
                    }
                    Err(e) => {
                        if let Ok(mut n) = notice.try_write() {
                            *n = Some((false, e.to_string()));
                        }
                    }
                }
                if let Ok(mut b) = busy.try_write() {
                    *b = false;
                }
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
                        if let Ok(mut req) = provider_req_id.try_write() {
                            *req += 1;
                        }
                        if let Ok(mut p) = provider.try_write() {
                            *p = FcmProviderView::default();
                        }
                        if let Ok(mut pe) = provider_err.try_write() {
                            *pe = None;
                        }
                        if let Ok(mut n) = notice.try_write() {
                            *n = Some((true, "FCM provider removed.".into()));
                        }
                    }
                    Err(e) => {
                        if let Ok(mut n) = notice.try_write() {
                            *n = Some((false, e.to_string()));
                        }
                    }
                }
                if let Ok(mut b) = busy.try_write() {
                    *b = false;
                }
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
            let req = TestPushRequest {
                target,
                title: title.read().trim().to_string(),
                body: body.read().trim().to_string(),
                data_json: opt_filter(&data_json.read()),
            };
            let backend = backend.clone();
            busy.set(true);
            spawn_forever(async move {
                match backend.send_test_push(req).await {
                    Ok(res) => {
                        if let Ok(mut tr) = test_result.try_write() {
                            *tr = Some(res);
                        }
                        if let Ok(mut ep) = provider_epoch.try_write() {
                            *ep += 1;
                        }
                    }
                    Err(e) => {
                        if let Ok(mut n) = notice.try_write() {
                            *n = Some((false, e.to_string()));
                        }
                    }
                }
                if let Ok(mut b) = busy.try_write() {
                    *b = false;
                }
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
                        if let Ok(mut nt) = notice.try_write() {
                            *nt = Some((true, format!("Requeued {n} DLQ deliveries.")));
                        }
                        if let Ok(mut ep) = deliveries_epoch.try_write() {
                            *ep += 1;
                        }
                    }
                    Err(e) => {
                        if let Ok(mut nt) = notice.try_write() {
                            *nt = Some((false, e.to_string()));
                        }
                    }
                }
                if let Ok(mut b) = busy.try_write() {
                    *b = false;
                }
            });
        }
    };

    let p = provider.read().clone();
    let (badge_label, badge_class) = if p.last_error.is_some() {
        ("Provider error", "badge err")
    } else if p.configured {
        ("Configured", "badge ok")
    } else {
        ("Not configured", "badge")
    };

    rsx! {
        div { class: "admin-page",
            if let Some((ok, msg)) = notice.read().clone() {
                div { class: if ok { "notice ok" } else { "notice err" }, "{msg}" }
            }
            if let Some(err) = load_error {
                div { class: "notice err", "{err}" }
            }

            // Card 1: FCM Provider
            section { class: "card",
                div { class: "card-head",
                    h3 { "FCM Provider" }
                    span { class: "{badge_class}", title: p.last_error.as_deref().unwrap_or(""), "{badge_label}" }
                }
                if p.configured {
                    div { class: "meta-grid",
                        span { class: "label", "Project ID" }
                        code { "{p.project_id}" }
                        span { class: "label", "Client email" }
                        code { "{p.client_email}" }
                        span { class: "label", "Last OK" }
                        span { {p.last_ok_at_ms.map_or_else(|| "—".to_string(), |ms| format_epoch_ms(&ms.to_string()))} }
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
                    label { class: "btn",
                        "Load JSON file…"
                        input {
                            r#type: "file",
                            accept: ".json,application/json",
                            style: "display: none;",
                            onchange: on_pick_sa_file,
                        }
                    }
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
                        if let Some(id) = &res.fcm_message_id { code { " · {id}" } }
                        if let Some(err) = &res.error_code { code { " · {err}" } }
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
                            oninput: move |e| device_user_filter.set(e.value()),
                            onkeydown: move |e| {
                                if e.key() == Key::Enter {
                                    commit_filter_now(device_user_filter, device_query, device_limit, device_filter_gen, devices_epoch);
                                }
                            },
                        }
                    } else {
                        div { class: "actions",
                            input {
                                placeholder: "Filter by status",
                                value: "{delivery_status_filter}",
                                oninput: move |e| delivery_status_filter.set(e.value()),
                                onkeydown: move |e| {
                                    if e.key() == Key::Enter {
                                        commit_filter_now(delivery_status_filter, delivery_query, delivery_limit, delivery_filter_gen, deliveries_epoch);
                                    }
                                },
                            }
                            button { class: "btn", disabled: *busy.read(), onclick: on_replay_dlq, "Replay DLQ" }
                        }
                    }
                }

                if *sub_tab.read() == PushSubTab::Devices {
                    DevicesTable {
                        rows: device_rows,
                        limit: *device_limit.read(),
                        on_load_more: move |_| {
                            let next = (*device_limit.peek() + PAGE_SIZE).min(MAX_LIMIT);
                            device_limit.set(next);
                        },
                    }
                } else {
                    DeliveriesTable {
                        rows: delivery_rows,
                        limit: *delivery_limit.read(),
                        on_load_more: move |_| {
                            let next = (*delivery_limit.peek() + PAGE_SIZE).min(MAX_LIMIT);
                            delivery_limit.set(next);
                        },
                    }
                }
            }
        }
    }
}
