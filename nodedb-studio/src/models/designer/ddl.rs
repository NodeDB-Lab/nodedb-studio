//! DDL for staged changes, in the dialect NodeDB's parser accepts.
//!
//! `statements` builds each statement whole. The review shows them and a
//! backend sends them, so what the user read is what runs.
//!
//! A logical reference has no DDL: NodeDB does not enforce a foreign key, so
//! generating one would promise a check the server never makes.

use crate::models::collection::{Attached, Profile};
use crate::models::designer::change::{ChangeKind, DdlBlock, PendingChange, Unsupported};
use crate::models::designer::new::{Constraint, NewCollection};
use crate::models::designer::{DesignCollection, DesignField, DesignIndex};
use crate::models::schema::IndexKind;

/// What one statement makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Makes {
    Collection,
    /// The declared fields of a flexible document.
    Typeguard,
    Check {
        name: String,
        expression: String,
    },
    Index(DesignIndex),
}

/// One statement, without its closing `;`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    pub makes: Makes,
    pub sql: String,
}

impl Statement {
    fn lines(&self) -> impl Iterator<Item = String> + '_ {
        let last = self.sql.lines().count().saturating_sub(1);
        self.sql
            .lines()
            .enumerate()
            .map(move |(i, l)| format!("{l}{}", if i == last { ";" } else { "" }))
    }
}

/// The statements `change` runs, in order. A reference runs none. `Err` is
/// why the generator cannot express it.
pub fn statements(change: &ChangeKind) -> Result<Vec<Statement>, String> {
    match change {
        ChangeKind::CreateCollection(new) => create_collection(new),
        ChangeKind::CreateIndex(index) => Ok(vec![index_of(index)?]),
        ChangeKind::AddReference(_) => Ok(Vec::new()),
    }
}

/// The blocks and unsupported changes for `pending`, in staging order.
pub fn blocks(pending: &[PendingChange]) -> (Vec<DdlBlock>, Vec<Unsupported>) {
    let mut blocks = Vec::new();
    let mut unsupported = Vec::new();
    for change in pending {
        let made = match statements(&change.kind) {
            Ok(made) => made,
            Err(reason) => {
                unsupported.push(Unsupported {
                    change_id: change.id.clone(),
                    reason,
                });
                continue;
            }
        };
        let mut lines = script(&made);
        let metadata = match &change.kind {
            ChangeKind::CreateCollection(new) => {
                if new.attached(Attached::Graph) {
                    lines.push(String::new());
                    lines.push(
                        "-- Graph: no statement. Add edges with GRAPH INSERT EDGE.".to_string(),
                    );
                }
                false
            }
            ChangeKind::CreateIndex(_) => false,
            ChangeKind::AddReference(r) => {
                lines = vec![
                    format!(
                        "-- {}.{} -> {}.{}",
                        r.from_collection, r.from_field, r.to_collection, r.to_field
                    ),
                    "-- Logical reference. Stored as workspace metadata.".to_string(),
                    "-- NodeDB does not enforce it, so no statement runs.".to_string(),
                ];
                true
            }
        };
        blocks.push(DdlBlock {
            change_id: change.id.clone(),
            lines,
            metadata,
        });
    }
    (blocks, unsupported)
}

/// `made` line by line, a blank line between statements.
fn script(made: &[Statement]) -> Vec<String> {
    let mut out = Vec::new();
    for s in made {
        if !out.is_empty() {
            out.push(String::new());
        }
        out.extend(s.lines());
    }
    out
}

fn index_of(i: &DesignIndex) -> Result<Statement, String> {
    let on = format!("{} ON {}", i.name, i.collection);
    let field = i.fields.join(", ");
    let sql = match i.kind {
        IndexKind::Secondary if i.unique == Some(true) => {
            format!("CREATE UNIQUE INDEX {on}({field})")
        }
        IndexKind::Secondary => format!("CREATE INDEX {on}({field})"),
        // One line: NodeDB reads this statement by its first words, spaces
        // between them.
        IndexKind::FullText => format!("CREATE FULLTEXT INDEX {on}({field})"),
        IndexKind::Vector => {
            let v = i
                .vector
                .ok_or_else(|| format!("`{}` has no dimension and metric.", i.name))?;
            // Without the field the index covers no column a search names.
            format!(
                "CREATE VECTOR INDEX {on} ({field}) METRIC {} DIM {}",
                v.metric.ddl(),
                v.dimensions
            )
        }
        IndexKind::Primary | IndexKind::Spatial => {
            return Err(format!(
                "`{}` has a kind the Designer cannot create.",
                i.name
            ));
        }
    };
    Ok(Statement {
        makes: Makes::Index(i.clone()),
        sql,
    })
}

/// The statement that makes `i`, for a preview. What the catalog does not
/// list is said in a comment, never guessed.
pub fn index_lines(i: &DesignIndex) -> Vec<String> {
    if let Some(kind) = &i.declared {
        return vec![format!(
            "-- Index {} on {} is {kind}. Studio has no statement for that kind.",
            i.name,
            i.fields.join(", ")
        )];
    }
    let mut out = Vec::new();
    if i.kind == IndexKind::Secondary && i.unique.is_none() {
        out.push(format!(
            "-- NodeDB does not report whether {} is unique.",
            i.name
        ));
    }
    match index_of(i) {
        Ok(s) => out.extend(s.lines()),
        Err(_) if i.kind == IndexKind::Vector && !i.state.is_draft() => out.push(format!(
            "-- {}: the catalog does not list the metric and dimension of a vector index.",
            i.name
        )),
        Err(_) => {}
    }
    out
}

/// The name of the `n`th check of `collection`, from 1.
fn check_name(collection: &str, n: usize) -> String {
    format!("chk_{collection}_{n}")
}

/// The statements that create a collection from the form, with its checks
/// and the indexes its constraints and capabilities need.
fn create_collection(new: &NewCollection) -> Result<Vec<Statement>, String> {
    let design = new.to_design();
    let mut out = definition(&new.name, new.profile(), &design.fields, true)?;
    // NodeDB refuses a CHECK inside CREATE COLLECTION.
    let checks = new.constraints.iter().filter_map(|c| match c {
        Constraint::Check { expression, .. } => Some(expression.trim()),
        Constraint::Unique { .. } | Constraint::ForeignKey { .. } => None,
    });
    out.extend(checks.enumerate().map(|(i, expression)| {
        let name = check_name(&new.name, i + 1);
        Statement {
            sql: format!(
                "ALTER COLLECTION {} ADD CONSTRAINT {name} CHECK ({expression})",
                new.name
            ),
            makes: Makes::Check {
                name,
                expression: expression.to_string(),
            },
        }
    }));
    for index in &design.indexes {
        out.push(index_of(index)?);
    }
    Ok(out)
}

/// The statements that recreate an applied collection, for the Properties
/// DDL tab. Generated from the catalog read, not stored by the server. What
/// Studio does not know is a comment in the server's own words.
pub fn describe(c: &DesignCollection) -> Vec<String> {
    let mut out = vec![
        "-- Not shown: column defaults and other column options, checks, and typeguard checks."
            .to_string(),
    ];
    let (known, unknown): (Vec<_>, Vec<_>) = c.fields.iter().cloned().partition(DesignField::known);
    out.extend(unknown.iter().map(|f| {
        format!(
            "-- Field {} is {}. Studio has no type for it, so the statement leaves it out.",
            f.name(),
            f.type_word()
        )
    }));
    // A flexible collection can declare columns and have no typeguard.
    let guarded = c.heading.is_some();
    match definition(c.name(), c.profile(), &known, guarded) {
        Ok(made) => out.extend(script(&made)),
        Err(why) => return vec![format!("-- {why}")],
    }
    for index in &c.indexes {
        let lines = index_lines(index);
        if !lines.is_empty() {
            out.push(String::new());
            out.extend(lines);
        }
    }
    out
}

fn column(f: &DesignField) -> String {
    let ty = f.declared.clone().unwrap_or_else(|| f.ty().ddl());
    let mut s = format!("{} {ty}", f.name());
    if f.primary {
        s.push_str(" PRIMARY KEY");
    } else if f.schema.required {
        s.push_str(" NOT NULL");
    }
    if f.schema.time_key {
        s.push_str(" TIME_KEY");
    }
    s
}

/// The create, and for a `guarded` flexible document the typeguard that
/// enforces its declared fields.
fn definition(
    name: &str,
    profile: Profile,
    fields: &[DesignField],
    guarded: bool,
) -> Result<Vec<Statement>, String> {
    let list = |rows: Vec<String>| rows.join(",\n  ");
    let create = |sql: String| Statement {
        makes: Makes::Collection,
        sql,
    };
    let engine = match profile {
        Profile::Document => {
            if !guarded && !fields.is_empty() {
                let columns = list(fields.iter().map(column).collect());
                return Ok(vec![create(format!(
                    "CREATE COLLECTION {name} (\n  {columns}\n)"
                ))]);
            }
            let mut out = vec![create(format!("CREATE COLLECTION {name}"))];
            if !fields.is_empty() {
                let guards = fields.iter().map(|f| {
                    let ty = (f.declared.clone())
                        .unwrap_or_else(|| f.ty().ddl().replace("TEXT", "STRING"));
                    let required = if f.schema.required || f.primary {
                        " REQUIRED"
                    } else {
                        ""
                    };
                    format!("{} {ty}{required}", f.name())
                });
                out.push(Statement {
                    makes: Makes::Typeguard,
                    sql: format!(
                        "CREATE TYPEGUARD ON {name} (\n  {}\n)",
                        list(guards.collect())
                    ),
                });
            }
            return Ok(out);
        }
        Profile::DocumentStrict => "document_strict",
        Profile::KeyValue => "kv",
        Profile::Columnar => "columnar",
        Profile::Timeseries => "timeseries",
        Profile::Spatial => "spatial",
        Profile::Array => return Err(format!("{name}: arrays use CREATE ARRAY.")),
        Profile::Vector => {
            return Err(format!(
                "{name}: a vector collection needs vector_field and dim. Write its DDL by hand."
            ));
        }
    };
    Ok(vec![create(format!(
        "CREATE COLLECTION {name} (\n  {}\n) WITH (engine='{engine}')",
        list(fields.iter().map(column).collect())
    ))])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::designer::new::{ConstraintKind, SchemaMode, Storage};
    use crate::models::designer::{ObjectState, VectorMetric, VectorParams};
    use crate::models::schema::FieldType;

    /// What the review shows for `new`.
    fn shown(new: &NewCollection) -> String {
        script(&create_collection(new).expect("supported")).join("\n")
    }

    fn shipments() -> NewCollection {
        let mut f = NewCollection::blank("analytics");
        f.name = "shipments".into();
        f.schema = SchemaMode::Strict;
        f.add_field("order_id", FieldType::Uuid, true, false);
        f.add_field("status", FieldType::String { max: None }, true, false);
        f.add_field("shipped_at", FieldType::Timestamp, false, false);
        f
    }

    #[test]
    fn a_strict_collection_declares_typed_columns() {
        assert_eq!(
            shown(&shipments()),
            "CREATE COLLECTION shipments (\n  id UUID PRIMARY KEY,\n  order_id UUID NOT NULL,\n  status TEXT NOT NULL,\n  shipped_at TIMESTAMP\n) WITH (engine='document_strict');"
        );
    }

    #[test]
    fn a_flexible_document_gets_a_typeguard() {
        let mut f = shipments();
        f.schema = SchemaMode::Flexible;
        let ddl = shown(&f);
        assert!(ddl.starts_with("CREATE COLLECTION shipments;\n\nCREATE TYPEGUARD ON shipments ("));
        assert!(ddl.contains("  status STRING REQUIRED,"));
        assert!(ddl.contains("  shipped_at TIMESTAMP\n);"));
    }

    #[test]
    fn engines_follow_the_storage() {
        let mut f = shipments();
        f.storage = Storage::Columnar;
        assert!(shown(&f).ends_with("WITH (engine='columnar');"));
        f.storage = Storage::KeyValue;
        assert!(shown(&f).ends_with("WITH (engine='kv');"));
    }

    #[test]
    fn a_unique_constraint_creates_a_unique_index() {
        let mut f = shipments();
        f.add_constraint(ConstraintKind::Unique);
        if let Some(Constraint::Unique { fields, .. }) = f.constraints.first_mut() {
            *fields = vec!["order_id".into()];
        }
        assert!(
            shown(&f)
                .contains("CREATE UNIQUE INDEX idx_shipments_order_id ON shipments(order_id);")
        );
    }

    /// NodeDB refuses a CHECK inside CREATE COLLECTION, so each one is a
    /// statement of its own, before the indexes.
    #[test]
    fn a_check_constraint_follows_the_create() {
        let mut f = shipments();
        f.add_constraint(ConstraintKind::Check);
        f.add_constraint(ConstraintKind::Unique);
        f.add_constraint(ConstraintKind::Check);
        for c in &mut f.constraints {
            if let Constraint::Check { expression, .. } = c {
                *expression = " status <> '' ".into();
            }
        }
        let made = create_collection(&f).expect("supported");
        assert!(!made[0].sql.contains("CHECK"));
        assert_eq!(
            made[2].sql,
            "ALTER COLLECTION shipments ADD CONSTRAINT chk_shipments_2 CHECK (status <> '')"
        );
        assert!(matches!(
            made.iter().map(|s| &s.makes).collect::<Vec<_>>()[..],
            [
                Makes::Collection,
                Makes::Check { .. },
                Makes::Check { .. },
                Makes::Index(_)
            ]
        ));
    }

    /// The review shows the statements a backend sends, each closed once.
    #[test]
    fn the_review_shows_each_statement_as_it_is_sent() {
        let mut f = shipments();
        f.schema = SchemaMode::Flexible;
        f.add_constraint(ConstraintKind::Unique);
        let change = PendingChange {
            id: "chg-1".into(),
            kind: ChangeKind::CreateCollection(f),
        };
        let sent: Vec<String> = statements(&change.kind)
            .expect("supported")
            .into_iter()
            .map(|s| format!("{};", s.sql))
            .collect();
        assert_eq!(sent.len(), 3);
        assert_eq!(blocks(&[change]).0[0].lines.join("\n"), sent.join("\n\n"));
    }

    fn index(kind: IndexKind) -> DesignIndex {
        DesignIndex {
            name: "idx_articles_body".into(),
            collection: "articles".into(),
            kind,
            unique: Some(false),
            fields: vec!["body".into()],
            vector: Some(VectorParams {
                dimensions: 384,
                metric: VectorMetric::Cosine,
            }),
            declared: None,
            state: ObjectState::Draft,
        }
    }

    #[test]
    fn an_index_is_one_line_that_names_its_field() {
        assert_eq!(
            index_lines(&index(IndexKind::FullText)),
            ["CREATE FULLTEXT INDEX idx_articles_body ON articles(body);"]
        );
        assert_eq!(
            index_lines(&index(IndexKind::Vector)),
            ["CREATE VECTOR INDEX idx_articles_body ON articles (body) METRIC cosine DIM 384;"]
        );
        assert!(index_of(&index(IndexKind::Spatial)).is_err());
    }

    /// What the catalog does not list is a comment, never a guess.
    #[test]
    fn an_applied_index_says_what_the_catalog_does_not_list() {
        let mut secondary = index(IndexKind::Secondary);
        secondary.unique = None;
        assert_eq!(
            index_lines(&secondary),
            [
                "-- NodeDB does not report whether idx_articles_body is unique.",
                "CREATE INDEX idx_articles_body ON articles(body);"
            ]
        );
        let vector = DesignIndex {
            vector: None,
            state: ObjectState::Applied,
            ..index(IndexKind::Vector)
        };
        let lines = index_lines(&vector);
        assert!(lines.len() == 1 && lines[0].starts_with("-- "), "{lines:?}");
        // A draft without a dimension shows nothing: no field fits it yet.
        let draft = DesignIndex {
            state: ObjectState::Draft,
            ..vector
        };
        assert!(index_lines(&draft).is_empty());
    }

    /// A flexible collection can declare columns with no typeguard.
    #[test]
    fn a_flexible_collection_without_a_typeguard_shows_none() {
        let mut c = shipments().to_design();
        c.collection.profile = Profile::Document;
        assert!(
            describe(&c)
                .join("\n")
                .contains("\nCREATE COLLECTION shipments (\n  id UUID PRIMARY KEY,")
        );
        c.heading = Some(crate::models::designer::FieldsHeading::Declared);
        assert!(describe(&c).join("\n").contains("CREATE TYPEGUARD"));
    }

    #[test]
    fn a_reference_generates_comments_and_no_foreign_key() {
        let change = PendingChange {
            id: "chg-2".into(),
            kind: ChangeKind::AddReference(crate::models::designer::LogicalReference {
                id: String::new(),
                from_collection: "shipments".into(),
                from_field: "order_id".into(),
                to_collection: "orders".into(),
                to_field: "id".into(),
                state: ObjectState::Draft,
            }),
        };
        let (blocks, unsupported) = blocks(&[change]);
        assert!(unsupported.is_empty());
        assert!(blocks[0].metadata);
        let text = blocks[0].lines.join("\n");
        assert!(!text.to_uppercase().contains("FOREIGN KEY"));
        assert!(blocks[0].lines.iter().all(|l| l.starts_with("--")));
    }
}
