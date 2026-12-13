//! Graph reads on a NodeDB server.
//!
//! A graph is an overlay on one collection: its nodes are that collection's
//! ids. A node path here is `<graph>/<id>`. NodeDB 0.7.0 answers `MATCH`,
//! `GRAPH TRAVERSE` and `GRAPH PATH` on a collection that does not exist with
//! nothing found, so every read first checks, on the same client, that the
//! collection exists.

use async_trait::async_trait;
use nodedb_types::Value;

use super::decode::{bindings, neighborhood, node, path_ids, subgraph};
use super::statement::match_statement;
use crate::models::graph::cypher::parse;
use crate::models::graph::rag::{RagRequest, RagResult, RagSetup};
use crate::models::graph::{GraphBinding, GraphEdge, GraphPath, GraphResult, PathSet, node_path};
use crate::services::error::StudioError;
use crate::services::graph_data::GraphData;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::explorer::records::table;
use crate::services::nodedb::sql::ident;

/// The longest path a search asks for.
const MAX_HOPS: usize = 6;

async fn graph_exists(client: &NativeClient, graph: &str) -> Result<(), StudioError> {
    let name = ident(graph, "graph")?;
    match table(client, &format!("DESCRIBE {name}")).await {
        Ok(_) => Ok(()),
        Err(StudioError::NotFound(_)) => Err(StudioError::UnknownObject {
            kind: "graph",
            id: graph.to_string(),
        }),
        Err(e) => Err(e),
    }
}

/// The id in a node path of `graph`. Text that is not such a path is the id
/// itself, so a user can type either.
fn node_id<'a>(graph: &str, path: &'a str) -> &'a str {
    path.strip_prefix(graph)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(path)
}

/// The edge a path crosses from `from` to `to`: the lightest of the parallel
/// ones, since the server's search minimizes the total weight. An edge with
/// no weight weighs 1.
fn crossed<'a>(around: &'a GraphResult, from: &str, to: &str) -> Option<&'a GraphEdge> {
    let weight = |e: &GraphEdge| {
        e.properties
            .iter()
            .flatten()
            .find(|(k, _)| k == "weight")
            .and_then(|(_, v)| match v {
                Value::Float(w) => Some(*w),
                Value::Integer(w) => Some(*w as f64),
                Value::Decimal(w) => w.to_string().parse().ok(),
                _ => None,
            })
            .unwrap_or(1.0)
    };
    around
        .edges
        .iter()
        .filter(|e| e.from == from && e.to == to)
        .min_by(|a, b| weight(a).total_cmp(&weight(b)))
}

#[async_trait(?Send)]
impl GraphData for NodeDbConnectionService {
    async fn graph_bindings(&self) -> Result<Vec<GraphBinding>, StudioError> {
        bindings(&self.table("SHOW GRAPH STATS").await?)
    }

    async fn run_cypher(
        &self,
        binding: &str,
        query: &str,
        limit: usize,
    ) -> Result<GraphResult, StudioError> {
        let pattern = parse(query).map_err(|e| StudioError::Syntax {
            reason: e.to_string(),
        })?;
        let statement = match_statement(binding, &pattern, limit)?;
        let client = self.client(None)?;
        graph_exists(&client, binding).await?;
        let result = client
            .execute_sql(&statement.sql, &statement.params)
            .await?;
        subgraph(&result, binding, &statement)
    }

    async fn expand_node(
        &self,
        binding: &str,
        path: &str,
        limit: usize,
    ) -> Result<GraphResult, StudioError> {
        let client = self.client(None)?;
        graph_exists(&client, binding).await?;
        let id = node_id(binding, path);
        // ponytail: GRAPH TRAVERSE takes no limit, so a hub's whole
        // neighborhood travels, up to the server's 100,000 visited nodes.
        // Read through MATCH ... LIMIT when that is too slow: it drops the
        // edge properties.
        let result = client
            .execute_sql(
                "GRAPH TRAVERSE IN $1 FROM $2 DEPTH 1 DIRECTION both",
                &[Value::String(binding.into()), Value::String(id.into())],
            )
            .await?;
        neighborhood(&result, binding, id, limit)
    }

    /// The server returns the one shortest path, as node ids. One more read
    /// per hop finds the edge it crosses.
    async fn find_paths(
        &self,
        binding: &str,
        from: &str,
        to: &str,
        max_hops: usize,
    ) -> Result<PathSet, StudioError> {
        let client = self.client(None)?;
        graph_exists(&client, binding).await?;
        let param = |id: &str| Value::String(id.to_string());
        let found = client
            .execute_sql(
                &format!(
                    "GRAPH PATH IN $1 FROM $2 TO $3 MAX_DEPTH {}",
                    max_hops.clamp(1, MAX_HOPS)
                ),
                &[
                    param(binding),
                    param(node_id(binding, from)),
                    param(node_id(binding, to)),
                ],
            )
            .await?;
        let ids = path_ids(&found)?;
        // No path, or a path from a node to itself.
        if ids.len() < 2 {
            return Ok(PathSet::default());
        }
        let mut graph = GraphResult {
            nodes: ids.iter().map(|id| node(binding, id)).collect(),
            ..GraphResult::default()
        };
        for step in ids.windows(2) {
            let result = client
                .execute_sql(
                    "GRAPH TRAVERSE IN $1 FROM $2 DEPTH 1 DIRECTION out",
                    &[param(binding), param(&step[0])],
                )
                .await?;
            let around = neighborhood(&result, binding, &step[0], usize::MAX)?;
            let (a, b) = (node_path(binding, &step[0]), node_path(binding, &step[1]));
            let edge = crossed(&around, &a, &b).ok_or_else(|| StudioError::Refused {
                reason: format!(
                    "The server found a path, but Studio could not read its edge from `{}` to `{}`. Run Find paths again.",
                    step[0], step[1]
                ),
            })?;
            graph.edges.push(edge.clone());
        }
        let path = GraphPath {
            nodes: graph.nodes.iter().map(|n| n.path.clone()).collect(),
            edges: graph.edges.iter().map(|e| e.id.clone()).collect(),
        };
        Ok(PathSet {
            paths: vec![path],
            graph,
        })
    }

    async fn rag_setup(&self) -> Result<RagSetup, StudioError> {
        Err(no_rag())
    }

    async fn rag_search(&self, _request: &RagRequest) -> Result<RagResult, StudioError> {
        Err(no_rag())
    }
}

fn no_rag() -> StudioError {
    StudioError::Unsupported {
        what: "GraphRAG: NodeDB 0.7.0 searches by a vector and cannot make one from a question"
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_path_or_a_bare_id_names_the_same_node() {
        assert_eq!(node_id("g", "g/a/b"), "a/b");
        assert_eq!(node_id("g", "a/b"), "a/b");
        assert_eq!(node_id("g", "gone"), "gone");
        assert_eq!(node_id("g", "g/g/x"), "g/x");
    }

    #[test]
    fn a_path_crosses_the_lightest_parallel_edge() {
        let edge = |id: &str, weight: Option<f64>| GraphEdge {
            id: id.into(),
            relation: "ROAD".into(),
            from: "g/a".into(),
            to: "g/b".into(),
            properties: Some(
                weight
                    .map(|w| ("weight".to_string(), Value::Float(w)))
                    .into_iter()
                    .collect(),
            ),
        };
        let around = GraphResult {
            edges: vec![
                edge("plain", None),
                edge("light", Some(0.5)),
                edge("far", Some(9.0)),
            ],
            ..GraphResult::default()
        };
        let id = |from, to| crossed(&around, from, to).map(|e| e.id.as_str());
        assert_eq!(id("g/a", "g/b"), Some("light"));
        assert_eq!(id("g/b", "g/a"), None);

        let mut around = around;
        around.edges[2].properties = Some(vec![(
            "weight".into(),
            Value::Decimal("0.25".parse().expect("a decimal")),
        )]);
        assert_eq!(
            crossed(&around, "g/a", "g/b").map(|e| e.id.as_str()),
            Some("far")
        );
    }
}
