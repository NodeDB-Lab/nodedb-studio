//! The Neighbors panel: the ranked result of the last search.

use dioxus::prelude::*;

use crate::components::icon::{Ico, Icon};
use crate::models::vector::{Metric, Neighbor, NeighborResult, UNREPORTED_METRIC_NOTE};

#[component]
pub fn NeighborsBody(
    /// `None`: the server does not report it.
    metric: Option<Metric>,
    result: Option<NeighborResult>,
    /// The result's query differs from the form.
    stale: bool,
    running: bool,
    error: Option<String>,
    selected: Option<String>,
    on_select: EventHandler<String>,
) -> Element {
    // A column shows only when the search read it.
    let read =
        |f: fn(&Neighbor) -> bool| result.as_ref().is_some_and(|r| r.neighbors.iter().any(f));
    let titles = read(|n| n.title.is_some());
    let previews = read(|n| n.excerpt.is_some());
    rsx! {
        p { class: "panel-subtitle vec-metric",
            {metric.map_or(UNREPORTED_METRIC_NOTE, Metric::distance_note)}
            if let Some(r) = result.as_ref() {
                span { class: "vec-context",
                    " · "
                    {query_text(r)}
                }
            }
        }
        if let Some(message) = error {
            div { class: "callout err vec-error", role: "alert",
                Ico { icon: Icon::CircleAlert, size: 16 }
                span { "{message}" }
            }
        }
        if running {
            div { class: "vec-state", role: "status", "Searching…" }
        } else if let Some(r) = result.as_ref() {
            if r.neighbors.is_empty() {
                div { class: "vec-state",
                    "No record matches. The query and its filters are kept."
                }
            } else {
                div { class: "dt-wrap vec-table",
                    table { class: "dt vec-neighbors", "aria-label": "Ranked neighbors",
                        thead {
                            tr {
                                th { class: "num rank", "Rank" }
                                th { "ID" }
                                th { class: "num", "aria-sort": "ascending",
                                    span { class: "vec-sorted",
                                        "Distance"
                                        Ico { icon: Icon::ArrowUp, size: 14 }
                                    }
                                }
                                if titles { th { "Title" } }
                                if previews { th { "Preview" } }
                            }
                        }
                        tbody {
                            for n in r.neighbors.iter() {
                                {
                                    let id = n.id.clone();
                                    let id_key = n.id.clone();
                                    let on = selected.as_deref() == Some(n.id.as_str());
                                    rsx! {
                                        tr {
                                            key: "{n.id}",
                                            class: if on { "clickable selected" } else { "clickable" },
                                            tabindex: "0",
                                            "aria-selected": "{on}",
                                            onclick: move |_| on_select.call(id.clone()),
                                            onkeydown: move |e| {
                                                if e.key() == Key::Enter || e.key() == Key::Character(" ".into()) {
                                                    e.prevent_default();
                                                    on_select.call(id_key.clone());
                                                }
                                            },
                                            td { class: "num rank", "{n.rank}" }
                                            td { class: "mono", "{n.id}" }
                                            td { class: "num mono", "{n.distance:.3}" }
                                            if titles {
                                                {
                                                    let t = missing(n.title.as_deref());
                                                    rsx! { td { class: "vec-title", title: "{t}", "{t}" } }
                                                }
                                            }
                                            if previews {
                                                {
                                                    let t = missing(n.excerpt.as_deref());
                                                    rsx! { td { class: "vec-preview", title: "{t}", "{t}" } }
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
            if stale {
                div { class: "vec-stale", role: "status",
                    "The query changed after this ran. Press Find similar to rank again."
                }
            }
        } else {
            div { class: "vec-state",
                "Choose a record or paste a vector, then press Find similar. Nothing runs until you do."
            }
        }
    }
}

/// A cell's text: the value, or `Missing` when the record holds none.
fn missing(text: Option<&str>) -> String {
    text.map_or_else(|| "Missing".to_string(), str::to_string)
}

/// What the result answered, in one phrase.
fn query_text(r: &NeighborResult) -> String {
    use crate::models::vector::QuerySource;
    let from = match &r.request.source {
        QuerySource::Record(id) => format!("record {id}"),
        QuerySource::Vector(v) => format!("pasted vector, {} values", v.len()),
    };
    let mut text = format!("from {from}");
    if r.request.exclude_source && matches!(r.request.source, QuerySource::Record(_)) {
        text.push_str(", source excluded");
    }
    for f in &r.request.filters {
        text.push_str(&format!(", {}", f.label()));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::vector::{NeighborRequest, QuerySource};

    /// The body over two neighbours without a title or a preview.
    fn body(metric: Option<Metric>) -> String {
        #[derive(Props, Clone, PartialEq)]
        struct P {
            metric: Option<Metric>,
        }
        let mut dom = VirtualDom::new_with_props(
            |p: P| {
                let neighbor = |rank, id: &str| Neighbor {
                    rank,
                    id: id.into(),
                    distance: 0.5,
                    title: None,
                    excerpt: None,
                };
                let result = NeighborResult {
                    request: NeighborRequest {
                        collection: "c".into(),
                        field: "emb".into(),
                        source: QuerySource::Vector(vec![1.0, 0.0]),
                        top_k: 10,
                        exclude_source: true,
                        filters: Vec::new(),
                        ef_search: None,
                    },
                    neighbors: vec![neighbor(1, "n-a"), neighbor(2, "n-b")],
                };
                rsx! {
                    NeighborsBody {
                        metric: p.metric,
                        result,
                        stale: false,
                        running: false,
                        error: None,
                        selected: None,
                        on_select: |_| {},
                    }
                }
            },
            P { metric },
        );
        dom.rebuild_in_place();
        dioxus_ssr::render(&dom)
    }

    #[test]
    fn an_unreported_metric_says_so_and_untitled_rows_show_no_title() {
        let html = body(None);
        assert!(html.contains("metric the server does not report"), "{html}");
        assert!(html.contains("n-a") && html.contains("n-b"), "{html}");
        assert!(!html.contains(">Title<"), "{html}");
        assert!(!html.contains(">Preview<"), "{html}");
    }

    #[test]
    fn a_reported_metric_names_its_distance() {
        let html = body(Some(Metric::L2));
        assert!(html.contains("Squared L2 distance"), "{html}");
        assert!(!html.contains("does not report"), "{html}");
    }
}
