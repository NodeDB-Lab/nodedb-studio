//! What Studio keeps for the user on this computer: saved queries and
//! dashboards. The server has no place for either. `library.json` holds it.

use serde::{Deserialize, Serialize};

use crate::models::format::now_epoch;
use crate::state::dashboards::Dashboards;
use crate::state::workbench_records::WorkbenchRecords;

/// Every shelf on this computer.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Library {
    shelves: Vec<Shelf>,
}

/// Whose records these are: a saved connection, a tenant of its server, and
/// the user who signed in.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Owner {
    /// `SavedConnection::created`, not the name: a rename, in this window or
    /// another, moves nothing.
    pub connection: i64,
    pub tenant: String,
    pub user: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Shelf {
    owner: Owner,
    pub queries: WorkbenchRecords,
    pub dashboards: Dashboards,
}

impl Library {
    /// The shelf of `owner`, an empty one the first time.
    pub fn shelf(&mut self, owner: &Owner) -> &mut Shelf {
        let at = self.shelves.iter().position(|s| s.owner == *owner);
        let at = at.unwrap_or_else(|| {
            self.shelves.push(Shelf {
                owner: owner.clone(),
                queries: WorkbenchRecords::empty(&owner.user, now_epoch),
                dashboards: Dashboards::empty(now_epoch),
            });
            self.shelves.len() - 1
        });
        &mut self.shelves[at]
    }
}
