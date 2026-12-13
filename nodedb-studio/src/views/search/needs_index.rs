//! A collection with no full-text index: keyword search needs one. The
//! screen says so and offers to create one, never an empty result.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::components::icon::{Ico, Icon};
use crate::models::search::SearchCollection;
use crate::services::backend::Backend;
use crate::state::search::{IndexesUi, ResultsUi, SearchUi};

/// Create the index, then read the collections again whatever the outcome:
/// an unknown outcome can have created it.
async fn create(
    mut r: Signal<ResultsUi>,
    mut i: Signal<IndexesUi>,
    backend: Rc<dyn Backend>,
    collection: String,
    field: String,
) {
    {
        let mut s = r.write();
        s.indexing = Some(collection.clone());
        s.index_error = None;
    }
    let out = backend.search_create_index(&collection, &field).await;
    {
        let mut s = r.write();
        s.indexing = None;
        if let Err(e) = out {
            s.index_error = Some((collection, e.to_string()));
        }
    }
    i.write().epoch += 1;
}

#[component]
pub fn NeedsIndex(collection: SearchCollection) -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let ui = use_context::<SearchUi>();
    let (r, i) = (ui.results, ui.indexes);
    let first = collection.text_columns.first().cloned().unwrap_or_default();
    let mut field = use_signal(|| first);
    let name = collection.name.clone();
    let busy = r.read().indexing.is_some();
    let error = r
        .read()
        .index_error
        .as_ref()
        .filter(|(c, _)| *c == name)
        .map(|(_, e)| e.clone());
    let list = format!("srch-text-cols-{name}");
    rsx! {
        div { class: "empty-state",
            Ico { icon: Icon::Search, size: 24 }
            h2 { "{name} has no full-text index" }
            p {
                "Keyword search reads a full-text index. Create one on a text field. The server builds it from every record before it answers, so a large collection takes a while."
            }
            div { class: "actions",
                input {
                    class: "input mono",
                    list: "{list}",
                    "aria-label": "Field to index",
                    placeholder: "Text field",
                    value: "{field}",
                    spellcheck: false,
                    disabled: busy,
                    oninput: move |e| field.set(e.value()),
                }
                datalist { id: "{list}",
                    for c in collection.text_columns.iter() {
                        option { key: "{c}", value: "{c}" }
                    }
                }
                button {
                    class: "btn primary",
                    disabled: busy || field.read().trim().is_empty(),
                    onclick: {
                        let (backend, name) = (backend.clone(), name.clone());
                        move |_| {
                            let f = field.peek().trim().to_string();
                            spawn_forever(create(r, i, backend.clone(), name.clone(), f));
                        }
                    },
                    if busy { "Creating…" } else { "Create full-text index" }
                }
            }
            if let Some(e) = error {
                div { class: "callout err srch-note", role: "alert",
                    Ico { icon: Icon::CircleAlert, size: 16 }
                    span { "{e}" }
                }
            }
        }
    }
}
