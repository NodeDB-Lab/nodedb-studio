//! Studio's own dashboards: the documents the library lists. The server has
//! no dashboard, so Studio keeps them, checks each save against the
//! revision it read, and keeps names unique. Every backend keeps them the
//! same way.

use serde::{Deserialize, Serialize};

use crate::models::format::now_epoch;
use crate::models::timeseries::dashboard::{Dashboard, DashboardSummary};
use crate::services::error::StudioError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dashboards {
    /// Each document with the database it belongs to.
    docs: Vec<(String, Dashboard)>,
    /// The number of the next new document's id. Ids are unique across
    /// databases, so an id from another database's list never names a
    /// document of this one.
    next: u32,
    /// The instant a save is stamped with. One read from disk has the wall clock.
    #[serde(skip, default = "wall_clock")]
    now: fn() -> i64,
}

fn wall_clock() -> fn() -> i64 {
    now_epoch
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

    /// `docs`, each in its database, saves stamped by `now`. A new
    /// document's id follows the highest `dash-<n>` among them.
    pub fn with(docs: Vec<(String, Dashboard)>, now: fn() -> i64) -> Self {
        let next = docs
            .iter()
            .filter_map(|(_, d)| d.id.as_deref()?.strip_prefix("dash-")?.parse::<u32>().ok())
            .max()
            .map_or(1, |n| n + 1);
        Self { docs, next, now }
    }

    /// The documents of `database`.
    pub fn list(&self, database: &str) -> Vec<DashboardSummary> {
        self.docs
            .iter()
            .filter(|(db, _)| db == database)
            .filter_map(|(_, d)| {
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

    /// Where document `id` of `database` is stored. A document of another
    /// database is refused: the list that named it is out of date.
    fn slot(&self, database: &str, id: &str) -> Result<usize, StudioError> {
        let at = self
            .docs
            .iter()
            .position(|(_, d)| d.id.as_deref() == Some(id))
            .ok_or_else(|| StudioError::UnknownObject {
                kind: "dashboard",
                id: id.to_string(),
            })?;
        let (db, d) = &self.docs[at];
        if db != database {
            return Err(refused(format!(
                "The dashboard {} is from database {db}, and the connection is now on {database}. Refresh the list.",
                d.name
            )));
        }
        Ok(at)
    }

    pub fn get(&self, database: &str, id: &str) -> Result<Dashboard, StudioError> {
        let at = self.slot(database, id)?;
        Ok(self.docs[at].1.clone())
    }

    fn name_free(&self, database: &str, name: &str, except: Option<&str>) -> bool {
        let key = name.trim().to_lowercase();
        !self
            .docs
            .iter()
            .filter(|(db, d)| db == database && d.id.as_deref() != except)
            .any(|(_, d)| d.name.trim().to_lowercase() == key)
    }

    fn name_taken(name: &str) -> StudioError {
        refused(format!(
            "A dashboard named `{}` already exists. Choose another name.",
            name.trim()
        ))
    }

    /// Store `doc` over the document it names, if it read the current
    /// revision.
    pub fn save(&mut self, database: &str, doc: &Dashboard) -> Result<Dashboard, StudioError> {
        let id = doc.id.clone().ok_or_else(|| {
            refused("The dashboard has no identity yet: save it under a name first.")
        })?;
        if let Some(why) = Dashboard::name_issue(&doc.name) {
            return Err(refused(why));
        }
        let at = self.slot(database, &id)?;
        let stored = &self.docs[at].1;
        if stored.revision != doc.revision {
            return Err(StudioError::StaleRevision {
                object: format!("dashboard {}", stored.name),
                expected: doc.revision,
                stored: stored.revision,
            });
        }
        if !self.name_free(database, &doc.name, Some(&id)) {
            return Err(Self::name_taken(&doc.name));
        }
        let saved = Dashboard {
            name: doc.name.trim().to_string(),
            revision: stored.revision + 1,
            saved_at: Some((self.now)()),
            ..doc.clone()
        };
        self.docs[at].1 = saved.clone();
        Ok(saved)
    }

    /// Store a copy of `doc` as a new document of `database`. It never
    /// overwrites one.
    pub fn save_as(
        &mut self,
        database: &str,
        name: &str,
        doc: &Dashboard,
    ) -> Result<Dashboard, StudioError> {
        if let Some(why) = Dashboard::name_issue(name) {
            return Err(refused(why));
        }
        if !self.name_free(database, name, None) {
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
        self.docs.push((database.to_string(), saved.clone()));
        Ok(saved)
    }

    pub fn rename(
        &mut self,
        database: &str,
        id: &str,
        revision: u64,
        name: &str,
    ) -> Result<Dashboard, StudioError> {
        let mut doc = self.get(database, id)?;
        doc.revision = revision;
        doc.name = name.to_string();
        self.save(database, &doc)
    }

    pub fn duplicate(&mut self, database: &str, id: &str) -> Result<Dashboard, StudioError> {
        let doc = self.get(database, id)?;
        let mut name = format!("{} copy", doc.name);
        let mut n = 2;
        while !self.name_free(database, &name, None) {
            name = format!("{} copy {n}", doc.name);
            n += 1;
        }
        self.save_as(database, &name, &doc)
    }

    pub fn delete(&mut self, database: &str, id: &str) -> Result<(), StudioError> {
        let at = self.slot(database, id)?;
        self.docs.remove(at);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::timeseries::TimeSpan;

    const NOW: i64 = 1_000;
    const DB: &str = "analytics";

    fn now() -> i64 {
        NOW
    }

    fn doc(id: &str, name: &str, revision: u64) -> (String, Dashboard) {
        (
            DB.to_string(),
            Dashboard {
                id: Some(id.into()),
                name: name.into(),
                revision,
                saved_at: Some(0),
                ..Dashboard::untitled(TimeSpan::new(0, 86_400))
            },
        )
    }

    fn store() -> Dashboards {
        Dashboards::with(
            vec![
                doc("dash-1", "Sales analysis", 4),
                doc("dash-2", "Order volume", 2),
            ],
            now,
        )
    }

    #[test]
    fn a_save_bumps_the_revision_and_stamps_the_time() {
        let mut s = store();
        let mut d = s.get(DB, "dash-1").expect("doc");
        d.name = "Revenue".into();
        let saved = s.save(DB, &d).expect("saved");
        assert_eq!((saved.revision, saved.saved_at), (5, Some(NOW)));
        assert_eq!(s.get(DB, "dash-1").expect("doc").name, "Revenue");
    }

    #[test]
    fn a_save_from_a_stale_revision_is_refused_and_changes_nothing() {
        let mut s = store();
        let stale = s.get(DB, "dash-1").expect("doc");
        s.save(DB, &stale).expect("saved");
        let err = s.save(DB, &stale).expect_err("conflict");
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
        let d = s.get(DB, "dash-1").expect("doc");
        assert!(matches!(
            s.save_as(DB, "sales ANALYSIS", &d),
            Err(StudioError::Refused { .. })
        ));
        assert!(matches!(
            s.rename(DB, "dash-2", 2, "Sales analysis"),
            Err(StudioError::Refused { .. })
        ));
        let copy = s.save_as(DB, "Sales analysis 2", &d).expect("copy");
        assert_eq!((copy.id.as_deref(), copy.revision), (Some("dash-3"), 1));
    }

    #[test]
    fn an_unsaved_document_cannot_be_saved_in_place() {
        let mut s = Dashboards::empty(now);
        let d = Dashboard::untitled(TimeSpan::new(0, 1));
        assert!(matches!(s.save(DB, &d), Err(StudioError::Refused { .. })));
        let first = s.save_as(DB, "First", &d).expect("saved");
        assert_eq!(first.id.as_deref(), Some("dash-1"));
    }

    #[test]
    fn duplicates_get_unique_names_and_delete_removes_one() {
        let mut s = store();
        let a = s.duplicate(DB, "dash-1").expect("copy");
        let b = s.duplicate(DB, "dash-1").expect("copy");
        assert_eq!(a.name, "Sales analysis copy");
        assert_eq!(b.name, "Sales analysis copy 2");
        s.delete(DB, "dash-2").expect("deleted");
        assert!(matches!(
            s.get(DB, "dash-2"),
            Err(StudioError::UnknownObject { .. })
        ));
        assert!(s.delete(DB, "dash-2").is_err());
        assert_eq!(s.list(DB).len(), 3);
    }

    /// A list read before a database switch names documents of the old
    /// database. Acting on one is refused, and names both databases.
    #[test]
    fn a_document_of_another_database_is_refused_never_touched() {
        let mut s = store();
        assert!(s.list("commerce").is_empty());
        let d = s.get(DB, "dash-1").expect("doc");
        for err in [
            s.get("commerce", "dash-1").map(|_| ()),
            s.save("commerce", &d).map(|_| ()),
            s.rename("commerce", "dash-1", 4, "x").map(|_| ()),
            s.duplicate("commerce", "dash-1").map(|_| ()),
            s.delete("commerce", "dash-1"),
        ] {
            let text = err.expect_err("refused").to_string();
            assert!(
                text.contains("from database analytics") && text.contains("now on commerce"),
                "{text}"
            );
        }
        assert_eq!(s.list(DB).len(), 2, "nothing changed");
        // Each database has its own names.
        s.save_as("commerce", "Sales analysis", &d)
            .expect("same name, other database");
    }
}
