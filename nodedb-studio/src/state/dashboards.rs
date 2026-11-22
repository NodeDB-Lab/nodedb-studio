//! Studio's own dashboards: the documents the library lists. The server has
//! no dashboard, so Studio keeps them, checks each save against the
//! revision it read, and keeps names unique. Every backend keeps them the
//! same way.

use crate::models::timeseries::dashboard::{Dashboard, DashboardSummary};
use crate::services::error::StudioError;

#[derive(Debug, Clone)]
pub struct Dashboards {
    docs: Vec<Dashboard>,
    /// The number of the next new document's id.
    next: u32,
    /// The instant a save is stamped with.
    now: fn() -> i64,
}

fn unknown(id: &str) -> StudioError {
    StudioError::UnknownObject {
        kind: "dashboard",
        id: id.to_string(),
    }
}

fn refused(reason: impl Into<String>) -> StudioError {
    StudioError::Refused {
        reason: reason.into(),
    }
}

impl Dashboards {
    /// No documents, saves stamped by `now`.
    pub fn empty(now: fn() -> i64) -> Self {
        Self::with(Vec::new(), now)
    }

    /// `docs`, saves stamped by `now`. A new document's id follows the
    /// highest `dash-<n>` among them.
    pub fn with(docs: Vec<Dashboard>, now: fn() -> i64) -> Self {
        let next = docs
            .iter()
            .filter_map(|d| d.id.as_deref()?.strip_prefix("dash-")?.parse::<u32>().ok())
            .max()
            .map_or(1, |n| n + 1);
        Self { docs, next, now }
    }

    pub fn list(&self) -> Vec<DashboardSummary> {
        self.docs
            .iter()
            .filter_map(|d| {
                Some(DashboardSummary {
                    id: d.id.clone()?,
                    name: d.name.clone(),
                    collections: d.collections(),
                    panels: d.panels.len(),
                    revision: d.revision,
                    saved_at: d.saved_at?,
                })
            })
            .collect()
    }

    pub fn get(&self, id: &str) -> Result<Dashboard, StudioError> {
        self.docs
            .iter()
            .find(|d| d.id.as_deref() == Some(id))
            .cloned()
            .ok_or_else(|| unknown(id))
    }

    fn name_free(&self, name: &str, except: Option<&str>) -> bool {
        let key = name.trim().to_lowercase();
        !self
            .docs
            .iter()
            .filter(|d| d.id.as_deref() != except)
            .any(|d| d.name.trim().to_lowercase() == key)
    }

    fn name_taken(name: &str) -> StudioError {
        refused(format!(
            "A dashboard named `{}` already exists. Choose another name.",
            name.trim()
        ))
    }

    /// Store `doc` over the document it names, if it read the current
    /// revision.
    pub fn save(&mut self, doc: &Dashboard) -> Result<Dashboard, StudioError> {
        let id = doc
            .id
            .clone()
            .ok_or_else(|| refused("The dashboard has no identity yet: save it under a name first."))?;
        if let Some(why) = Dashboard::name_issue(&doc.name) {
            return Err(refused(why));
        }
        let stored = self.get(&id)?;
        if stored.revision != doc.revision {
            return Err(StudioError::StaleRevision {
                object: format!("dashboard {}", stored.name),
                expected: doc.revision,
                stored: stored.revision,
            });
        }
        if !self.name_free(&doc.name, Some(&id)) {
            return Err(Self::name_taken(&doc.name));
        }
        let saved = Dashboard {
            name: doc.name.trim().to_string(),
            revision: stored.revision + 1,
            saved_at: Some((self.now)()),
            ..doc.clone()
        };
        if let Some(slot) = self.docs.iter_mut().find(|d| d.id.as_deref() == Some(&id)) {
            *slot = saved.clone();
        }
        Ok(saved)
    }

    /// Store a copy of `doc` as a new document. It never overwrites one.
    pub fn save_as(&mut self, name: &str, doc: &Dashboard) -> Result<Dashboard, StudioError> {
        if let Some(why) = Dashboard::name_issue(name) {
            return Err(refused(why));
        }
        if !self.name_free(name, None) {
            return Err(Self::name_taken(name));
        }
        let saved = Dashboard {
            id: Some(format!("dash-{}", self.next)),
            name: name.trim().to_string(),
            revision: 1,
            saved_at: Some((self.now)()),
            ..doc.clone()
        };
        self.next += 1;
        self.docs.push(saved.clone());
        Ok(saved)
    }

    pub fn rename(
        &mut self,
        id: &str,
        revision: u64,
        name: &str,
    ) -> Result<Dashboard, StudioError> {
        let mut doc = self.get(id)?;
        doc.revision = revision;
        doc.name = name.to_string();
        self.save(&doc)
    }

    pub fn duplicate(&mut self, id: &str) -> Result<Dashboard, StudioError> {
        let doc = self.get(id)?;
        let mut name = format!("{} copy", doc.name);
        let mut n = 2;
        while !self.name_free(&name, None) {
            name = format!("{} copy {n}", doc.name);
            n += 1;
        }
        self.save_as(&name, &doc)
    }

    pub fn delete(&mut self, id: &str) -> Result<(), StudioError> {
        let at = self
            .docs
            .iter()
            .position(|d| d.id.as_deref() == Some(id))
            .ok_or_else(|| unknown(id))?;
        self.docs.remove(at);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::timeseries::TimeSpan;

    const NOW: i64 = 1_000;

    fn now() -> i64 {
        NOW
    }

    fn doc(id: &str, name: &str, revision: u64) -> Dashboard {
        Dashboard {
            id: Some(id.into()),
            name: name.into(),
            revision,
            saved_at: Some(0),
            ..Dashboard::untitled(TimeSpan::new(0, 86_400))
        }
    }

    fn store() -> Dashboards {
        Dashboards::with(
            vec![doc("dash-1", "Sales analysis", 4), doc("dash-2", "Order volume", 2)],
            now,
        )
    }

    #[test]
    fn a_save_bumps_the_revision_and_stamps_the_time() {
        let mut s = store();
        let mut d = s.get("dash-1").expect("doc");
        d.name = "Revenue".into();
        let saved = s.save(&d).expect("saved");
        assert_eq!((saved.revision, saved.saved_at), (5, Some(NOW)));
        assert_eq!(s.get("dash-1").expect("doc").name, "Revenue");
    }

    #[test]
    fn a_save_from_a_stale_revision_is_refused_and_changes_nothing() {
        let mut s = store();
        let stale = s.get("dash-1").expect("doc");
        s.save(&stale).expect("saved");
        let err = s.save(&stale).expect_err("conflict");
        assert!(matches!(
            err,
            StudioError::StaleRevision {
                expected: 4,
                stored: 5,
                ..
            }
        ));
    }

    #[test]
    fn names_are_unique_whatever_their_case() {
        let mut s = store();
        let d = s.get("dash-1").expect("doc");
        assert!(matches!(
            s.save_as("sales ANALYSIS", &d),
            Err(StudioError::Refused { .. })
        ));
        assert!(matches!(
            s.rename("dash-2", 2, "Sales analysis"),
            Err(StudioError::Refused { .. })
        ));
        let copy = s.save_as("Sales analysis 2", &d).expect("copy");
        assert_eq!((copy.id.as_deref(), copy.revision), (Some("dash-3"), 1));
    }

    #[test]
    fn an_unsaved_document_cannot_be_saved_in_place() {
        let mut s = Dashboards::empty(now);
        let d = Dashboard::untitled(TimeSpan::new(0, 1));
        assert!(matches!(s.save(&d), Err(StudioError::Refused { .. })));
        let first = s.save_as("First", &d).expect("saved");
        assert_eq!(first.id.as_deref(), Some("dash-1"));
    }

    #[test]
    fn duplicates_get_unique_names_and_delete_removes_one() {
        let mut s = store();
        let a = s.duplicate("dash-1").expect("copy");
        let b = s.duplicate("dash-1").expect("copy");
        assert_eq!(a.name, "Sales analysis copy");
        assert_eq!(b.name, "Sales analysis copy 2");
        s.delete("dash-2").expect("deleted");
        assert!(matches!(
            s.get("dash-2"),
            Err(StudioError::UnknownObject { .. })
        ));
        assert!(s.delete("dash-2").is_err());
        assert_eq!(s.list().len(), 3);
    }
}
