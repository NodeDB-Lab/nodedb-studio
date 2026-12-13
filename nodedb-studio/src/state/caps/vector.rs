//! Vector: what the connected server can serve of the Vector screen.

use serde::{Deserialize, Serialize};

use crate::routes::tabs::VectorTab;
use crate::state::connection::Capabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default = "VectorCaps::all")]
pub struct VectorCaps {
    /// The Projection tab: a sample of an index drawn in two dimensions.
    pub projection: bool,
    /// The Designer links that create or edit a vector index.
    pub index_edits: bool,
}

impl VectorCaps {
    /// Everything: the mock.
    pub fn all() -> Self {
        Self {
            projection: true,
            index_edits: true,
        }
    }

    /// A NodeDB 0.7 server.
    pub fn nodedb_0_7() -> Self {
        Self {
            // ponytail: the server has no sample statement, and Studio's
            // reduction is not wired to a read. Add it when someone asks.
            projection: false,
            // Studio does not create, tune or drop a vector index on 0.7.
            index_edits: false,
        }
    }

    /// The Vector tabs offered, in display order.
    pub fn tabs(self) -> Vec<VectorTab> {
        VectorTab::ALL
            .iter()
            .copied()
            .filter(|t| match t {
                VectorTab::Search | VectorTab::Index => true,
                VectorTab::Projection => self.projection,
            })
            .collect()
    }

    /// `tab` when offered, else Search.
    pub fn tab(self, tab: VectorTab) -> VectorTab {
        if self.tabs().contains(&tab) {
            tab
        } else {
            VectorTab::Search
        }
    }
}

/// The flags of `caps`. No connection offers everything: the screen is
/// unreachable then.
pub fn vector_caps(caps: Option<&Capabilities>) -> VectorCaps {
    caps.map_or_else(VectorCaps::all, |c| c.vector_caps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::gates::test_caps;

    #[test]
    fn the_mock_and_no_connection_offer_everything() {
        for caps in [Some(test_caps()), None] {
            let c = vector_caps(caps.as_ref());
            assert_eq!(c.tabs(), VectorTab::ALL);
            assert_eq!(c.tab(VectorTab::Projection), VectorTab::Projection);
            assert!(c.index_edits);
        }
    }

    #[test]
    fn nodedb_0_7_offers_search_and_index_status() {
        let c = VectorCaps::nodedb_0_7();
        assert_eq!(c.tabs(), [VectorTab::Search, VectorTab::Index]);
        assert_eq!(c.tab(VectorTab::Projection), VectorTab::Search);
        assert_eq!(c.tab(VectorTab::Index), VectorTab::Index);
        assert!(!c.index_edits);
    }

    #[test]
    fn a_profile_saved_before_the_flags_offers_them() {
        let old = r#"{"graph":true,"vector":true,"events":true,"timeseries":true,"spatial":true,"search":true,"sync":true,"cluster":true,"readonly":false}"#;
        let caps: Capabilities = sonic_rs::from_str(old).expect("loads");
        assert_eq!(caps.vector_caps, VectorCaps::all());
    }
}
