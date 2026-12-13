//! What the inspector writes about a node, an edge and a path. A fact the
//! server did not send says so.

use dioxus::prelude::*;

use crate::components::icon::{Ico, Icon};
use crate::models::format::date;
use crate::models::graph::{GraphEdge, GraphNode, GraphPath, GraphResult, value_text};
use crate::views::graph::glyphs::LegendShape;

/// The properties a node lists, without the name its title already shows.
pub fn node_rows(node: &GraphNode) -> Vec<(String, String)> {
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
pub const EDGE_UNREAD: &str = "Not read here. Expand either end.";

/// `User(u44182)`, or the bare id of a node with no reported kind.
pub fn step_label(graph: &GraphResult, path: &str) -> String {
    graph.node(path).map_or_else(
        || path.to_string(),
        |n| match n.kind {
            Some(k) => format!("{}({})", k.label(), n.id()),
            None => n.id().to_string(),
        },
    )
}

pub fn edge_date(e: &GraphEdge) -> String {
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
pub fn PathSteps(graph: GraphResult, path: GraphPath) -> Element {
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

/// The id at the far end of `e` from `path`.
pub fn step_other(e: &GraphEdge, path: &str) -> String {
    let other = if e.from == path { &e.to } else { &e.from };
    // Only the first `/` splits: an id can hold one.
    other
        .split_once('/')
        .map_or(other.as_str(), |(_, id)| id)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_says_what_the_server_did_not_send() {
        let bare = GraphNode {
            path: "people/a/b".into(),
            kind: None,
            name: None,
            properties: None,
            degree: None,
        };
        let rows = node_rows(&bare);
        let row = |k: &str| rows.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(row("_id"), Some("a/b"));
        assert_eq!(row("properties"), Some(NODE_UNREAD));
        assert_eq!(row("degree"), Some("Not reported"));

        let graph = GraphResult {
            nodes: vec![bare],
            ..GraphResult::default()
        };
        assert_eq!(step_label(&graph, "people/a/b"), "a/b");
        let edge = GraphEdge {
            id: "e".into(),
            relation: "KNOWS".into(),
            from: "people/a/b".into(),
            to: "people/c/d".into(),
            properties: None,
        };
        assert_eq!(step_other(&edge, "people/a/b"), "c/d");
    }
}
