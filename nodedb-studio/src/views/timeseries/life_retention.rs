//! The retention input of the Lifecycle sheets: a whole number of days. A
//! server year is 365 days, so Studio asks for days and never for years.

use dioxus::prelude::*;

use crate::models::timeseries::lifecycle::Retention;
use crate::views::events::common::FormField;

#[component]
pub(super) fn RetentionInput(
    id: String,
    label: String,
    value: Retention,
    on_change: EventHandler<Retention>,
) -> Element {
    let days = match value {
        Retention::Days(n) => n.to_string(),
        Retention::Forever => String::new(),
    };
    rsx! {
        FormField { label, id: id.clone(),
            div { class: "ts-retention-input",
                input {
                    id: "{id}",
                    class: "input",
                    r#type: "number",
                    min: "1",
                    value: "{days}",
                    oninput: move |e| {
                        if let Ok(n) = e.value().trim().parse() {
                            on_change.call(Retention::Days(n));
                        }
                    },
                }
                span { class: "ts-muted", "days" }
            }
        }
    }
}
