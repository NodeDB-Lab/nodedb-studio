//! Decoders of the graph statements' answers.
//!
//! `MATCH` answers node ids and, per relationship, the text
//! `left|label|right` in the order the pattern names them: for `<-` that is
//! the reverse of the stored direction (checked live). `GRAPH TRAVERSE`
//! answers one typed object. `GRAPH PATH` answers JSON text. None of them
//! reports a node's kind, fields or degree.

use nodedb_client::QueryResult;
use nodedb_types::Value;
use serde::Deserialize;

use super::statement::MatchStatement;
use crate::models::graph::cypher::Way;
use crate::models::graph::{GraphBinding, GraphEdge, GraphNode, GraphResult, node_path};
use crate::services::decode::{Table, decode_rows};
use crate::services::error::StudioError;
use crate::services::nodedb::explorer::graph::{edge_label, malformed, studio_id, text};

/// The columns of `SHOW GRAPH STATS` (`encode_compact_response`).
const STATS: [&str; 5] = [
    "collection",
    "node_count",
    "edge_count",
    "distinct_label_count",
    "labels",
];

/// The graphs `SHOW GRAPH STATS` lists: every collection that holds edges.
pub(super) fn bindings(stats: &Table) -> Result<Vec<GraphBinding>, StudioError> {
    #[derive(Deserialize)]
    struct Label {
        label: String,
    }
    let mut out = decode_rows(stats, &STATS, |r| {
        let count = |column: &str| {
            let cell = r.field(column)?;
            cell.parse::<u64>()
                .map_err(|_| malformed(format!("SHOW GRAPH STATS {column} is `{cell}`")))
        };
        let labels: Vec<Label> = sonic_rs::from_str(r.field("labels")?)
            .map_err(|e| malformed(format!("SHOW GRAPH STATS labels: {e}")))?;
        Ok(GraphBinding {
            name: r.field("collection")?.to_string(),
            kinds: None,
            relations: labels.into_iter().map(|l| l.label).collect(),
            nodes: count("node_count")?,
            edges: count("edge_count")?,
        })
    })?;
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub(super) fn node(graph: &str, id: &str) -> GraphNode {
    GraphNode {
        path: node_path(graph, id),
        kind: None,
        name: None,
        properties: None,
        degree: None,
    }
}

fn edge(
    graph: &str,
    (from, label, to): (&str, &str, &str),
    edge_id: &str,
    properties: Option<Vec<(String, Value)>>,
) -> GraphEdge {
    GraphEdge {
        id: studio_id(from, label, to, edge_id),
        relation: label.to_string(),
        from: node_path(graph, from),
        to: node_path(graph, to),
        properties,
    }
}

/// The subgraph the matches of `m` walk on `graph`. Each row holds both
/// ends of each edge, so no edge points outside the result.
pub(super) fn subgraph(
    result: &QueryResult,
    graph: &str,
    m: &MatchStatement,
) -> Result<GraphResult, StudioError> {
    let at = |name: &str| {
        result
            .columns
            .iter()
            .position(|c| c == name)
            .ok_or_else(|| StudioError::UnexpectedColumns {
                expected: name.to_string(),
                got: result.columns.join(", "),
            })
    };
    let hops = m
        .hops
        .iter()
        .enumerate()
        .map(|(h, hop)| {
            Ok((
                at(&hop.left)?,
                at(&format!("e{h}"))?,
                at(&hop.right)?,
                at(&format!("i{h}"))?,
                hop.way,
            ))
        })
        .collect::<Result<Vec<_>, StudioError>>()?;
    let mut out = GraphResult {
        truncated: result.rows.len() > m.cap,
        ..GraphResult::default()
    };
    for row in result.rows.iter().take(m.cap) {
        let cell = |i: usize| {
            row.get(i)
                .and_then(text)
                .ok_or_else(|| malformed(format!("MATCH column {} is not text", result.columns[i])))
        };
        for &(left, edge_text, right, edge_id, way) in &hops {
            let (left, right) = (cell(left)?, cell(right)?);
            let label = edge_label(cell(edge_text)?, left, right)?;
            let (from, to) = match way {
                Way::Out => (left, right),
                Way::In => (right, left),
            };
            out.merge(&GraphResult {
                nodes: vec![node(graph, left), node(graph, right)],
                edges: vec![edge(graph, (from, label, to), cell(edge_id)?, None)],
                truncated: false,
            });
        }
    }
    Ok(out)
}

/// The one cell of a `GRAPH` statement's `result` column. `None` when the
/// server answers no row.
fn cell(result: &QueryResult) -> Result<Option<&Value>, StudioError> {
    if result.columns != ["result"] {
        return Err(StudioError::UnexpectedColumns {
            expected: "result".to_string(),
            got: result.columns.join(", "),
        });
    }
    Ok(result.rows.first().and_then(|r| r.first()))
}

/// `start`, its first `limit` neighbors in the server's order, and the edges
/// between them, from a `GRAPH TRAVERSE ... DEPTH 1`. An edge to a node past
/// the limit, or past the server's own visit cap, is left out, and the
/// result says it is cut.
pub(super) fn neighborhood(
    result: &QueryResult,
    graph: &str,
    start: &str,
    limit: usize,
) -> Result<GraphResult, StudioError> {
    let Some(Value::Object(top)) = cell(result)? else {
        return Err(malformed("GRAPH TRAVERSE did not answer an object".into()));
    };
    let list = |key: &str| match top.get(key) {
        Some(Value::Array(items)) => Ok(items),
        _ => Err(malformed(format!("GRAPH TRAVERSE has no `{key}` list"))),
    };
    fn part<'a>(item: &'a Value, key: &str) -> Result<&'a str, StudioError> {
        let Value::Object(fields) = item else {
            return Err(malformed("a GRAPH TRAVERSE item is not an object".into()));
        };
        fields
            .get(key)
            .and_then(text)
            .ok_or_else(|| malformed(format!("a GRAPH TRAVERSE item has no text `{key}`")))
    }

    let mut out = GraphResult::default();
    let mut neighbors = 0;
    for item in list("nodes")? {
        let id = part(item, "id")?;
        if id != start {
            neighbors += 1;
            if neighbors > limit {
                out.truncated = true;
                continue;
            }
        }
        out.nodes.push(node(graph, id));
    }
    for item in list("edges")? {
        let ends = (part(item, "from")?, part(item, "label")?, part(item, "to")?);
        let Value::Object(fields) = item else {
            continue;
        };
        let Some(Value::Object(properties)) = fields.get("properties") else {
            return Err(malformed(
                "a GRAPH TRAVERSE edge has no `properties`".into(),
            ));
        };
        let mut properties: Vec<(String, Value)> = properties
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        properties.sort_by(|a, b| a.0.cmp(&b.0));
        // Only a parallel edge carries an id.
        let edge_id = if fields.contains_key("id") {
            part(item, "id")?
        } else {
            ""
        };
        let found = edge(graph, ends, edge_id, Some(properties));
        if out.node(&found.from).is_some() && out.node(&found.to).is_some() {
            out.edges.push(found);
        } else {
            out.truncated = true;
        }
    }
    Ok(out)
}

/// The node ids of a `GRAPH PATH`, start to end. Empty when there is none.
pub(super) fn path_ids(result: &QueryResult) -> Result<Vec<String>, StudioError> {
    match cell(result)? {
        None => Ok(Vec::new()),
        Some(Value::String(json)) => {
            sonic_rs::from_str(json).map_err(|e| malformed(format!("GRAPH PATH: {e}")))
        }
        Some(_) => Err(malformed("GRAPH PATH did not answer text".into())),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::models::graph::cypher::parse;
    use crate::services::nodedb::graph::statement::match_statement;

    fn s(text: &str) -> Value {
        Value::String(text.into())
    }

    fn answer(columns: &[&str], rows: Vec<Vec<Value>>) -> QueryResult {
        QueryResult {
            columns: columns.iter().map(|c| c.to_string()).collect(),
            rows,
            rows_affected: 0,
            command: None,
        }
    }

    fn object(fields: &[(&str, Value)]) -> Value {
        Value::Object(
            fields
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        )
    }

    #[test]
    fn a_stats_row_is_a_graph_with_its_labels_and_no_kinds() {
        let columns = STATS.map(String::from).to_vec();
        let row = |name: &str, nodes: &str| {
            [
                name,
                nodes,
                "6",
                "2",
                r#"[{"count":4,"label":"KNOWS"},{"count":2,"label":"WORKS_AT"}]"#,
            ]
            .map(String::from)
            .to_vec()
        };
        let table = |rows| Table {
            columns: columns.clone(),
            rows,
        };
        let listed = bindings(&table(vec![row("b", "5"), row("a", "5")])).expect("reads");
        assert_eq!(listed[0].name, "a");
        assert_eq!((listed[1].nodes, listed[1].edges), (5, 6));
        assert_eq!(listed[1].relations, ["KNOWS", "WORKS_AT"]);
        assert_eq!(listed[1].kinds, None);
        assert!(bindings(&table(vec![row("b", "many")])).is_err());
        assert!(matches!(
            bindings(&Table {
                columns: vec!["setting".into()],
                rows: vec![vec![String::new()]],
            }),
            Err(StudioError::UnexpectedColumns { .. })
        ));
    }

    #[test]
    fn a_match_row_is_drawn_in_the_stored_direction() {
        let p = parse("MATCH (a)<-[:KNOWS]-(b)-->(c) RETURN a LIMIT 2").expect("parses");
        let m = match_statement("g", &p, 50).expect("writes");
        let columns = ["n0", "n1", "n2", "e0", "i0", "e1", "i1"];
        let row = |c: &str, label: &str| {
            let second = format!("a|{label}|{c}");
            ["bob", "a", c, "bob|KNOWS|a", "x1", &second, ""]
                .map(s)
                .to_vec()
        };
        let rows = vec![row("acme", "AT"), row("bob", "KNOWS"), row("dan", "KNOWS")];
        let g = subgraph(&answer(&columns, rows.clone()), "g", &m).expect("reads");
        // `bob|KNOWS|a` on an inbound hop is the edge a -> bob.
        let first = &g.edges[0];
        assert_eq!(
            (first.id.as_str(), first.from.as_str(), first.to.as_str()),
            ("a|KNOWS|bob#x1", "g/a", "g/bob")
        );
        let ids: Vec<_> = g.edges.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["a|KNOWS|bob#x1", "a|AT|acme", "a|KNOWS|bob"]);
        assert!(g.truncated, "the third row is past LIMIT 2");
        assert!(g.node("g/dan").is_none());
        assert_eq!((&first.properties, &g.nodes[0].properties), (&None, &None));
        assert!(
            !subgraph(&answer(&columns, rows[..2].to_vec()), "g", &m)
                .expect("r")
                .truncated
        );

        assert!(matches!(
            subgraph(&answer(&["n0"], Vec::new()), "g", &m),
            Err(StudioError::UnexpectedColumns { .. })
        ));
        let mut odd = row("acme", "AT");
        odd[3] = s("bob|KNOWS|zed");
        assert!(subgraph(&answer(&columns, vec![odd]), "g", &m).is_err());
    }

    fn walk(nodes: &[&str], edges: &[(&str, &str, Option<&str>)]) -> QueryResult {
        let nodes = nodes.iter().map(|n| object(&[("id", s(n))])).collect();
        let edges = edges
            .iter()
            .map(|(from, to, id)| {
                let mut e = vec![
                    ("from", s(from)),
                    ("to", s(to)),
                    ("label", s("KNOWS")),
                    ("properties", object(&[("since", Value::Integer(2020))])),
                ];
                e.extend(id.map(|i| ("id", s(i))));
                object(&e)
            })
            .collect();
        answer(
            &["result"],
            vec![vec![object(&[
                ("nodes", Value::Array(nodes)),
                ("edges", Value::Array(edges)),
            ])]],
        )
    }

    #[test]
    fn a_neighborhood_keeps_the_first_neighbors_and_says_it_is_cut() {
        let r = walk(
            &["a", "b", "c"],
            &[("a", "b", None), ("a", "b", Some("k")), ("c", "a", None)],
        );
        let all = neighborhood(&r, "g", "a", 2).expect("reads");
        assert_eq!(
            (all.nodes.len(), all.edges.len(), all.truncated),
            (3, 3, false)
        );
        assert_eq!(all.edges[1].id, "a|KNOWS|b#k");
        assert_eq!(
            all.edges[0].properties,
            Some(vec![("since".to_string(), Value::Integer(2020))])
        );
        let few = neighborhood(&r, "g", "a", 1).expect("reads");
        assert_eq!(
            (few.nodes.len(), few.edges.len(), few.truncated),
            (2, 2, true)
        );
    }

    #[test]
    fn an_edge_to_a_node_the_answer_does_not_hold_marks_the_result_cut() {
        let r = walk(&["a", "b"], &[("a", "b", None), ("a", "far", None)]);
        let g = neighborhood(&r, "g", "a", 25).expect("reads");
        assert_eq!((g.edges.len(), g.truncated), (1, true));
    }

    #[test]
    fn an_answer_of_another_shape_is_an_error() {
        let empty = walk(&[], &[]);
        assert_eq!(
            neighborhood(&empty, "g", "a", 5).expect("no neighbors"),
            GraphResult::default()
        );
        for bad in [
            answer(&["setting"], vec![vec![s("")]]),
            answer(&["result"], vec![vec![s("{}")]]),
            answer(&["result"], vec![vec![Value::Object(HashMap::new())]]),
            answer(&["result"], Vec::new()),
        ] {
            assert!(neighborhood(&bad, "g", "a", 5).is_err());
        }
    }

    #[test]
    fn a_path_is_its_node_ids_in_order() {
        let path = |v| path_ids(&answer(&["result"], vec![vec![v]]));
        assert_eq!(
            path(s(r#"["a","o'n|x/y"]"#)).expect("reads"),
            ["a", "o'n|x/y"]
        );
        assert!(path(s("[]")).expect("reads").is_empty());
        assert!(path(s("nope")).is_err());
        assert!(path(Value::Integer(1)).is_err());
        assert!(path_ids(&answer(&["setting"], Vec::new())).is_err());
    }
}
