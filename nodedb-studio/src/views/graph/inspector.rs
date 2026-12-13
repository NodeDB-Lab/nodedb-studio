//! The selection inspector: the selected node or edge, what Expand and Find
//! paths do with it, and the path its result draws.
//!
//! One body serves the Cypher tab's Selection panel and the Builder's Node
//! details panel. `Flavor` picks the sections each shows.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::components::icon::{Ico, Icon};
use crate::models::collection::{Attached, Collection};
use crate::models::format::date;
use crate::models::graph::{GraphEdge, GraphNode, GraphPath, GraphResult, value_text};
use crate::routes::Route;
use crate::services::backend::Backend;
use crate::state::explorer::{
    CollectionTab, RecordView, Selected, select_collection, select_record,
};
use crate::state::graph::{CanvasState, EXPAND_LIMIT, Notice, PATH_HOPS, Pick, target_kind};
use crate::views::graph::glyphs::{LegendShape, kind_tone};

/// Which sections the inspector shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// The Cypher tab: the path to where the query ends.
    Selection,
    /// The Builder tab: actions, Open record, and the node's relations.
    Details,
}

/// The properties a node lists, without the name its title already shows.
fn rows(node: &GraphNode) -> Vec<(String, String)> {
    let mut out = vec![("_id".to_string(), node.id().to_string())];
    match &node.properties {
        None => out.push(("properties".to_string(), NODE_UNREAD.to_string())),
        Some(properties) => {
            for (k, v) in properties {
                if k == "name" && node.name.is_some() {
                    continue;
                }
                out.push((k.clone(), value_text(v)));
            }
        }
    }
    out.push((
        "degree".to_string(),
        node.degree.map_or_else(
            || "Not reported".to_string(),
            |d| format!("out: {} · in: {}", d.out, d.inbound),
        ),
    ));
    out
}

/// What stands in for properties a graph read does not bring.
const NODE_UNREAD: &str = "Not read here. Open the record.";
const EDGE_UNREAD: &str = "Not read here. Expand either end.";

/// `User(u44182)`, or the bare id of a node with no reported kind.
fn step_label(graph: &GraphResult, path: &str) -> String {
    graph.node(path).map_or_else(
        || path.to_string(),
        |n| match n.kind {
            Some(k) => format!("{}({})", k.label(), n.id()),
            None => n.id().to_string(),
        },
    )
}

fn edge_date(e: &GraphEdge) -> String {
    e.properties
        .iter()
        .flatten()
        .find(|(k, _)| k == "created_at")
        .and_then(|(_, v)| match v {
            nodedb_types::Value::DateTime(t) | nodedb_types::Value::NaiveDateTime(t) => {
                Some(date(t.unix_secs(), 0))
            }
            _ => None,
        })
        .unwrap_or_default()
}

#[component]
fn PathSteps(graph: GraphResult, path: GraphPath) -> Element {
    rsx! {
        ol { class: "path-steps",
            for (i, node) in path.nodes.iter().enumerate() {
                {
                    let kind = graph.node(node).and_then(|n| n.kind);
                    let relation = path
                        .edges
                        .get(i)
                        .and_then(|id| graph.edge(id))
                        .map(|e| e.relation.clone());
                    rsx! {
                        li { key: "{node}",
                            span { class: "path-node",
                                if let Some(k) = kind {
                                    LegendShape { kind: k }
                                }
                                "{step_label(&graph, node)}"
                            }
                            if let Some(rel) = relation {
                                span { class: "path-hop",
                                    Ico { icon: Icon::ArrowDown, size: 14 }
                                    span { class: "badge gray", "{rel}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn GraphInspector(
    /// The run's result, before anything expanded into it.
    result: GraphResult,
    canvas: Signal<CanvasState>,
    binding: String,
    flavor: Flavor,
    /// The Explorer's catalog, to know which records open there.
    catalog: Vec<Collection>,
) -> Element {
    let backend = use_context::<Rc<dyn Backend>>();
    let nav = use_navigator();
    let mut selected = use_context::<Signal<Option<Selected>>>();
    let mut view = use_context::<Signal<RecordView>>();
    // The node Find paths heads for, as the user types it.
    let mut heading = use_signal(String::new);

    let state = canvas.read().clone();
    let visible = state.visible(&result);
    let Some(pick) = state.effective_pick(&visible) else {
        return rsx! { div { class: "empty-state", p { "Nothing is selected." } } };
    };

    let node: Option<GraphNode> = match &pick {
        Pick::Node(p) => visible.node(p).cloned(),
        Pick::Edge(_) => None,
    };
    let edge: Option<GraphEdge> = match &pick {
        Pick::Edge(id) => visible.edge(id).cloned(),
        Pick::Node(_) => None,
    };

    if let Some(e) = edge {
        let ends = [("From", e.from.clone()), ("To", e.to.clone())];
        return rsx! {
            div { class: "inspector graph-inspector",
                div { class: "inspector-head",
                    span { class: "badge gray", "{e.relation}" }
                    h3 { class: "inspector-title", "Edge" }
                }
                div { class: "kv",
                    div { class: "kv-row", span { "_id" } span { class: "mono", "{e.id}" } }
                    div { class: "kv-row", span { "relation" } span { "{e.relation}" } }
                    for (label, path) in ends {
                        div { key: "{label}", class: "kv-row",
                            span { "{label}" }
                            button {
                                class: "link-btn mono",
                                title: "Select {path}",
                                onclick: move |_| canvas.write().select(Pick::Node(path.clone())),
                                "{path}"
                            }
                        }
                    }
                    for (k, v) in e.properties.iter().flatten() {
                        div { key: "{k}", class: "kv-row", span { "{k}" } span { class: "mono", "{value_text(v)}" } }
                    }
                    if e.properties.is_none() {
                        div { class: "kv-row", span { "properties" } span { "{EDGE_UNREAD}" } }
                    }
                }
            }
        };
    }

    let Some(node) = node else {
        return rsx! {};
    };
    let target = target_kind(&result, &visible, &node.path);
    let paths = state.paths_for(&result, &node.path);
    let shown = paths
        .get(state.path_ix.min(paths.len().saturating_sub(1)))
        .cloned();
    let busy = state.busy;
    let in_catalog = catalog.iter().any(|c| c.name == node.collection());
    let record_title = if in_catalog {
        format!("Open {} in the Explorer", node.path)
    } else {
        format!("{} is not in this database's catalog", node.collection())
    };
    let to = heading.read().trim().to_string();
    let itself = to == node.path || to == node.id();
    let findable = !busy && !to.is_empty() && !itself;
    let find_title = if to.is_empty() {
        "Type the node the path ends at".to_string()
    } else if itself {
        "The path already starts at this node".to_string()
    } else {
        format!("Find paths to {to} in {binding}")
    };
    // What the path below leads to: a found node, else the run's end kind.
    let path_end = if state.searched {
        shown
            .as_ref()
            .and_then(|p| p.nodes.last())
            .map(|n| step_label(&visible, n))
    } else {
        target.map(|k| k.label().to_string())
    };

    let expand = {
        let (backend, binding, result, path) = (
            backend.clone(),
            binding.clone(),
            result.clone(),
            node.path.clone(),
        );
        let title = node.title();
        move |_| {
            let (backend, binding, result, path, title) = (
                backend.clone(),
                binding.clone(),
                result.clone(),
                path.clone(),
                title.clone(),
            );
            canvas.write().busy = true;
            let run = canvas.peek().run;
            spawn_forever(async move {
                let read = backend.expand_node(&binding, &path, EXPAND_LIMIT).await;
                if canvas.peek().run != run {
                    return;
                }
                let mut c = canvas.write();
                c.busy = false;
                c.notice = Some(match read {
                    Ok(found) => {
                        let (n, e) = c.absorb(&result, &found);
                        let mut text = if n + e == 0 {
                            format!("No new neighbors for {title}.")
                        } else {
                            format!("Added {n} nodes and {e} edges around {title}.")
                        };
                        if found.truncated {
                            text.push_str(&format!(
                                " More neighbors exist than the {EXPAND_LIMIT} read."
                            ));
                        }
                        Notice { error: false, text }
                    }
                    Err(err) => Notice {
                        error: true,
                        text: format!("Expand failed: {err}"),
                    },
                });
            });
        }
    };

    let find = {
        let (backend, binding, result, path) = (
            backend.clone(),
            binding.clone(),
            result.clone(),
            node.path.clone(),
        );
        move |_| {
            let (backend, binding, result, path, to) = (
                backend.clone(),
                binding.clone(),
                result.clone(),
                path.clone(),
                to.clone(),
            );
            canvas.write().busy = true;
            let (run, pick) = (canvas.peek().run, canvas.peek().pick.clone());
            spawn_forever(async move {
                let read = backend.find_paths(&binding, &path, &to, PATH_HOPS).await;
                if canvas.peek().run != run {
                    return;
                }
                let mut c = canvas.write();
                c.busy = false;
                // The path list belongs to the node the search began at.
                if c.pick != pick {
                    return;
                }
                c.notice = Some(match read {
                    Ok(set) => {
                        c.absorb(&result, &set.graph);
                        let n = set.paths.len();
                        c.paths = set.paths;
                        c.path_ix = 0;
                        c.searched = true;
                        Notice {
                            error: false,
                            text: match n {
                                0 => format!(
                                    "No path to {to} within {PATH_HOPS} hops in {binding}. Edges run one way: check the id, or start from the other end."
                                ),
                                1 => {
                                    format!("1 path to {to} within {PATH_HOPS} hops in {binding}.")
                                }
                                _ => format!(
                                    "{n} paths to {to} within {PATH_HOPS} hops in {binding}."
                                ),
                            },
                        }
                    }
                    Err(err) => Notice {
                        error: true,
                        text: format!("Find paths failed: {err}"),
                    },
                });
            });
        }
    };

    let open_record = {
        let (collection, id) = (node.collection().to_string(), node.id().to_string());
        move |_| {
            select_record(&mut selected, &mut view, &collection, &id);
            nav.push(Route::Explorer {});
        }
    };

    let relations: Vec<(GraphEdge, String, String, String)> = visible
        .edges_of(&node.path)
        .take(5)
        .map(|e| {
            let other = if e.from == node.path { &e.to } else { &e.from };
            let o = visible.node(other);
            let meta = o
                .and_then(|n| n.property("total"))
                .map(|v| format!("${}", value_text(v)))
                .unwrap_or_default();
            (e.clone(), other.clone(), meta, edge_date(e))
        })
        .collect();
    let total_edges = node.degree.map(|d| d.out + d.inbound);
    let graph_collection = catalog
        .iter()
        .find(|c| c.name == node.collection() && c.has(Attached::Graph))
        .map(|c| c.name.clone());
    let first_relation = visible
        .edges_of(&node.path)
        .next()
        .map(|e| e.relation.clone());
    let open_edges = {
        let collection = node.collection().to_string();
        move |_| {
            select_collection(&mut selected, &mut view, &collection);
            {
                let mut v = view.write();
                v.tab = CollectionTab::Graph;
                v.relation.clone_from(&first_relation);
            }
            nav.push(Route::Explorer {});
        }
    };
    let title = node.title();
    let paths_count = paths.len();
    let path_ix = state.path_ix.min(paths_count.saturating_sub(1));

    rsx! {
        div { class: "inspector graph-inspector",
            div { class: "inspector-head",
                if let Some(k) = node.kind {
                    LegendShape { kind: k }
                    span { class: "{kind_tone(k)}", "{k.label()}" }
                }
                h3 { class: "inspector-title", "{title}" }
            }
            div { class: "kv",
                for (k, v) in rows(&node) {
                    div { key: "{k}", class: "kv-row",
                        span { "{k}" }
                        span { class: "mono", "{v}" }
                    }
                }
            }
            if flavor == Flavor::Details {
                div { class: "inspector-section", "Actions" }
            }
            div { class: "button-pair graph-actions",
                button {
                    class: "btn",
                    disabled: busy,
                    title: "Add this node's neighbors from {binding}",
                    onclick: expand,
                    Ico { icon: Icon::Maximize, size: 16 }
                    "Expand"
                }
                button {
                    class: "btn",
                    disabled: !findable,
                    title: "{find_title}",
                    onclick: find,
                    Ico { icon: Icon::GitFork, size: 16 }
                    "Find paths"
                }
                if flavor == Flavor::Details || node.properties.is_none() {
                    button {
                        class: "btn",
                        disabled: !in_catalog,
                        title: "{record_title}",
                        onclick: open_record,
                        Ico { icon: Icon::FileText, size: 16 }
                        "Open record"
                    }
                }
            }
            div { class: "field inline",
                label { r#for: "path-to", "Path to" }
                input {
                    id: "path-to",
                    class: "input mono",
                    list: "path-ends",
                    placeholder: "node id",
                    value: "{heading}",
                    oninput: move |e| heading.set(e.value()),
                }
                datalist { id: "path-ends",
                    for n in visible.nodes.iter().filter(|n| n.path != node.path) {
                        option { key: "{n.path}", value: "{n.path}" }
                    }
                }
            }
            if let Some(n) = state.notice.clone() {
                div {
                    class: if n.error { "callout err" } else { "callout info" },
                    role: if n.error { "alert" } else { "status" },
                    Ico { icon: if n.error { Icon::CircleAlert } else { Icon::Info }, size: 16 }
                    span { "{n.text}" }
                }
            }
            if flavor == Flavor::Selection || state.searched {
                if let (Some(p), Some(end)) = (shown, path_end) {
                    div { class: "inspector-section path-title",
                        Ico { icon: Icon::GitFork, size: 16 }
                        "Path to {end}"
                        if paths_count > 1 {
                            span { class: "path-pager",
                                button {
                                    class: "icon-btn sm",
                                    disabled: path_ix == 0,
                                    "aria-label": "Previous path",
                                    onclick: move |_| { let mut c = canvas.write(); c.path_ix = c.path_ix.saturating_sub(1); },
                                    Ico { icon: Icon::ChevronLeft, size: 14 }
                                }
                                span { "{path_ix + 1} of {paths_count}" }
                                button {
                                    class: "icon-btn sm",
                                    disabled: path_ix + 1 >= paths_count,
                                    "aria-label": "Next path",
                                    onclick: move |_| { canvas.write().path_ix += 1; },
                                    Ico { icon: Icon::ChevronRight, size: 14 }
                                }
                            }
                        }
                    }
                    PathSteps { graph: visible.clone(), path: p }
                }
            }
            if flavor == Flavor::Details && !relations.is_empty() {
                div { class: "inspector-section", "Relations" }
                div { class: "relation-list",
                    for (e, other, meta, when) in relations {
                        button {
                            key: "{e.id}",
                            class: "relation-row",
                            title: "Select {other}",
                            onclick: move |_| canvas.write().select(Pick::Node(other.clone())),
                            span { class: "relation-kind", "{e.relation}" }
                            span { class: "relation-other mono", "{step_other(&e, &node.path)}" }
                            span { class: "relation-meta", "{meta}" }
                            span { class: "relation-date", "{when}" }
                        }
                    }
                }
                if let Some(c) = graph_collection {
                    button {
                        class: "link-btn",
                        title: "Open the {c} edges in the Explorer",
                        onclick: open_edges,
                        if let Some(n) = total_edges {
                            "View all {n} edges"
                        } else {
                            "View all edges"
                        }
                        Ico { icon: Icon::ChevronRight, size: 14 }
                    }
                }
            }
        }
    }
}

/// The id at the far end of `e` from `path`.
fn step_other(e: &GraphEdge, path: &str) -> String {
    let other = if e.from == path { &e.to } else { &e.from };
    other.rsplit('/').next().unwrap_or(other).to_string()
}
