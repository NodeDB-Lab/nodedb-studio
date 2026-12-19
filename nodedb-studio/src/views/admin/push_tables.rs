//! Paginated device/delivery tables and filter helpers for `Administration → Push`.

use std::time::Duration;

use dioxus::prelude::*;

use crate::models::push::{PushDeliveryRow, PushDeviceRow};

pub(super) const PAGE_SIZE: u32 = 50;
pub(super) const MAX_LIMIT: u32 = 500;
const FILTER_DEBOUNCE: Duration = Duration::from_millis(250);

pub(super) fn opt_filter(s: &str) -> Option<String> {
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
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
