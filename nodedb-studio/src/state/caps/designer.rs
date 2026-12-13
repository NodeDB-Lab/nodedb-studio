//! Designer: what the connected server can serve of the Designer.

use serde::{Deserialize, Serialize};

use crate::models::designer::new::ConstraintKind;
use crate::state::connection::Capabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default = "DesignerCaps::all")]
pub struct DesignerCaps {
    /// Logical references between collections.
    pub references: bool,
    /// The server runs a change without applying it. Off: the review says
    /// the checks are Studio's own.
    pub dry_run: bool,
    /// The statement of an object that exists. Off: the DDL tab is there for
    /// a staged object only.
    pub ddl: bool,
}

impl DesignerCaps {
    /// Everything: the mock.
    pub fn all() -> Self {
        Self {
            references: true,
            dry_run: true,
            ddl: true,
        }
    }

    /// A NodeDB 0.7 server.
    pub fn nodedb_0_7() -> Self {
        Self {
            // ponytail: NodeDB has no foreign keys, and Studio saves no
            // reference of its own yet. Add a store when someone asks.
            references: false,
            // No statement checks a DDL statement without running it.
            dry_run: false,
            // No statement returns the DDL of an object, and the catalog
            // does not list all of it.
            ddl: false,
        }
    }

    /// The constraints the Create collection form offers.
    pub fn constraints(self) -> impl Iterator<Item = ConstraintKind> {
        ConstraintKind::ALL
            .into_iter()
            .filter(move |k| self.references || *k != ConstraintKind::ForeignKey)
    }
}

/// The flags of `caps`. No connection offers everything: the screen is
/// unreachable then.
pub fn designer_caps(caps: Option<&Capabilities>) -> DesignerCaps {
    caps.map_or_else(DesignerCaps::all, |c| c.designer_caps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::gates::test_caps;

    #[test]
    fn the_mock_and_no_connection_offer_everything() {
        for caps in [Some(test_caps()), None] {
            let c = designer_caps(caps.as_ref());
            assert_eq!(c, DesignerCaps::all());
            assert!(c.constraints().eq(ConstraintKind::ALL));
        }
    }

    #[test]
    fn nodedb_0_7_has_no_reference_no_dry_run_and_no_ddl() {
        let c = DesignerCaps::nodedb_0_7();
        assert!(!c.references && !c.dry_run && !c.ddl);
        assert!(
            c.constraints()
                .eq([ConstraintKind::Unique, ConstraintKind::Check])
        );
    }

    #[test]
    fn a_profile_saved_before_the_flags_offers_them() {
        let old = r#"{"graph":true,"vector":true,"events":true,"timeseries":true,"spatial":true,"search":true,"sync":true,"cluster":true,"readonly":false}"#;
        let caps: Capabilities = sonic_rs::from_str(old).expect("loads");
        assert_eq!(caps.designer_caps, DesignerCaps::all());
    }
}
