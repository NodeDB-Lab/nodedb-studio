//! Paginated device/delivery tables and filter helpers for `Administration → Push`.

use std::time::Duration;

use dioxus::prelude::*;

use crate::models::push::{FcmProviderView, PushDeliveryRow, PushDeviceRow, TestPushResult};

pub(super) const PAGE_SIZE: u32 = 50;
pub(super) const MAX_LIMIT: u32 = 500;
const FILTER_DEBOUNCE: Duration = Duration::from_millis(250);

pub(super) fn opt_filter(s: &str) -> Option<String> {
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Formats a numeric Unix epoch-ms string as `YYYY-MM-DD HH:MM:SS UTC`.
/// Falls back to the raw string if empty or non-numeric.
pub(super) fn format_epoch_ms(raw: &str) -> String {
    let trimmed = raw.trim();
    let Ok(ms) = trimmed.parse::<i64>() else {
        return raw.to_string();
    };
    let secs = ms.div_euclid(1_000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3_600;
    let minute = (sod % 3_600) / 60;
    let second = sod % 60;

    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02} UTC")
}

/// Debounce `input` into `committed` after 250 ms via `use_resource` (no scope-bound
/// `spawn`), resetting `limit` to `PAGE_SIZE` only when the committed query actually
/// changes. Returns the generation counter so Enter can cancel pending timers.
pub(super) fn use_debounced_filter(
    input: Signal<String>,
    mut committed: Signal<String>,
    mut limit: Signal<u32>,
) -> Signal<u64> {
    let mut filter_gen = use_signal(|| 0u64);
    let _debouncer = use_resource(move || {
        let next = input.read().clone();
        let mine = *filter_gen.peek() + 1;
        filter_gen.set(mine);
        async move {
            if mine == 1 {
                return;
            }
            tokio::time::sleep(FILTER_DEBOUNCE).await;
            if *filter_gen.peek() == mine && *committed.peek() != next {
                committed.set(next);
                limit.set(PAGE_SIZE);
            }
        }
    });
    filter_gen
}

pub(super) fn commit_filter_now(
    input: Signal<String>,
    mut committed: Signal<String>,
    mut limit: Signal<u32>,
    mut filter_gen: Signal<u64>,
    mut epoch: Signal<u64>,
) {
    let mine = *filter_gen.peek() + 1;
    filter_gen.set(mine);
    let next = input.peek().clone();
    if *committed.peek() != next {
        committed.set(next);
        limit.set(PAGE_SIZE);
    } else {
        let ep = *epoch.peek() + 1;
        epoch.set(ep);
    }
}

#[component]
pub(super) fn DevicesTable(
    rows: Vec<PushDeviceRow>,
    limit: u32,
    on_load_more: EventHandler<()>,
) -> Element {
    let can_load_more = rows.len() as u32 >= limit && limit < MAX_LIMIT;
    let at_cap = rows.len() as u32 >= MAX_LIMIT && limit >= MAX_LIMIT;
    rsx! {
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
                for row in rows.iter() {
                    tr {
                        key: "{row.user_id}:{row.device_id}",
                        td { "{row.user_id}" }
                        td { code { "{row.device_id}" } }
                        td { "{row.platform}" }
                        td { code { "…{row.token_suffix}" } }
                        td {
                            span {
                                class: if row.invalidated_at.is_some() { "badge err" } else { "badge ok" },
                                title: row.invalidated_at.as_deref().map(format_epoch_ms).unwrap_or_default(),
                                if row.invalidated_at.is_some() { "Unregistered" } else { "Active" }
                            }
                        }
                        td { {format_epoch_ms(&row.updated_at)} }
                    }
                }
            }
        }
        div { class: "actions",
            span { class: "ad-span", "{rows.len()} shown" }
            if can_load_more {
                button { class: "btn", onclick: move |_| on_load_more.call(()), "Load more" }
            } else if at_cap {
                span { class: "ad-span", "Max {MAX_LIMIT} rows" }
            }
        }
    }
}

#[component]
pub(super) fn DeliveriesTable(
    rows: Vec<PushDeliveryRow>,
    limit: u32,
    on_load_more: EventHandler<()>,
) -> Element {
    let can_load_more = rows.len() as u32 >= limit && limit < MAX_LIMIT;
    let at_cap = rows.len() as u32 >= MAX_LIMIT && limit >= MAX_LIMIT;
    rsx! {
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
                for row in rows.iter() {
                    tr {
                        key: "{row.outbox_id}",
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
                        td { {format_epoch_ms(&row.updated_at)} }
                    }
                }
            }
        }
        div { class: "actions",
            span { class: "ad-span", "{rows.len()} shown" }
            if can_load_more {
                button { class: "btn", onclick: move |_| on_load_more.call(()), "Load more" }
            } else if at_cap {
                span { class: "ad-span", "Max {MAX_LIMIT} rows" }
            }
        }
    }
}

#[component]
pub(super) fn ProviderStatusBadge(provider: FcmProviderView) -> Element {
    let (badge_label, badge_class) = if provider.last_error.is_some() {
        ("Provider error", "badge err")
    } else if provider.configured {
        ("Configured", "badge ok")
    } else {
        ("Not configured", "badge")
    };
    rsx! {
        span { class: "{badge_class}", title: provider.last_error.as_deref().unwrap_or(""), "{badge_label}" }
    }
}

#[component]
pub(super) fn ProviderMetaGrid(provider: FcmProviderView) -> Element {
    if !provider.configured {
        return rsx! {};
    }
    rsx! {
        div { class: "meta-grid",
            span { class: "label", "Project ID" }
            code { "{provider.project_id}" }
            span { class: "label", "Client email" }
            code { "{provider.client_email}" }
            span { class: "label", "Last OK" }
            span { {provider.last_ok_at_ms.map_or_else(|| "—".to_string(), |ms| format_epoch_ms(&ms.to_string()))} }
            if let Some(err) = provider.last_error.as_deref() {
                span { class: "label", "Last error" }
                span { class: "err-text", "{err}" }
            }
        }
    }
}

#[component]
pub(super) fn TestPushResultNotice(result: TestPushResult) -> Element {
    rsx! {
        div {
            class: if result.error_code.is_some() { "notice err" } else { "notice ok" },
            span { "Status: {result.status}" }
            if let Some(id) = &result.fcm_message_id { code { " · {id}" } }
            if let Some(err) = &result.error_code { code { " · {err}" } }
        }
    }
}
