//! Applying staged changes: one statement at a time, in staging order, each
//! read back from the catalog before it counts.
//!
//! NodeDB 0.7.0, checked live over native:
//! - `CREATE COLLECTION n` over a dropped `n` destroys the dropped data for
//!   good. Inside a transaction the server refuses it instead
//!   (`collection/create/build.rs`), so the create goes out as
//!   `BEGIN; CREATE COLLECTION ...; COMMIT`, in ONE request. Sent one by
//!   one, a collection another session makes between the CREATE and the
//!   COMMIT is overwritten: the server does not look again at COMMIT.
//! - The request runs on a connection of its own, never a pooled one. It
//!   closes on every path, and the server rolls back what it left open.
//! - A UNIQUE index whose build finds a duplicate leaves its name taken,
//!   although no statement lists or drops it.

use std::cell::RefCell;

use nodedb_client::{NativeClient, NodeDbError};
use nodedb_types::error::ErrorDetails;

use crate::models::collection::Profile;
use crate::models::designer::DesignSchema;
use crate::models::designer::change::{ApplyReport, ChangeKind, DryRun, PendingChange};
use crate::models::designer::ddl::{Makes, Statement, statements};
use crate::services::decode::decode_rows;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::designer::base::Scope;
use crate::services::nodedb::designer::catalog::{guarded, read_one};
use crate::services::nodedb::explorer::records::table;
use crate::services::nodedb::explorer::{decode_indexes, index_kind};
use crate::services::nodedb::jobs::write::unanswered;
use crate::services::nodedb::sql::ident;
use crate::services::nodedb::workbench::conn::open;

fn refused(reason: impl Into<String>) -> StudioError {
    StudioError::Refused {
        reason: reason.into(),
    }
}

/// The collection a change makes or works on.
fn collection_of(kind: &ChangeKind) -> &str {
    match kind {
        ChangeKind::CreateCollection(new) => &new.name,
        ChangeKind::CreateIndex(i) => &i.collection,
        ChangeKind::AddReference(r) => &r.from_collection,
    }
}

fn label(collection: &str, makes: &Makes) -> String {
    match makes {
        Makes::Collection => format!("collection {collection}"),
        Makes::Typeguard => format!("the typeguard of {collection}"),
        Makes::Check { name, .. } => format!("check {name}"),
        Makes::Index(i) => format!("index {}", i.name),
    }
}

fn labels<'a>(collection: &str, made: impl Iterator<Item = &'a Statement>) -> String {
    made.map(|s| label(collection, &s.makes))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Why statement `at` of a change did not count, with what the change made
/// before it and what was not sent after it. A change of several statements
/// is not atomic.
fn stopped(collection: &str, made: &[Statement], at: usize, why: &str) -> String {
    let (before, after) = (&made[..at], made.get(at + 1..).unwrap_or_default());
    let mut out = String::new();
    if !before.is_empty() {
        out = format!(
            "The database holds {} now. ",
            labels(collection, before.iter())
        );
    }
    out.push_str(why);
    if !after.is_empty() {
        out.push_str(&format!(" Not sent: {}.", labels(collection, after.iter())));
    }
    out
}

/// What a lost answer to the statement that makes `what` means.
fn outcome_unknown(what: &str, e: &StudioError) -> String {
    format!(
        "The outcome of creating {what} is unknown: {e}. It can exist. Check the catalog before you apply again."
    )
}

/// What the server's answer `e` to a statement means for the user.
fn server_said(collection: &str, makes: &Makes, e: NodeDbError) -> String {
    let what = label(collection, makes);
    match (makes, e.details()) {
        (Makes::Collection, ErrorDetails::ActiveSqlTransaction { .. })
            if e.message().contains("soft-deleted") =>
        {
            format!(
                "Studio did not create {collection}: the name still holds a dropped collection, and a create destroys its data. Restore it with `UNDROP COLLECTION {collection}` in the Query workbench, or choose another name."
            )
        }
        (Makes::Index(i), ErrorDetails::ConstraintViolation { .. }) => {
            let e = StudioError::from(e);
            format!(
                "NodeDB did not build {what}: {e}. It keeps the name of an index whose build failed, so stage it again under a name other than {}.",
                i.name
            )
        }
        _ => {
            let e = StudioError::from(e);
            if unanswered(&e) {
                outcome_unknown(&what, &e)
            } else {
                format!("NodeDB did not create {what}: {e}.")
            }
        }
    }
}

/// Whether the catalog holds what `makes` says, as `kind` defines it.
async fn landed(c: &NativeClient, kind: &ChangeKind, makes: &Makes) -> Result<bool, StudioError> {
    let name = ident(collection_of(kind), "collection")?;
    match (makes, kind) {
        (Makes::Collection, ChangeKind::CreateCollection(new)) => {
            let found = match read_one(c, name, &[]).await {
                Err(StudioError::NotFound(_)) => return Ok(false),
                found => found?,
            };
            // The typeguard holds the fields of a flexible collection.
            Ok(found.profile() == new.profile()
                && (found.profile() == Profile::Document || found.fields == new.to_design().fields))
        }
        (Makes::Typeguard, ChangeKind::CreateCollection(new)) => {
            let found = guarded(&table(c, &format!("SHOW TYPEGUARD ON {name}")).await?)?;
            let want = new.to_design().fields;
            Ok(found
                .iter()
                .map(|f| &f.schema)
                .eq(want.iter().map(|f| &f.schema)))
        }
        (
            Makes::Check {
                name: check,
                expression,
            },
            _,
        ) => {
            let listed = table(c, &format!("SHOW CONSTRAINTS ON {name}")).await?;
            let rows = decode_rows(&listed, &["name", "kind", "detail"], |r| {
                Ok(r.field("name")? == check
                    && r.field("kind")? == "check"
                    && r.field("detail")? == expression)
            })?;
            Ok(rows.contains(&true))
        }
        (Makes::Index(i), _) => {
            let rows = decode_indexes(&table(c, &format!("SHOW INDEXES ON {name}")).await?)?;
            Ok(rows.iter().any(|r| {
                r.name == i.name
                    && r.collection == i.collection
                    && index_kind(&r.kind) == i.kind
                    && r.fields == i.fields
            }))
        }
        (Makes::Collection | Makes::Typeguard, _) => Ok(false),
    }
}

/// What the database already holds of a change whose name is taken, as the
/// end of the review's error. A change that stopped halfway reads this way,
/// and so does one whose answer was lost. Nothing is sent again.
pub(super) async fn held(
    c: &NativeClient,
    schema: &DesignSchema,
    kind: &ChangeKind,
) -> Result<String, StudioError> {
    let name = collection_of(kind);
    let taken = match kind {
        ChangeKind::CreateCollection(_) => schema.collection(name).is_some(),
        ChangeKind::CreateIndex(i) => schema.index(&i.name).is_some_and(|x| x.collection == name),
        ChangeKind::AddReference(_) => false,
    };
    let Ok(made) = statements(kind) else {
        return Ok(String::new());
    };
    if !taken {
        return Ok(String::new());
    }
    let mut missing = Vec::new();
    for (i, s) in made.iter().enumerate() {
        if !landed(c, kind, &s.makes).await? {
            if i == 0 {
                return Ok(" What exists is not what this change creates.".to_string());
            }
            missing.push(s);
        }
    }
    let unique = made
        .iter()
        .any(|s| matches!(&s.makes, Makes::Index(i) if i.unique == Some(true)));
    Ok(if missing.is_empty() && unique {
        " The database holds all of this change, but NodeDB does not report whether the index is unique. Check that in the Query workbench, then discard this change.".to_string()
    } else if missing.is_empty() {
        " The database holds all of this change: discard it.".to_string()
    } else {
        format!(
            " What exists matches this change, except that it lacks {}. Run the statements for those in the Query workbench, then discard this change.",
            labels(name, missing.into_iter())
        )
    })
}

/// Where the apply is, for the report when the time limit cuts it off.
struct At {
    change: PendingChange,
    statement: usize,
    /// The statement went out.
    sent: bool,
}

type Progress = RefCell<Option<At>>;

/// The report of an apply the time limit `e` ended at `at`.
fn cut_off(
    mut report: ApplyReport,
    at: Option<At>,
    e: &StudioError,
) -> Result<ApplyReport, StudioError> {
    let Some(at) = at else {
        return Err(refused(
            "The server did not answer Studio's reads of the catalog in time. No statement was sent.",
        ));
    };
    if report.applied.contains(&at.change.id) {
        return Ok(report);
    }
    let name = collection_of(&at.change.kind);
    let made = statements(&at.change.kind).map_err(refused)?;
    let what = labels(name, made.iter().skip(at.statement).take(1));
    let why = if at.sent {
        outcome_unknown(&what, e)
    } else {
        format!("The time limit ended before Studio sent the statement for {what}.")
    };
    let why = stopped(name, &made, at.statement, &why);
    report.failed = Some((at.change.id, why));
    Ok(report)
}

impl NodeDbConnectionService {
    pub(super) async fn apply_design(&self, reviewed: u64) -> Result<ApplyReport, StudioError> {
        // Two applies of one staged set send each statement twice, and the
        // panel that started the first can be gone.
        if self.writes.get() > 0 {
            return Err(refused(
                "Another write still runs on this connection. Wait until it ends, then apply.",
            ));
        }
        // DDL runs outside the workbench's transaction, so an open one's
        // ROLLBACK would not undo it.
        let _write = self.outside_tx()?;
        let s = self.design_scope()?;
        let report = RefCell::new(ApplyReport {
            applied: Vec::new(),
            failed: None,
        });
        let progress = Progress::default();
        // The time limit is the one outer error: every other end is inside.
        let ended = self
            .limited(async { Ok(self.apply_on(&s, reviewed, &report, &progress).await) })
            .await;
        match ended {
            Ok(answer) => answer.map(|()| report.into_inner()),
            Err(e) => cut_off(report.into_inner(), progress.into_inner(), &e),
        }
    }

    /// `Err` only before the first statement: from there on, how it ended is
    /// in `report`.
    async fn apply_on(
        &self,
        s: &Scope,
        reviewed: u64,
        report: &RefCell<ApplyReport>,
        progress: &Progress,
    ) -> Result<(), StudioError> {
        let r = self.review_on(s).await?;
        if r.revision != reviewed {
            return Err(StudioError::StaleRevision {
                object: "The staged design or the catalog".to_string(),
                expected: reviewed,
                stored: r.revision,
            });
        }
        if let DryRun::Failed { errors } = &r.dry_run {
            return Err(refused(errors.join(" ")));
        }
        if !r.can_apply() {
            return Err(refused("A staged change cannot be generated."));
        }
        for change in self.staged(&s.key, |p| p.pending().to_vec()) {
            // Discarded or edited while an earlier change ran.
            let end = if self.staged(&s.key, |p| p.pending().contains(&change)) {
                self.apply_change(s, &change, progress).await
            } else {
                Err("It was discarded or edited while the apply ran. It was not sent.".to_string())
            };
            if let Err(why) = end {
                report.borrow_mut().failed = Some((change.id, why));
                break;
            }
            self.staged(&s.key, |p| p.applied(&change.id));
            report.borrow_mut().applied.push(change.id);
        }
        Ok(())
    }

    async fn apply_change(
        &self,
        s: &Scope,
        change: &PendingChange,
        progress: &Progress,
    ) -> Result<(), String> {
        let name = collection_of(&change.kind);
        let made = statements(&change.kind)?;
        for (at, statement) in made.iter().enumerate() {
            let what = label(name, &statement.makes);
            let mark = |sent| {
                progress.replace(Some(At {
                    change: change.clone(),
                    statement: at,
                    sent,
                }));
            };
            mark(false);
            let sent = if statement.makes == Makes::Collection {
                let mut own = open(&s.config).await.map_err(|e| {
                    stopped(
                        name,
                        &made,
                        at,
                        &format!(
                            "Studio could not open a connection for {what}: {e}. It was not sent."
                        ),
                    )
                })?;
                mark(true);
                own.execute_sql(&format!("BEGIN;\n{};\nCOMMIT;", statement.sql))
                    .await
            } else {
                mark(true);
                s.client.query(&statement.sql).await
            };
            let why = match sent {
                Err(e) => server_said(name, &statement.makes, e),
                Ok(_) => match landed(&s.client, &change.kind, &statement.makes).await {
                    Ok(true) => continue,
                    Ok(false) => format!(
                        "NodeDB accepted the statement for {what}, but its catalog does not show it as staged. Check the catalog before you apply again."
                    ),
                    Err(e) => format!(
                        "NodeDB accepted the statement for {what}, but Studio could not read it back: {e}. Check the catalog before you apply again."
                    ),
                },
            };
            return Err(stopped(name, &made, at, &why));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::models::collection::Attached;
    use crate::models::designer::new::{Constraint, ConstraintKind, NewCollection, SchemaMode};
    use crate::models::schema::FieldType;
    use crate::services::designer_data::DesignerData;
    use crate::services::nodedb::service::silent;

    /// A collection, its check and its full-text index.
    fn change() -> PendingChange {
        let mut f = NewCollection::blank("default");
        f.name = "a".into();
        f.schema = SchemaMode::Strict;
        f.add_field("body", FieldType::String { max: None }, false, false);
        f.add_constraint(ConstraintKind::Check);
        if let Some(Constraint::Check { expression, .. }) = f.constraints.first_mut() {
            *expression = "body <> ''".into();
        }
        f.set_attached(Attached::FullText, true);
        PendingChange {
            id: "chg-1".into(),
            kind: ChangeKind::CreateCollection(f),
        }
    }

    fn nothing_yet() -> ApplyReport {
        ApplyReport {
            applied: Vec::new(),
            failed: None,
        }
    }

    #[tokio::test]
    async fn an_apply_holds_the_guard_and_ends_at_its_limit() {
        let (_server, svc) = silent();
        let (answer, held) = tokio::join!(
            tokio::time::timeout(Duration::from_secs(5), svc.apply_changes(1)),
            async {
                tokio::time::sleep(Duration::from_millis(10)).await;
                let second = svc.apply_changes(1).await.map_err(|e| e.to_string());
                assert!(
                    matches!(&second, Err(e) if e.contains("still runs")),
                    "{second:?}"
                );
                svc.writes.get()
            }
        );
        assert_eq!(held, 1, "the guard is held while the apply runs");
        let answer = answer.expect("ends at its limit");
        assert!(
            matches!(&answer, Err(e) if e.to_string().contains("No statement was sent")),
            "{answer:?}"
        );
        assert_eq!(svc.writes.get(), 0, "the guard drops at the limit");
    }

    #[test]
    fn a_lost_answer_is_an_unknown_outcome() {
        let late = refused("no answer");
        let at = |statement, sent| {
            let at = At {
                change: change(),
                statement,
                sent,
            };
            let report = cut_off(nothing_yet(), Some(at), &late).expect("a report");
            assert!(report.applied.is_empty());
            report.failed.expect("stopped").1
        };
        let why = at(0, true);
        assert!(why.contains("creating collection a is unknown"), "{why}");
        assert!(why.contains("Check the catalog"), "{why}");
        assert!(
            why.ends_with("Not sent: check chk_a_1, index idx_a_body."),
            "{why}"
        );
        let why = at(2, true);
        assert!(
            why.starts_with("The database holds collection a, check chk_a_1 now."),
            "{why}"
        );
        let why = at(0, false);
        assert!(why.contains("before Studio sent"), "{why}");
        // The limit ran out after the last change was done.
        let mut done = nothing_yet();
        done.applied.push("chg-1".into());
        let at = At {
            change: change(),
            statement: 2,
            sent: true,
        };
        assert_eq!(cut_off(done.clone(), Some(at), &late).ok(), Some(done));
    }

    #[test]
    fn a_server_refusal_says_what_to_do() {
        let dropped = NodeDbError::active_sql_transaction(
            "CREATE COLLECTION over soft-deleted collection cannot run inside a transaction block",
        );
        let why = server_said("a", &Makes::Collection, dropped);
        assert!(why.contains("`UNDROP COLLECTION a`"), "{why}");
        let lost = NodeDbError::sync_connection_failed("reset");
        let why = server_said("a", &Makes::Typeguard, lost);
        assert!(why.contains("the typeguard of a is unknown"), "{why}");
        let denied = NodeDbError::authorization_denied("collection a");
        let why = server_said("a", &Makes::Typeguard, denied);
        assert!(
            why.starts_with("NodeDB did not create the typeguard of a:"),
            "{why}"
        );
    }
}
