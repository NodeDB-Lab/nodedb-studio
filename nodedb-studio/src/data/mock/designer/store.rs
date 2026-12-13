//! The mock's Designer state: the changes staged, and the schema changes
//! applied. An applied change reaches the Explorer's catalog.

use super::schema::{DATABASE, design_schema, seed_references};
use crate::models::collection::Collection;
use crate::models::designer::change::{
    ApplyReport, ChangeKind, ChangeReview, DryRun, PendingChange,
};
use crate::models::designer::ddl;
use crate::models::designer::{
    DesignCollection, DesignIndex, DesignSchema, LogicalReference, ObjectState,
};
use crate::models::schema::IndexKind;
use crate::services::error::StudioError;
use crate::state::staged_changes::{StagedChanges, check};

#[derive(Debug, Clone)]
pub struct DesignerStore {
    created: Vec<DesignCollection>,
    indexes: Vec<DesignIndex>,
    references: Vec<LogicalReference>,
    staged: StagedChanges,
    /// Moves when the catalog or the staged set does.
    revision: u64,
}

impl DesignerStore {
    /// The state the design shows: one staged full-text index.
    pub fn seeded() -> Self {
        let mut store = Self {
            created: Vec::new(),
            indexes: Vec::new(),
            references: seed_references(),
            staged: StagedChanges::default(),
            revision: 1,
        };
        let draft = DesignIndex {
            name: "idx_articles_body".to_string(),
            collection: "articles".to_string(),
            kind: IndexKind::FullText,
            unique: Some(false),
            fields: vec!["body".to_string()],
            vector: None,
            declared: None,
            state: ObjectState::Draft,
        };
        // The seed is valid by construction. A failure would leave no draft.
        let _ = store.stage(None, ChangeKind::CreateIndex(draft));
        store
    }

    /// The applied schema: the fixtures, then everything applied since.
    pub fn schema(&self) -> DesignSchema {
        let mut s = design_schema();
        s.collections.extend(self.created.iter().cloned());
        for index in &self.indexes {
            if let Some(owner) = s
                .collections
                .iter_mut()
                .find(|c| c.name() == index.collection)
            {
                owner.indexes.push(index.clone());
            }
        }
        s.references = self.references.clone();
        // A created collection is drawn. Its name leaves the free ones.
        s
    }

    /// Collections created and applied this session, for the Explorer.
    pub fn created(&self) -> Vec<Collection> {
        self.created.iter().map(|c| c.collection.clone()).collect()
    }

    pub fn pending(&self) -> Vec<PendingChange> {
        self.staged.pending().to_vec()
    }

    /// Check a change against the applied schema plus the other staged
    /// changes.
    fn check(&self, others: &[PendingChange], kind: ChangeKind) -> Result<ChangeKind, StudioError> {
        check(&self.schema().with_pending(others), kind)
    }

    /// Stage a change, or replace the staged change `replace`.
    pub fn stage(
        &mut self,
        replace: Option<&str>,
        kind: ChangeKind,
    ) -> Result<PendingChange, StudioError> {
        let schema = self.schema();
        let change = self.staged.stage(replace, kind, |others, kind| {
            check(&schema.with_pending(others), kind)
        })?;
        self.revision += 1;
        Ok(change)
    }

    /// Remove a staged change, and any staged change that needs it.
    pub fn discard(&mut self, id: &str) -> Result<(), StudioError> {
        let exists =
            (self.staged.carries(id)).is_some_and(|n| self.schema().collection(&n).is_some());
        self.staged.discard(id, exists)?;
        self.revision += 1;
        Ok(())
    }

    pub fn clear(&mut self) {
        self.staged.clear();
        self.revision += 1;
    }

    /// Re-check every staged change against the applied schema, as a dry
    /// run does. Returns each error found.
    fn dry_run(&self) -> DryRun {
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        let mut kept: Vec<PendingChange> = Vec::new();
        for change in self.staged.pending() {
            match self.check(&kept, change.kind.clone()) {
                Ok(_) => kept.push(change.clone()),
                Err(e) => errors.push(format!("{}: {e}", change.title())),
            }
        }
        let schema = self.schema().with_pending(self.staged.pending());
        for r in schema.references.iter().filter(|r| r.state.is_draft()) {
            let Some(target) = schema.collection(&r.to_collection) else {
                continue;
            };
            let keyed = target.field(&r.to_field).is_some_and(|f| f.primary)
                || target.indexes.iter().any(|i| {
                    i.unique == Some(true)
                        && i.fields.first().map(String::as_str) == Some(r.to_field.as_str())
                });
            if !keyed {
                warnings.push(format!(
                    "{}.{} is not a primary or unique field, so a value can match many records.",
                    r.to_collection, r.to_field
                ));
            }
        }
        if errors.is_empty() {
            DryRun::Completed { warnings }
        } else {
            DryRun::Failed { errors, warnings }
        }
    }

    /// What reviewing the staged changes reports, for a session running as
    /// `role`. A read-only session cannot apply.
    pub fn review(&self, role: &str, read_only: bool) -> ChangeReview {
        let (blocks, unsupported) = ddl::blocks(self.staged.pending());
        ChangeReview {
            revision: self.revision,
            blocks,
            unsupported,
            dependents: Vec::new(),
            scan: None,
            locks: None,
            dry_run: self.dry_run(),
            permission: role.to_string(),
            target: DATABASE.to_string(),
            blocked: read_only
                .then(|| format!("{role} has read-only access. Applying needs CREATE permission.")),
        }
    }

    /// Apply the staged changes the review of `revision` read. A revision
    /// that is not the current one is refused and nothing is applied.
    pub fn apply_reviewed(
        &mut self,
        revision: u64,
        read_only: bool,
    ) -> Result<ApplyReport, StudioError> {
        if revision != self.revision {
            return Err(StudioError::StaleRevision {
                object: "The staged design".to_string(),
                expected: revision,
                stored: self.revision,
            });
        }
        self.apply(read_only)
    }

    /// Apply the staged changes one after another. The first change that
    /// does not apply stops the run: earlier ones stay applied, the rest
    /// stay staged.
    pub fn apply(&mut self, read_only: bool) -> Result<ApplyReport, StudioError> {
        if read_only {
            return Err(StudioError::PermissionDenied {
                privilege: "CREATE",
                collection: DATABASE.to_string(),
            });
        }
        let mut applied = Vec::new();
        let mut failed = None;
        while let Some(change) = self.staged.pending().first().cloned() {
            // Re-check against what the database holds now: another session
            // may have taken a name since the change was staged.
            let ok = self.check(&[], change.kind.clone());
            let kind = match ok {
                Ok(kind) => kind,
                Err(e) => {
                    failed = Some((change.id.clone(), e.to_string()));
                    break;
                }
            };
            match kind {
                ChangeKind::CreateCollection(new) => self.created.push(new.to_design().applied()),
                ChangeKind::CreateIndex(index) => self.indexes.push(DesignIndex {
                    state: ObjectState::Applied,
                    ..index
                }),
                ChangeKind::AddReference(r) => {
                    self.references.push(LogicalReference {
                        id: format!("ref-{}", self.references.len() + 1),
                        state: ObjectState::Applied,
                        ..r
                    });
                }
            }
            applied.push(change.id.clone());
            self.staged.applied(&change.id);
        }
        self.revision += 1;
        Ok(ApplyReport { applied, failed })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::designer::new::{ConstraintKind, NewCollection, SchemaMode};
    use crate::models::schema::FieldType;

    fn index(name: &str, collection: &str, field: &str, kind: IndexKind) -> ChangeKind {
        ChangeKind::CreateIndex(DesignIndex {
            name: name.into(),
            collection: collection.into(),
            kind,
            unique: Some(false),
            fields: vec![field.into()],
            vector: None,
            declared: None,
            state: ObjectState::Draft,
        })
    }

    fn shipments() -> NewCollection {
        let mut f = NewCollection::blank("analytics");
        f.name = "shipments_archive".into();
        f.schema = SchemaMode::Strict;
        f.add_field("order_id", FieldType::Uuid, true, false);
        f.add_constraint(ConstraintKind::ForeignKey);
        if let Some(crate::models::designer::new::Constraint::ForeignKey {
            field,
            to_collection,
            to_field,
            ..
        }) = f.constraints.first_mut()
        {
            *field = "order_id".into();
            *to_collection = "orders".into();
            *to_field = "id".into();
        }
        f
    }

    fn empty() -> DesignerStore {
        let mut s = DesignerStore::seeded();
        s.clear();
        s
    }

    #[test]
    fn the_design_opens_with_one_staged_full_text_index() {
        let s = DesignerStore::seeded();
        assert_eq!(s.pending().len(), 1);
        assert_eq!(s.pending()[0].title(), "Create index idx_articles_body");
        assert!(
            s.schema().index("idx_articles_body").is_none(),
            "staging leaves the live schema alone"
        );
    }

    #[test]
    fn staging_rejects_a_taken_index_name_across_collections() {
        let mut s = empty();
        let e = s.stage(
            None,
            index("idx_users_email", "orders", "id", IndexKind::Secondary),
        );
        assert!(
            matches!(e, Err(StudioError::Rejected { reason }) if reason.contains("already exists"))
        );
    }

    #[test]
    fn a_staged_index_name_is_taken_too() {
        let mut s = DesignerStore::seeded();
        let e = s.stage(
            None,
            index(
                "idx_articles_body",
                "articles",
                "title",
                IndexKind::FullText,
            ),
        );
        assert!(e.is_err());
    }

    #[test]
    fn replacing_a_draft_may_keep_its_own_name() {
        let mut s = DesignerStore::seeded();
        let id = s.pending()[0].id.clone();
        let kept = s.stage(
            Some(&id),
            index(
                "idx_articles_body",
                "articles",
                "title",
                IndexKind::FullText,
            ),
        );
        assert!(kept.is_ok());
        assert_eq!(s.pending().len(), 1);
    }

    #[test]
    fn an_index_needs_a_field_it_can_sit_on() {
        let mut s = empty();
        let e = s.stage(
            None,
            index("idx_a", "articles", "embedding", IndexKind::FullText),
        );
        assert!(
            matches!(e, Err(StudioError::Rejected { reason }) if reason.contains("cannot sit on"))
        );
        let ok = s.stage(
            None,
            index("idx_a", "articles", "embedding", IndexKind::Vector),
        );
        match ok.map(|c| c.kind) {
            Ok(ChangeKind::CreateIndex(i)) => {
                assert_eq!(i.vector.map(|v| v.dimensions), Some(768));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_reference_may_point_at_a_staged_collection() {
        let mut s = empty();
        let mut changes = shipments().into_changes();
        let first = changes.remove(0);
        s.stage(None, first).expect("collection stages");
        for c in changes {
            s.stage(None, c).expect("reference to orders.id stages");
        }
        assert_eq!(s.pending().len(), 2);
    }

    #[test]
    fn discarding_a_collection_drops_what_hangs_on_it() {
        let mut s = empty();
        let mut ids = Vec::new();
        for c in shipments().into_changes() {
            ids.push(s.stage(None, c).expect("stages").id);
        }
        s.discard(&ids[0]).expect("discards");
        assert!(s.pending().is_empty(), "the reference went with it");
        assert!(s.discard(&ids[0]).is_err());
    }

    #[test]
    fn review_reports_what_the_server_does_not() {
        let mut s = empty();
        for c in shipments().into_changes() {
            s.stage(None, c).expect("stages");
        }
        let r = s.review("admin", false);
        assert_eq!(r.blocks.len(), 2);
        assert!(r.scan.is_none() && r.locks.is_none());
        assert!(r.dependents.is_empty());
        assert!(r.can_apply());
        assert!(r.script().contains("CREATE COLLECTION shipments_archive ("));
        assert!(!r.script().contains("FOREIGN KEY"));
    }

    #[test]
    fn a_reference_to_a_non_key_field_warns() {
        let mut s = empty();
        s.stage(
            None,
            ChangeKind::AddReference(LogicalReference {
                id: String::new(),
                from_collection: "articles".into(),
                from_field: "title".into(),
                to_collection: "orders".into(),
                to_field: "customer_id".into(),
                state: ObjectState::Draft,
            }),
        )
        .expect("stages");
        match s.review("admin", false).dry_run {
            DryRun::Completed { warnings } => assert_eq!(warnings.len(), 1),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_read_only_session_cannot_apply() {
        let mut s = DesignerStore::seeded();
        assert!(s.review("analyst", true).blocked.is_some());
        assert!(matches!(
            s.apply(true),
            Err(StudioError::PermissionDenied { .. })
        ));
        assert_eq!(s.pending().len(), 1, "nothing was applied");
    }

    #[test]
    fn applying_adds_to_the_schema_and_the_catalog() {
        let mut s = empty();
        for c in shipments().into_changes() {
            s.stage(None, c).expect("stages");
        }
        let report = s.apply(false).expect("applies");
        assert_eq!(report.applied.len(), 2);
        assert!(report.failed.is_none());
        assert!(s.pending().is_empty());
        assert_eq!(s.created()[0].name, "shipments_archive");
        let schema = s.schema();
        let c = schema.collection("shipments_archive").expect("created");
        assert_eq!(c.state, ObjectState::Applied);
        assert_eq!(schema.references.len(), 2);
        assert!(
            schema
                .references
                .iter()
                .all(|r| r.state == ObjectState::Applied)
        );
        let ids: std::collections::BTreeSet<_> =
            schema.references.iter().map(|r| r.id.clone()).collect();
        assert_eq!(ids.len(), 2, "reference ids are unique");
    }

    #[test]
    fn every_catalog_or_staged_change_moves_the_revision() {
        let mut s = empty();
        let mut last = s.review("admin", false).revision;
        let mut moved = |s: &DesignerStore| {
            let now = s.review("admin", false).revision;
            assert_ne!(now, last);
            last = now;
        };
        let a = s
            .stage(
                None,
                index("idx_one", "orders", "customer_id", IndexKind::Secondary),
            )
            .expect("stages");
        moved(&s);
        s.stage(
            Some(&a.id),
            index("idx_one", "orders", "total", IndexKind::Secondary),
        )
        .expect("restages");
        moved(&s);
        s.discard(&a.id).expect("discards");
        moved(&s);
        s.clear();
        moved(&s);
        s.apply(false).expect("applies");
        moved(&s);
    }

    #[test]
    fn apply_stops_at_the_first_change_that_drifted() {
        let mut s = empty();
        s.stage(
            None,
            index("idx_one", "orders", "customer_id", IndexKind::Secondary),
        )
        .expect("stages");
        s.stage(
            None,
            index("idx_two", "orders", "total", IndexKind::Secondary),
        )
        .expect("stages");
        // Another session takes the second name before this one applies.
        s.indexes.push(DesignIndex {
            name: "idx_two".into(),
            collection: "users".into(),
            kind: IndexKind::Secondary,
            unique: Some(false),
            fields: vec!["country".into()],
            vector: None,
            declared: None,
            state: ObjectState::Applied,
        });
        let dry = s.review("admin", false);
        assert!(matches!(dry.dry_run, DryRun::Failed { .. }));
        assert!(!dry.can_apply());
        let report = s.apply(false).expect("reports");
        assert_eq!(report.applied.len(), 1);
        assert!(report.failed.is_some());
        assert_eq!(s.pending().len(), 1, "the failed change stays staged");
    }
}
