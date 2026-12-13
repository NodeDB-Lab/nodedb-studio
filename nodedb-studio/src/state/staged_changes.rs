//! The staged changes of one design: staging, replacing and discarding one,
//! and what a change must pass to join a schema. Every backend keeps them
//! the same way, and adds the rules of its own server.

use crate::models::designer::change::{ChangeKind, PendingChange};
use crate::models::designer::new_check::is_identifier;
use crate::models::designer::{DesignSchema, VectorMetric, VectorParams};
use crate::models::schema::{FieldType, IndexKind};
use crate::services::error::StudioError;

fn rejected(reason: impl Into<String>) -> StudioError {
    StudioError::Rejected {
        reason: reason.into(),
    }
}

/// Check a change against `schema`, the applied one with the other staged
/// changes laid over it. The index gains the vector parameters its field
/// implies.
pub fn check(schema: &DesignSchema, kind: ChangeKind) -> Result<ChangeKind, StudioError> {
    match kind {
        ChangeKind::CreateCollection(new) => match new.issues(schema).into_iter().next() {
            Some(first) => Err(rejected(first.message)),
            None => Ok(ChangeKind::CreateCollection(new)),
        },
        ChangeKind::CreateIndex(mut index) => {
            if !is_identifier(&index.name) {
                return Err(rejected(format!(
                    "`{}` is not a valid index name. Use lowercase letters, digits, and underscores.",
                    index.name
                )));
            }
            if schema.index(&index.name).is_some() {
                return Err(rejected(format!(
                    "An index named `{}` already exists. Index names are unique in {}.",
                    index.name, schema.database
                )));
            }
            let owner = schema
                .collection(&index.collection)
                .ok_or_else(|| rejected(format!("`{}` is not a collection.", index.collection)))?;
            let choice = index
                .choice()
                .ok_or_else(|| rejected("The Designer cannot create this kind of index."))?;
            let field = index
                .fields
                .first()
                .and_then(|f| owner.field(f))
                .ok_or_else(|| rejected(format!("Pick a field of {} to index.", owner.name())))?;
            if !choice.accepts(field.ty()) {
                return Err(rejected(format!(
                    "A {} index cannot sit on `{}` ({}).",
                    choice.label().to_lowercase(),
                    field.name(),
                    field.type_word()
                )));
            }
            index.vector = match field.ty() {
                FieldType::Vector { dimensions } if index.kind == IndexKind::Vector => {
                    Some(VectorParams {
                        dimensions,
                        metric: index.vector.map_or(VectorMetric::Cosine, |v| v.metric),
                    })
                }
                FieldType::String { .. }
                | FieldType::Int64
                | FieldType::Float64
                | FieldType::Decimal { .. }
                | FieldType::Bool
                | FieldType::Timestamp
                | FieldType::Datetime
                | FieldType::Uuid
                | FieldType::Object
                | FieldType::Array
                | FieldType::Json
                | FieldType::Vector { .. }
                | FieldType::Geometry { .. }
                | FieldType::Bytes => None,
            };
            Ok(ChangeKind::CreateIndex(index))
        }
        ChangeKind::AddReference(r) => {
            let has = |c: &str, f: &str| schema.collection(c).is_some_and(|c| c.field(f).is_some());
            if !has(&r.from_collection, &r.from_field) {
                return Err(rejected(format!(
                    "`{}.{}` does not exist.",
                    r.from_collection, r.from_field
                )));
            }
            if !has(&r.to_collection, &r.to_field) {
                return Err(rejected(format!(
                    "`{}.{}` does not exist.",
                    r.to_collection, r.to_field
                )));
            }
            let twin = schema.references.iter().any(|e| {
                e.from_collection == r.from_collection
                    && e.from_field == r.from_field
                    && e.to_collection == r.to_collection
                    && e.to_field == r.to_field
            });
            if twin {
                return Err(rejected(format!("{} already exists.", r.label())));
            }
            Ok(ChangeKind::AddReference(r))
        }
    }
}

/// Whether `kind` works on the staged collection `name`, so it goes when
/// that one is discarded.
fn needs(kind: &ChangeKind, name: &str) -> bool {
    match kind {
        ChangeKind::CreateIndex(i) => i.collection == name,
        ChangeKind::AddReference(r) => r.from_collection == name || r.to_collection == name,
        ChangeKind::CreateCollection(_) => false,
    }
}

/// The text of the button that discards `change`, with what goes along.
/// `catalog` is the schema without the staged changes.
pub fn discard_text(
    catalog: &DesignSchema,
    pending: &[PendingChange],
    change: &PendingChange,
) -> String {
    let along = match &change.kind {
        ChangeKind::CreateCollection(c) if catalog.collection(&c.name).is_some() => 0,
        ChangeKind::CreateCollection(c) => {
            pending.iter().filter(|p| needs(&p.kind, &c.name)).count()
        }
        ChangeKind::CreateIndex(_) | ChangeKind::AddReference(_) => 0,
    };
    match along {
        0 => "Remove from draft".to_string(),
        1 => "Remove from draft, with the 1 staged change on it".to_string(),
        n => format!("Remove from draft, with the {n} staged changes on it"),
    }
}

/// Staged changes, in staging order.
#[derive(Debug, Clone, Default)]
pub struct StagedChanges {
    pending: Vec<PendingChange>,
    seq: u32,
}

impl StagedChanges {
    pub fn pending(&self) -> &[PendingChange] {
        &self.pending
    }

    /// Stage a change, or replace the staged change `replace`. `check`
    /// judges it against the other staged ones.
    pub fn stage(
        &mut self,
        replace: Option<&str>,
        kind: ChangeKind,
        check: impl FnOnce(&[PendingChange], ChangeKind) -> Result<ChangeKind, StudioError>,
    ) -> Result<PendingChange, StudioError> {
        let others: Vec<PendingChange> = self
            .pending
            .iter()
            .filter(|p| Some(p.id.as_str()) != replace)
            .cloned()
            .collect();
        let kind = check(&others, kind)?;
        if let Some(id) = replace {
            let slot = self
                .pending
                .iter_mut()
                .find(|p| p.id == id)
                .ok_or_else(|| StudioError::UnknownChange(id.to_string()))?;
            slot.kind = kind;
            return Ok(slot.clone());
        }
        self.seq += 1;
        let change = PendingChange {
            id: format!("chg-{}", self.seq),
            kind,
        };
        self.pending.push(change.clone());
        Ok(change)
    }

    /// The collection that change `id` creates, when another staged change
    /// works on it.
    pub fn carries(&self, id: &str) -> Option<String> {
        let change = self.pending.iter().find(|p| p.id == id)?;
        let ChangeKind::CreateCollection(c) = &change.kind else {
            return None;
        };
        (self.pending.iter())
            .any(|p| needs(&p.kind, &c.name))
            .then(|| c.name.clone())
    }

    /// Remove a staged change, and any staged change that needs it. With
    /// `exists`, the catalog holds the collection the change creates, so
    /// what is staged on it stays.
    pub fn discard(&mut self, id: &str, exists: bool) -> Result<(), StudioError> {
        let at = self
            .pending
            .iter()
            .position(|p| p.id == id)
            .ok_or_else(|| StudioError::UnknownChange(id.to_string()))?;
        if let ChangeKind::CreateCollection(c) = self.pending.remove(at).kind
            && !exists
        {
            self.pending.retain(|p| !needs(&p.kind, &c.name));
        }
        Ok(())
    }

    /// Remove a change that is applied now. The changes that need it stay.
    pub fn applied(&mut self, id: &str) {
        self.pending.retain(|p| p.id != id);
    }

    pub fn clear(&mut self) {
        self.pending.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::designer::new::{NewCollection, SchemaMode};
    use crate::models::designer::{DesignIndex, ObjectState};

    /// The button names what `discard` takes along.
    #[test]
    fn a_discarded_collection_takes_its_staged_indexes_along() {
        let mut staged = StagedChanges::default();
        let mut add = |kind| staged.stage(None, kind, |_, k| Ok(k)).expect("staged");
        let mut new = NewCollection::blank("default");
        (new.name, new.schema) = ("a".into(), SchemaMode::Strict);
        let create = add(ChangeKind::CreateCollection(new));
        for (name, collection) in [("ix_a", "a"), ("ix_a2", "a"), ("ix_b", "b")] {
            add(ChangeKind::CreateIndex(DesignIndex {
                name: name.into(),
                collection: collection.into(),
                kind: IndexKind::Secondary,
                unique: Some(false),
                fields: vec!["body".into()],
                vector: None,
                declared: None,
                state: ObjectState::Draft,
            }));
        }
        let pending = staged.pending().to_vec();
        assert_eq!(staged.carries(&create.id).as_deref(), Some("a"));
        assert_eq!(staged.carries(&pending[1].id), None);
        let empty = DesignSchema::default();
        let text = |catalog, change| discard_text(catalog, &pending, change);
        assert_eq!(
            text(&empty, &create),
            "Remove from draft, with the 2 staged changes on it"
        );
        assert_eq!(text(&empty, &pending[1]), "Remove from draft");
        // A create whose answer was lost: the catalog holds the collection.
        let held = empty.with_pending(&pending[..1]);
        assert_eq!(text(&held, &create), "Remove from draft");
        let mut kept = staged.clone();
        kept.discard(&create.id, true).expect("discarded");
        assert_eq!(kept.pending(), &pending[1..]);
        staged.discard(&create.id, false).expect("discarded");
        assert_eq!(staged.pending(), &pending[3..]);
    }
}
