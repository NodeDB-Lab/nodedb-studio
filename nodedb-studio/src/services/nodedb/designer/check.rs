//! What Studio refuses before a statement goes out.
//!
//! NodeDB 0.7.0 takes each of these, checked live over native, and the
//! result is not what the user drew:
//! - A columnar collection or a typeguard with one field name twice.
//! - An index on a field no collection declares, and a vector index whose
//!   `DIM` differs from its column's.
//! - A collection name an array already has.
//! - A bare name with a character outside `sql::ident`: `a-b` creates `a`.
//! - A columnar collection whose first field is named like an option.
//! - Text after the parenthesis that closes a CHECK: the server drops it.
//!   It counts that parenthesis without reading quotes, so `s <> ')'`
//!   stores half a check.
//!
//! The server refuses the rest on its own. Those rules stay here too, so
//! the user reads them before the apply.

use crate::models::collection::Profile;
use crate::models::designer::change::ChangeKind;
use crate::models::designer::ddl::{self, Makes};
use crate::models::designer::new::{Constraint, NewCollection};
use crate::models::designer::{DesignIndex, DesignSchema, IndexChoice};
use crate::models::schema::IndexKind;
use crate::services::error::StudioError;
use crate::services::nodedb::designer::apply::request;
use crate::services::nodedb::sql::ident;
use crate::state::staged_changes;

/// First words that make NodeDB read a column list as a list of options
/// (`OPTION_KEYS` in `nodedb-sql/src/ddl_ast/parse/collection/column_list.rs`).
const OPTION_KEYS: [&str; 11] = [
    "engine",
    "profile",
    "vector_field",
    "partition_by",
    "dim",
    "metric",
    "payload_indexes",
    "append_only",
    "hash_chain",
    "bitemporal",
    "signed_deltas",
];

fn refused(reason: impl Into<String>) -> StudioError {
    StudioError::Refused {
        reason: reason.into(),
    }
}

/// Check a change against `schema`, the catalog with the other staged
/// changes laid over it. Returns the change as it is staged.
pub(super) fn check(schema: &DesignSchema, kind: ChangeKind) -> Result<ChangeKind, StudioError> {
    if matches!(kind, ChangeKind::AddReference(_)) {
        return Err(no_references());
    }
    let kind = staged_changes::check(schema, kind).map_err(|e| match e {
        // Studio judged it: no server saw the change.
        StudioError::Rejected { reason } => refused(reason),
        e => e,
    })?;
    match &kind {
        ChangeKind::CreateCollection(new) => collection(schema, new)?,
        ChangeKind::CreateIndex(i) => index(schema, i)?,
        ChangeKind::AddReference(_) => return Err(no_references()),
    }
    // The last word is on the text itself: it reads as Studio's statements.
    request(&kind)?;
    Ok(kind)
}

fn no_references() -> StudioError {
    StudioError::Unsupported {
        what: "logical references: NodeDB has no foreign keys, and Studio does not keep a reference for a NodeDB server yet".to_string(),
    }
}

/// What NodeDB does not tell Studio about a change it makes.
pub(super) fn warnings(kind: &ChangeKind) -> Vec<String> {
    let Ok(made) = ddl::statements(kind) else {
        return Vec::new();
    };
    made.iter()
        .filter_map(|s| match &s.makes {
            Makes::Index(i) if i.unique == Some(true) => Some(format!(
                "NodeDB does not report whether an index is unique. After the apply, Studio checks only that {} exists.",
                i.name
            )),
            Makes::Check { name, .. } => Some(format!(
                "NodeDB does not check the field names in {name}. A check on a field that does not exist refuses no record.",
            )),
            Makes::Index(_) | Makes::Collection | Makes::Typeguard => None,
        })
        .collect()
}

fn collection(schema: &DesignSchema, new: &NewCollection) -> Result<(), StudioError> {
    ident(&new.name, "collection")?;
    for f in &new.fields {
        ident(&f.name, "field")?;
        // DESCRIBE lists the server's own rows under such names.
        if f.name.starts_with("__") {
            return Err(refused(format!(
                "Rename the field `{}`: NodeDB keeps names that start with two underscores for itself.",
                f.name
            )));
        }
        if f.primary && f.name != "id" && new.profile() == Profile::Document {
            return Err(refused(format!(
                "The key of a flexible collection is always `id`, so `{}` cannot be its primary field. Pick the Strict schema to choose the key.",
                f.name
            )));
        }
    }
    for c in &new.constraints {
        match c {
            Constraint::Unique { fields, .. } if fields.len() > 1 => {
                return Err(refused(format!(
                    "NodeDB indexes one field at a time, so {} cannot be unique together.",
                    fields.join(" and ")
                )));
            }
            Constraint::Unique { .. } => {}
            Constraint::ForeignKey { .. } => return Err(no_references()),
            Constraint::Check { expression, .. } => check_expression(expression)?,
        }
    }
    if new.profile() != Profile::Document
        && let Some(f) = new.fields.first()
        && OPTION_KEYS.contains(&f.name.as_str())
    {
        return Err(refused(format!(
            "NodeDB reads a first field named `{}` as an option, and creates the collection without its fields. Put another field first, or rename this one.",
            f.name
        )));
    }
    // Each index it brings passes the checks of a staged one.
    let mut design = new.to_design();
    let indexes = std::mem::take(&mut design.indexes);
    let mut with = schema.clone();
    with.collections.push(design);
    for i in indexes {
        check(&with, ChangeKind::CreateIndex(i.clone()))?;
        if let Some(owner) = with.collections.last_mut() {
            owner.indexes.push(i);
        }
    }
    Ok(())
}

/// Why a collection of `profile` takes no index of `choice`.
fn engine_refusal(choice: IndexChoice, profile: Profile) -> Option<String> {
    let takes = match choice {
        IndexChoice::Secondary => matches!(
            profile,
            Profile::Document | Profile::DocumentStrict | Profile::KeyValue
        ),
        IndexChoice::Unique => matches!(profile, Profile::Document | Profile::DocumentStrict),
        IndexChoice::FullText | IndexChoice::Vector => matches!(
            profile,
            Profile::Document
                | Profile::DocumentStrict
                | Profile::KeyValue
                | Profile::Columnar
                | Profile::Spatial
        ),
    };
    (!takes).then(|| {
        format!(
            "Studio cannot create a {} index on a {} collection: NodeDB does not support it there.",
            choice.label().to_lowercase(),
            profile.storage_label().to_lowercase()
        )
    })
}

/// What an index must pass beside `staged_changes::check`.
fn index(schema: &DesignSchema, i: &DesignIndex) -> Result<(), StudioError> {
    ident(&i.collection, "collection")?;
    for field in &i.fields {
        ident(field, "field")?;
    }
    if i.fields.len() != 1 {
        return Err(refused(format!(
            "An index covers one field. `{}` names {}.",
            i.name,
            i.fields.len()
        )));
    }
    if let (Some(owner), Some(choice)) = (schema.collection(&i.collection), i.choice())
        && let Some(why) = engine_refusal(choice, owner.profile())
    {
        return Err(refused(why));
    }
    if i.kind == IndexKind::Vector && i.vector.is_none_or(|v| v.dimensions == 0) {
        return Err(refused(format!(
            "`{}` declares no vector dimension, and a vector index needs one.",
            i.fields.join(", ")
        )));
    }
    Ok(())
}

/// Whether `text` stays inside the parentheses of `CHECK (...)`, read the
/// way the server's splitter and its CHECK parser both read it. The server
/// judges whether it is an expression.
fn check_expression(text: &str) -> Result<(), StudioError> {
    let bad = |why: &str| {
        Err(refused(format!(
            "Studio cannot send the check `{text}`: {why}"
        )))
    };
    if ["--", "/*", "*/"].iter().any(|m| text.contains(m)) {
        return bad("it holds a comment.");
    }
    // Either can open or end a quote in one parser and not in the other.
    if text.contains(['"', '\\', '$']) {
        return bad("NodeDB's CHECK parser does not take a double quote, a backslash or a `$`.");
    }
    let (mut quoted, mut depth) = (false, 0u32);
    for c in text.chars() {
        match c {
            '\'' => quoted = !quoted,
            '(' | ')' if quoted => {
                return bad(
                    "NodeDB counts a parenthesis inside a text value as one of its own, and stores half the check.",
                );
            }
            '(' => depth += 1,
            ')' if depth == 0 => return bad("its parentheses do not balance."),
            ')' => depth -= 1,
            _ => {}
        }
    }
    if quoted {
        return bad("a text value has no closing quote.");
    }
    if depth > 0 {
        return bad("its parentheses do not balance.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::collection::Attached;
    use crate::models::designer::change::PendingChange;
    use crate::models::designer::new::{ConstraintKind, SchemaMode, Storage};
    use crate::models::designer::{DesignField, LogicalReference, ObjectState, VectorMetric};
    use crate::models::schema::FieldType;

    const TEXT: FieldType = FieldType::String { max: None };

    pub(crate) fn form(name: &str, profile: Profile) -> NewCollection {
        let mut f = NewCollection::blank("default");
        f.name = name.into();
        (f.storage, f.schema) = match profile {
            Profile::Columnar => (Storage::Columnar, SchemaMode::Strict),
            Profile::KeyValue => (Storage::KeyValue, SchemaMode::Strict),
            Profile::DocumentStrict => (Storage::Document, SchemaMode::Strict),
            Profile::Document
            | Profile::Timeseries
            | Profile::Spatial
            | Profile::Vector
            | Profile::Array => (Storage::Document, SchemaMode::Flexible),
        };
        f.add_field("body", TEXT, false, false);
        f.add_field("v", FieldType::Vector { dimensions: 384 }, false, false);
        f
    }

    /// A catalog that holds `have`, of `profile`.
    fn holding(profile: Profile) -> DesignSchema {
        let mut have = form("have", profile).to_design().applied();
        have.collection.profile = profile;
        DesignSchema {
            database: "default".into(),
            collections: vec![have],
            ..DesignSchema::default()
        }
    }

    fn on(choice: IndexChoice, field: &str) -> ChangeKind {
        ChangeKind::CreateIndex(DesignIndex {
            name: "ix".into(),
            collection: "have".into(),
            kind: choice.kind(),
            unique: Some(choice.unique()),
            fields: vec![field.into()],
            vector: None,
            declared: None,
            state: ObjectState::Draft,
        })
    }

    fn why(r: Result<ChangeKind, StudioError>) -> String {
        r.expect_err("refused").to_string()
    }

    #[test]
    fn a_field_name_is_taken_once_and_stays_inside_the_shared_rule() {
        let schema = DesignSchema::default();
        for profile in [
            Profile::Document,
            Profile::DocumentStrict,
            Profile::KeyValue,
            Profile::Columnar,
        ] {
            assert!(check(&schema, ChangeKind::CreateCollection(form("a", profile))).is_ok());
            for (name, says) in [
                ("body", "must be unique"),
                // The server folds a bare name: `Body` is `body`.
                ("Body", "lowercase"),
                ("b-c", "lowercase"),
                ("b; DROP COLLECTION a", "lowercase"),
                ("__storage", "two underscores"),
                ("", "lowercase"),
            ] {
                let mut f = form("a", profile);
                f.add_field(name, FieldType::Int64, false, false);
                let e = why(check(&schema, ChangeKind::CreateCollection(f)));
                assert!(e.contains(says), "{profile:?} {name}: {e}");
            }
        }
        for name in ["A", "a-b", "a b", "a;b", "é", ""] {
            let f = form(name, Profile::DocumentStrict);
            assert!(
                check(&schema, ChangeKind::CreateCollection(f)).is_err(),
                "{name}"
            );
        }
    }

    /// The server reads a list that starts with one of these as options.
    #[test]
    fn a_first_field_is_not_named_like_an_option() {
        for (profile, taken) in [
            (Profile::Columnar, false),
            (Profile::DocumentStrict, false),
            // No column list goes out for this one.
            (Profile::Document, true),
        ] {
            let mut f = form("a", profile);
            f.fields[1].name = "metric".into();
            let first = |f: &NewCollection| {
                let mut f = f.clone();
                f.fields.swap(0, 1);
                check(&DesignSchema::default(), ChangeKind::CreateCollection(f))
            };
            assert_eq!(first(&f).is_ok(), taken, "{profile:?}");
            assert!(check(&DesignSchema::default(), ChangeKind::CreateCollection(f)).is_ok());
        }
    }

    #[test]
    fn a_taken_name_is_refused() {
        let mut schema = holding(Profile::DocumentStrict);
        schema.off_canvas = vec![crate::models::collection::Collection {
            name: "grid".into(),
            profile: Profile::Array,
            attached: vec![],
            description: String::new(),
            rows: None,
        }];
        // NodeDB takes a collection named like an array.
        for name in ["have", "grid"] {
            let f = form(name, Profile::DocumentStrict);
            let e = why(check(&schema, ChangeKind::CreateCollection(f)));
            assert!(e.contains("already exists"), "{e}");
        }
        // An index the create needs can be taken too, and by its own twin.
        let mut f = form("a", Profile::DocumentStrict);
        f.set_attached(Attached::FullText, true);
        let mut taken = f.to_design().indexes.remove(0);
        taken.collection = "have".into();
        schema.collections[0].indexes.push(taken);
        let e = why(check(&schema, ChangeKind::CreateCollection(f)));
        assert!(e.contains("idx_a_body"), "{e}");
        let mut f = form("b", Profile::DocumentStrict);
        f.set_attached(Attached::FullText, true);
        f.add_constraint(ConstraintKind::Unique);
        if let Some(Constraint::Unique { fields, .. }) = f.constraints.first_mut() {
            *fields = vec!["body".into()];
        }
        let e = why(check(&schema, ChangeKind::CreateCollection(f)));
        assert!(e.contains("idx_b_body"), "{e}");
    }

    #[test]
    fn each_engine_takes_only_the_indexes_it_has() {
        use IndexChoice as C;
        use Profile as P;
        let takes = |profile: P, choice: C| {
            let field = if choice == C::Vector { "v" } else { "body" };
            check(&holding(profile), on(choice, field)).is_ok()
        };
        for (profile, expected) in [
            (P::Document, [true, true, true, true]),
            (P::DocumentStrict, [true, true, true, true]),
            (P::KeyValue, [true, false, true, true]),
            (P::Columnar, [false, false, true, true]),
            (P::Spatial, [false, false, true, true]),
            (P::Timeseries, [false; 4]),
            (P::Vector, [false; 4]),
            (P::Array, [false; 4]),
        ] {
            assert_eq!(C::ALL.map(|c| takes(profile, c)), expected, "{profile:?}");
        }
        // The same rule holds for an index a create brings along.
        let mut f = form("a", P::Columnar);
        f.add_constraint(ConstraintKind::Unique);
        let e = why(check(
            &DesignSchema::default(),
            ChangeKind::CreateCollection(f),
        ));
        assert!(e.contains("columnar"), "{e}");
    }

    #[test]
    fn an_index_needs_a_declared_field_it_can_be_written_with() {
        let mut schema = holding(Profile::DocumentStrict);
        for field in ["nosuch", "v", ""] {
            assert!(
                check(&schema, on(IndexChoice::Secondary, field)).is_err(),
                "{field}"
            );
        }
        // The server folds a bare `Body` to `body`, which nothing declares.
        schema.collections[0]
            .fields
            .push(DesignField::new("Body", TEXT));
        let e = why(check(&schema, on(IndexChoice::Secondary, "Body")));
        assert!(e.contains("field name `Body`"), "{e}");
        // Neither does a bare name reach a collection that needs quotes.
        schema.collections[0].collection.name = "My Coll".into();
        let mut quoted = on(IndexChoice::Secondary, "body");
        if let ChangeKind::CreateIndex(i) = &mut quoted {
            i.collection = "My Coll".into();
        }
        let e = why(check(&schema, quoted));
        assert!(e.contains("collection name `My Coll`"), "{e}");
        let schema = holding(Profile::DocumentStrict);
        let mut two = on(IndexChoice::Secondary, "body");
        if let ChangeKind::CreateIndex(i) = &mut two {
            i.fields.push("id".into());
        }
        assert!(why(check(&schema, two)).contains("one field"));
    }

    #[test]
    fn a_vector_index_takes_its_dimension_from_the_field() {
        let schema = holding(Profile::DocumentStrict);
        let Ok(ChangeKind::CreateIndex(i)) = check(&schema, on(IndexChoice::Vector, "v")) else {
            panic!("a vector field takes a vector index");
        };
        let v = i.vector.expect("parameters");
        assert_eq!((v.dimensions, v.metric), (384, VectorMetric::Cosine));
        let mut zero = schema;
        zero.collections[0]
            .fields
            .push(DesignField::new("z", FieldType::Vector { dimensions: 0 }));
        assert!(why(check(&zero, on(IndexChoice::Vector, "z"))).contains("dimension"));
    }

    #[test]
    fn two_fields_cannot_be_unique_together() {
        let mut f = form("a", Profile::DocumentStrict);
        f.add_constraint(ConstraintKind::Unique);
        if let Some(Constraint::Unique { fields, .. }) = f.constraints.first_mut() {
            *fields = vec!["id".into(), "body".into()];
        }
        let e = why(check(
            &DesignSchema::default(),
            ChangeKind::CreateCollection(f),
        ));
        assert!(e.contains("id and body"), "{e}");
    }

    #[test]
    fn the_key_of_a_flexible_collection_is_id() {
        let mut f = form("a", Profile::Document);
        f.fields[0].name = "code".into();
        let e = why(check(
            &DesignSchema::default(),
            ChangeKind::CreateCollection(f.clone()),
        ));
        assert!(e.contains("always `id`"), "{e}");
        f.schema = SchemaMode::Strict;
        assert!(check(&DesignSchema::default(), ChangeKind::CreateCollection(f)).is_ok());
    }

    #[test]
    fn a_reference_is_unsupported() {
        let r = ChangeKind::AddReference(LogicalReference {
            id: String::new(),
            from_collection: "have".into(),
            from_field: "body".into(),
            to_collection: "have".into(),
            to_field: "id".into(),
            state: ObjectState::Draft,
        });
        let schema = holding(Profile::DocumentStrict);
        assert!(matches!(
            check(&schema, r),
            Err(StudioError::Unsupported { .. })
        ));
        let mut f = form("a", Profile::DocumentStrict);
        f.add_constraint(ConstraintKind::ForeignKey);
        if let Some(Constraint::ForeignKey {
            to_collection,
            to_field,
            ..
        }) = f.constraints.first_mut()
        {
            *to_collection = "have".into();
            *to_field = "id".into();
        }
        assert!(matches!(
            check(&schema, ChangeKind::CreateCollection(f)),
            Err(StudioError::Unsupported { .. })
        ));
    }

    fn with_check(expression: &str) -> ChangeKind {
        let mut f = form("a", Profile::DocumentStrict);
        f.add_constraint(ConstraintKind::Check);
        if let Some(Constraint::Check { expression: e, .. }) = f.constraints.first_mut() {
            *e = expression.into();
        }
        ChangeKind::CreateCollection(f)
    }

    /// No expression closes the constraint, adds a clause, or starts a
    /// second statement, in the server's splitter or in its CHECK parser.
    #[test]
    fn a_check_stays_inside_its_parentheses() {
        for bad in [
            "",
            "  ",
            "body <> ''); DROP COLLECTION have",
            "body <> '') ; DROP COLLECTION have; SELECT (1",
            "true); DROP COLLECTION have; --",
            "true) OR (false",
            "true), ADD CONSTRAINT x CHECK (true",
            "true -- )",
            "true /* ) */",
            "true */",
            "(true",
            "true)",
            "body <> 'a",
            "body <> 'a''",
            "body = ')'",
            "body = '(' OR true)",
            "body = ')' OR (true",
            "true; DROP COLLECTION have",
            "body <> E'a\\'); DROP COLLECTION have; --'",
            "body <> $$a$$",
            "\"body\" <> ''",
            "body <> $x$'$x$); DROP COLLECTION have; SELECT ($x$'$x$",
        ] {
            let got = check(&DesignSchema::default(), with_check(bad));
            assert!(got.is_err(), "{bad}");
        }
        for ok in [
            "body <> ''",
            "length(body) > 3 AND (body <> 'x' OR id <> 'it''s')",
            "body <> 'a; b'",
        ] {
            let kind = check(&DesignSchema::default(), with_check(ok)).expect(ok);
            let made = ddl::statements(&kind).expect("supported");
            let sql = &made[1].sql;
            // The server's own count of the parentheses ends at the last one.
            let body = sql.split_once("CHECK (").expect("a check").1;
            let mut depth = 1;
            let end = body.char_indices().find(|(_, c)| {
                depth += i32::from(*c == '(') - i32::from(*c == ')');
                depth == 0
            });
            assert_eq!(end.map(|(i, _)| &body[..i]), Some(ok));
            assert_eq!(end.map(|(i, _)| i + 1), Some(body.len()));
        }
    }

    #[test]
    fn a_review_says_what_nodedb_does_not_report() {
        let unique = on(IndexChoice::Unique, "body");
        assert!(warnings(&unique)[0].contains("unique"));
        assert!(warnings(&on(IndexChoice::Secondary, "body")).is_empty());
        assert!(warnings(&with_check("body <> ''"))[0].contains("chk_a_1"));
    }

    /// A staged change is judged with the ones staged before it.
    #[test]
    fn a_staged_collection_takes_an_index() {
        let staged = PendingChange {
            id: "chg-1".into(),
            kind: ChangeKind::CreateCollection(form("have", Profile::DocumentStrict)),
        };
        let schema = DesignSchema::default();
        assert!(check(&schema, on(IndexChoice::Secondary, "body")).is_err());
        assert!(
            check(
                &schema.with_pending(&[staged]),
                on(IndexChoice::Secondary, "body")
            )
            .is_ok()
        );
    }
}
