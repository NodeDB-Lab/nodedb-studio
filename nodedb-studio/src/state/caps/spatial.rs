//! What the Spatial page offers, by what a user sees.

use serde::{Deserialize, Serialize};

use crate::routes::tabs::SpatialTab;
use crate::state::connection::Capabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpatialCaps {
    /// The Raster tab: georeferenced arrays read one band at a time.
    pub raster: bool,
}

impl SpatialCaps {
    /// The mock: every part.
    pub fn all() -> Self {
        Self { raster: true }
    }

    /// NodeDB 0.7.0: Studio reads geometry in SRID 4326 only. A raster
    /// read has no design for that server yet, so the tab stays hidden.
    pub fn nodedb_0_7() -> Self {
        Self { raster: false }
    }
}

/// Offer the Raster tab.
pub fn offers_raster(caps: Option<&Capabilities>) -> bool {
    caps.is_none_or(|c| c.spatial_caps.raster)
}

/// The Spatial tabs this connection offers, in display order.
pub fn spatial_tabs(caps: Option<&Capabilities>) -> Vec<SpatialTab> {
    SpatialTab::ALL
        .iter()
        .copied()
        .filter(|t| match t {
            SpatialTab::Map | SpatialTab::Analyze => true,
            SpatialTab::Raster => offers_raster(caps),
        })
        .collect()
}

/// The tab to show for a route: itself when offered, else the first offered.
pub fn spatial_tab(tab: SpatialTab, caps: Option<&Capabilities>) -> SpatialTab {
    let offered = spatial_tabs(caps);
    if offered.contains(&tab) {
        tab
    } else {
        offered.first().copied().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::gates::test_caps;

    #[test]
    fn nodedb_0_7_hides_the_raster_tab() {
        let c = Capabilities {
            spatial_caps: SpatialCaps::nodedb_0_7(),
            ..test_caps()
        };
        assert_eq!(
            spatial_tabs(Some(&c)),
            [SpatialTab::Map, SpatialTab::Analyze]
        );
        assert_eq!(spatial_tab(SpatialTab::Raster, Some(&c)), SpatialTab::Map);
        assert_eq!(
            spatial_tab(SpatialTab::Analyze, Some(&c)),
            SpatialTab::Analyze
        );
    }

    #[test]
    fn the_mock_and_no_connection_offer_every_tab() {
        assert_eq!(spatial_tabs(Some(&test_caps())), SpatialTab::ALL);
        assert_eq!(spatial_tabs(None), SpatialTab::ALL);
        assert_eq!(spatial_tab(SpatialTab::Raster, None), SpatialTab::Raster);
    }

    /// A profile saved before the flag existed came from the mock.
    #[test]
    fn a_profile_saved_before_the_flag_offers_the_raster_tab() {
        let old = r#"{"graph":true,"vector":true,"events":true,"timeseries":true,"spatial":true,"search":true,"sync":true,"cluster":true,"readonly":false}"#;
        let caps: Capabilities = sonic_rs::from_str(old).expect("loads");
        assert_eq!(caps.spatial_caps, SpatialCaps::all());
    }
}
