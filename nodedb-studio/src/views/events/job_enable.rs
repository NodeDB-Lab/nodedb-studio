//! The Enable confirm on NodeDB: the server runs a job once at Enable when
//! its schedule matched a minute since it last ran.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::components::icon::{Ico, Icon};
use crate::services::backend::Backend;
use crate::state::events::EventsUi;
use crate::views::events::job_tasks;

#[component]
pub fn EnableConfirm(id: String, name: String) -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let mut ui = use_context::<EventsUi>().jobs;
    rsx! {
        div { class: "callout warn", role: "alertdialog", "aria-label": "Enable {name}",
            Ico { icon: Icon::TriangleAlert, size: 16 }
            div { class: "stack",
                strong { "Enable {name}?" }
                span {
                    "NodeDB can run {name} once as soon as it is enabled: it does when its schedule matched any minute since it last ran or was created, and since NodeDB last started, minutes while it was disabled included. Then it runs on its schedule."
                }
                div { class: "row",
                    button {
                        class: "btn sm primary",
                        onclick: move |_| {
                            let (backend, id) = (backend.clone(), id.clone());
                            spawn_forever(async move { job_tasks::set_enabled(ui, backend, id, true, true).await });
                        },
                        "Enable {name}"
                    }
                    button { class: "btn sm", onclick: move |_| ui.write().confirm_enable = None, "Cancel" }
                }
            }
        }
    }
}
