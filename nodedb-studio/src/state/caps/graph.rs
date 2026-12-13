//! Graph Explorer: what the connected server can serve of the page.

use serde::{Deserialize, Serialize};

use crate::routes::tabs::GraphTab;
use crate::state::connection::Capabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphCaps {
    /// The server reports node kinds, which the Builder's form picks from.
    pub builder: bool,
    /// The server turns a question into a vector: the GraphRAG tab.
    pub rag: bool,
    /// The sample graphs exist: each tab opens with a query on one already
    /// run. Off: a tab opens on the first graph and runs nothing.
    pub samples: bool,
    /// Find paths returns every path in range, so a count of them is true.
    pub every_path: bool,
}

impl GraphCaps {
    /// Everything: the mock.
    pub fn all() -> Self {
        Self {
            builder: true,
            rag: true,
            samples: true,
            every_path: true,
        }
    }

    /// A NodeDB 0.7 server.
    pub fn nodedb_0_7() -> Self {
        Self {
            // A node is an id in one collection. No statement reports a kind.
            // ponytail: the Cypher tab writes the same patterns. Give the
            // form optional labels when someone asks for it on a server.
            builder: false,
            // GRAPH RAG FUSION takes a query vector, and nothing makes one.
            rag: false,
            samples: false,
            // GRAPH PATH answers the one shortest path.
            every_path: false,
        }
    }

    /// The Graph tabs offered, in display order.
    pub fn tabs(self) -> Vec<GraphTab> {
        GraphTab::ALL
            .iter()
            .copied()
            .filter(|t| match t {
                GraphTab::Cypher => true,
                GraphTab::Builder => self.builder,
                GraphTab::GraphRag => self.rag,
            })
            .collect()
    }

    /// `tab` when offered, else Cypher.
    pub fn tab(self, tab: GraphTab) -> GraphTab {
        if self.tabs().contains(&tab) {
            tab
        } else {
            GraphTab::Cypher
        }
    }
}

/// The flags of `caps`. No connection offers everything: the screen is
/// unreachable then.
pub fn graph_caps(caps: Option<&Capabilities>) -> GraphCaps {
    caps.map_or_else(GraphCaps::all, |c| c.graph_caps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::gates::test_caps;

    #[test]
    fn the_mock_and_no_connection_offer_everything() {
        for caps in [Some(test_caps()), None] {
            let c = graph_caps(caps.as_ref());
            assert_eq!(c.tabs(), GraphTab::ALL);
            assert_eq!(c.tab(GraphTab::Builder), GraphTab::Builder);
        }
    }

    #[test]
    fn nodedb_0_7_offers_cypher_only() {
        let c = GraphCaps::nodedb_0_7();
        assert_eq!(c.tabs(), [GraphTab::Cypher]);
        assert_eq!(c.tab(GraphTab::GraphRag), GraphTab::Cypher);
        assert!(!c.samples);
    }

    #[test]
    fn a_profile_saved_before_the_flags_offers_them() {
        let old = r#"{"graph":true,"vector":true,"events":true,"timeseries":true,"spatial":true,"search":true,"sync":true,"cluster":true,"readonly":false}"#;
        let caps: Capabilities = sonic_rs::from_str(old).expect("loads");
        assert_eq!(caps.graph_caps, GraphCaps::all());
    }
}
