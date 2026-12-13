//! Search: what the connected server can serve of the Search screen.

use serde::{Deserialize, Serialize};

use crate::models::search::SearchMode;
use crate::routes::tabs::SearchTab;
use crate::state::connection::Capabilities;
use crate::state::search::IndexTab;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default = "SearchCaps::all")]
pub struct SearchCaps {
    /// The server runs text through an index's analyzer: the Analyze tab.
    pub analyze: bool,
    /// The server reports an index's state, counts and builds: the
    /// Coverage and Activity tabs, the Build history, and a reviewed
    /// rebuild plan. Off: a rebuild is one REINDEX of the collection.
    pub index_reports: bool,
    /// Semantic and Hybrid search, and Compare modes. Off: Keyword only.
    pub vector_modes: bool,
    /// The Designer answers on this backend: the links that open it.
    pub designer: bool,
}

impl SearchCaps {
    /// Everything: the mock.
    pub fn all() -> Self {
        Self {
            analyze: true,
            index_reports: true,
            vector_modes: true,
            designer: true,
        }
    }

    /// A NodeDB 0.7 server.
    pub fn nodedb_0_7() -> Self {
        Self {
            // No statement shows an analyzer's tokens.
            analyze: false,
            // SHOW INDEXES has no state, count or analyzer column, and
            // REINDEX runs no job.
            index_reports: false,
            // ponytail: Studio serves keyword search only. The server ranks
            // by vector and fuses (`rrf_score`). Add both when asked.
            vector_modes: false,
            // The Designer has no NodeDB backend yet.
            designer: false,
        }
    }
}

/// The flags of `caps`. No connection offers everything: the screen is
/// unreachable then.
pub fn search_caps(caps: Option<&Capabilities>) -> SearchCaps {
    caps.map_or_else(SearchCaps::all, |c| c.search_caps)
}

impl SearchCaps {
    /// The Search tabs offered, in display order.
    pub fn tabs(self) -> Vec<SearchTab> {
        SearchTab::ALL
            .iter()
            .copied()
            .filter(|t| match t {
                SearchTab::Results | SearchTab::Indexes => true,
                SearchTab::Analyze => self.analyze,
            })
            .collect()
    }

    /// `tab` when offered, else Search.
    pub fn tab(self, tab: SearchTab) -> SearchTab {
        if self.tabs().contains(&tab) {
            tab
        } else {
            SearchTab::Results
        }
    }

    /// The retrieval modes offered.
    pub fn modes(self) -> Vec<SearchMode> {
        SearchMode::ALL
            .into_iter()
            .filter(|m| self.vector_modes || !m.uses_vector())
            .collect()
    }

    /// The Index details tabs offered, in display order.
    pub fn index_tabs(self) -> Vec<IndexTab> {
        IndexTab::ALL
            .into_iter()
            .filter(|t| match t {
                IndexTab::Definition => true,
                IndexTab::Coverage | IndexTab::Activity => self.index_reports,
            })
            .collect()
    }

    /// `tab` when offered, else Definition.
    pub fn index_tab(self, tab: IndexTab) -> IndexTab {
        if self.index_tabs().contains(&tab) {
            tab
        } else {
            IndexTab::Definition
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::gates::test_caps;

    #[test]
    fn the_mock_and_no_connection_offer_everything() {
        for caps in [Some(test_caps()), None] {
            let c = search_caps(caps.as_ref());
            assert_eq!(c.tabs(), SearchTab::ALL);
            assert_eq!(c.modes(), SearchMode::ALL);
            assert_eq!(c.index_tabs(), IndexTab::ALL);
            assert_eq!(c.tab(SearchTab::Analyze), SearchTab::Analyze);
        }
    }

    #[test]
    fn nodedb_0_7_offers_keyword_search_and_definitions() {
        let c = SearchCaps::nodedb_0_7();
        assert_eq!(c.tabs(), [SearchTab::Results, SearchTab::Indexes]);
        assert_eq!(c.modes(), [SearchMode::Keyword]);
        assert_eq!(c.index_tabs(), [IndexTab::Definition]);
        assert_eq!(c.tab(SearchTab::Analyze), SearchTab::Results);
        assert_eq!(c.tab(SearchTab::Indexes), SearchTab::Indexes);
        assert_eq!(c.index_tab(IndexTab::Activity), IndexTab::Definition);
        assert!(!c.designer);
    }

    #[test]
    fn a_profile_saved_before_the_flags_offers_them() {
        let old = r#"{"graph":true,"vector":true,"events":true,"timeseries":true,"spatial":true,"search":true,"sync":true,"cluster":true,"readonly":false}"#;
        let caps: Capabilities = sonic_rs::from_str(old).expect("loads");
        assert_eq!(caps.search_caps, SearchCaps::all());
    }
}
