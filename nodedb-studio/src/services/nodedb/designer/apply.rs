//! Applying staged changes: one change is one request, in staging order,
//! each read back from the catalog before it counts.
//!
//! NodeDB 0.7.0, checked live over native:
//! - `CREATE COLLECTION n` over a dropped `n` destroys the dropped data for
//!   good. Inside a transaction the server refuses it instead
//!   (`collection/create/build.rs`), so a create goes out between `BEGIN`
//!   and `COMMIT`, with its typeguard, checks and indexes. A statement the
//!   server refuses leaves nothing of the change behind.
//! - COMMIT does not look again at the names. Two creates of one name that
//!   run together both answer OK, and the later COMMIT replaces the earlier
//!   collection. An index name goes the same way. Studio checks the names
//!   right before it sends, and cannot close what is left of that window.
//! - An index builds after the catalog lands, so COMMIT can answer with an
//!   error when the whole change is in the catalog.
//! - A UNIQUE index whose build finds a duplicate leaves its name taken,
//!   although no statement lists or drops it.
//!
//! Every request goes out once, on one connection of the apply's own. It
//! closes on every path, and the server rolls back what it left open. A
//! pooled one carries the open transaction of a refused create to the next
//! caller.

use std::cell::RefCell;

use nodedb_client::NodeDbError;
use nodedb_client::native::connection::NativeConnection;
use nodedb_types::error::ErrorDetails;

use crate::models::collection::Profile;
use crate::models::designer::change::{ApplyReport, ChangeKind, DryRun, PendingChange};
use crate::models::designer::ddl::{Makes, statements};
use crate::models::designer::{DesignField, DesignSchema, FieldsHeading};
use crate::services::decode::decode_rows;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::designer::base::Scope;
use crate::services::nodedb::designer::catalog::read_one;
use crate::services::nodedb::explorer::decode_indexes;
use crate::services::nodedb::explorer::records::table;
use crate::services::nodedb::jobs::write::unanswered;
use crate::services::nodedb::sql::ident;
use crate::services::nodedb::workbench::conn::open;
use crate::services::nodedb::workbench::sql;

pub(super) fn refused(reason: impl Into<String>) -> StudioError {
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

/// Whether the request for `kind` runs in a transaction.
pub(super) fn wraps(kind: &ChangeKind) -> bool {
    matches!(kind, ChangeKind::CreateCollection(_))
}

/// The request that makes `kind`. Refused unless the text reads as exactly
/// the statements Studio put in it.
pub(super) fn request(kind: &ChangeKind) -> Result<String, StudioError> {
    let made = statements(kind).map_err(refused)?;
    let mut parts: Vec<&str> = made.iter().map(|s| s.sql.as_str()).collect();
    if wraps(kind) {
        parts.insert(0, "BEGIN");
        parts.push("COMMIT");
    }
    let text = format!("{};", parts.join(";\n"));
    if sql::statements(&text) != parts {
        return Err(refused(format!(
            "The statements for {} do not read as {} statements. Studio does not send them.",
            collection_of(kind),
            parts.len()
        )));
    }
    Ok(text)
}

/// The parts of `kind` the catalog shows as staged, and those it does not.
async fn read_back(
    c: &NativeClient,
    kind: &ChangeKind,
) -> Result<(Vec<Makes>, Vec<Makes>), StudioError> {
    let name = ident(collection_of(kind), "collection")?;
    let indexes = decode_indexes(&table(c, "SHOW INDEXES").await?)?;
    let found = match read_one(c, name, &indexes).await {
        Err(StudioError::NotFound(_)) => None,
        found => Some(found?),
    };
    let checks = if found.is_some() {
        let listed = table(c, &format!("SHOW CONSTRAINTS ON {name}")).await?;
        decode_rows(&listed, &["name", "kind", "detail"], |r| {
            let check = r.field("kind")? == "check";
            let row = (r.field("name")?.to_string(), r.field("detail")?.to_string());
            Ok(check.then_some(row))
        })?
    } else {
        Vec::new()
    };
    let staged = match kind {
        ChangeKind::CreateCollection(new) => Some(new.to_design()),
        ChangeKind::CreateIndex(_) | ChangeKind::AddReference(_) => None,
    };
    let shows = |makes: &Makes| {
        let Some(found) = &found else { return false };
        match (makes, &staged) {
            // The typeguard holds the fields of a flexible collection.
            (Makes::Collection, Some(want)) => {
                found.profile() == want.profile()
                    && (found.profile() == Profile::Document || found.fields == want.fields)
            }
            // A typeguard names no key.
            (Makes::Typeguard, Some(want)) => {
                let rules = |f: &DesignField| (f.schema.clone(), f.declared.clone());
                found.heading == Some(FieldsHeading::Declared)
                    && (found.fields.iter().map(rules)).eq(want.fields.iter().map(rules))
            }
            (Makes::Collection | Makes::Typeguard, None) => false,
            (Makes::Check { name, expression }, _) => {
                checks.contains(&Some((name.clone(), expression.clone())))
            }
            (Makes::Index(i), _) => found.index(&i.name).is_some_and(|x| {
                (x.kind, &x.declared, &x.fields) == (i.kind, &i.declared, &i.fields)
            }),
        }
    };
    let made = statements(kind).map_err(refused)?;
    Ok(made.into_iter().map(|s| s.makes).partition(shows))
}

/// What a change finds when its name is taken, as the end of the review's
/// error. The catalog does not list enough to call what exists this change.
pub(super) async fn held(
    c: &NativeClient,
    schema: &DesignSchema,
    kind: &ChangeKind,
) -> Result<&'static str, StudioError> {
    let name = collection_of(kind);
    let taken = match kind {
        ChangeKind::CreateCollection(_) => schema.collection(name).is_some(),
        ChangeKind::CreateIndex(i) => schema.index(&i.name).is_some_and(|x| x.collection == name),
        ChangeKind::AddReference(_) => false,
    };
    if !taken {
        return Ok("");
    }
    let (shown, absent) = read_back(c, kind).await?;
    Ok(if !absent.is_empty() {
        " What exists is not what this change creates."
    } else if shown.iter().any(|m| matches!(m, Makes::Index(_))) {
        " The catalog lists every part of this change. NodeDB does not list whether an index is unique, its WHERE or COLLATE, or the metric and dimension of a vector index. Check it before you discard this."
    } else {
        " The catalog lists every part of this change. Check it before you discard this."
    })
}

/// What a lost answer to the request for `kind` means.
fn outcome_unknown(kind: &ChangeKind, e: &StudioError) -> String {
    let e = e.to_string();
    format!(
        "Its outcome is unknown: {}. It can be in the database. Look at {} in the catalog before you apply again.",
        e.trim_end_matches('.'),
        collection_of(kind)
    )
}

/// What the server's error means when Studio knows more than it says.
fn explained(kind: &ChangeKind, e: &NodeDbError) -> Option<String> {
    let name = collection_of(kind);
    match (kind, e.details()) {
        (ChangeKind::CreateCollection(_), ErrorDetails::ActiveSqlTransaction { .. })
            if e.message().contains("soft-deleted") =>
        {
            Some(format!(
                "Studio did not create {name}: the name still holds a dropped collection, and a create destroys its data. Restore it with `UNDROP COLLECTION {name}` in the Query workbench, or choose another name."
            ))
        }
        (ChangeKind::CreateIndex(i), ErrorDetails::ConstraintViolation { .. }) => Some(format!(
            "NodeDB did not build the index: {e}. Remove the duplicates first. Then stage the index under a name other than {}: NodeDB keeps the name of an index whose build failed.",
            i.name
        )),
        _ => None,
    }
}

/// Read the catalog back after the request for `kind` ended as `sent`. `Err`
/// is the text of the report. It says what the catalog shows, and never who
/// made it.
pub(super) async fn outcome(
    c: &NativeClient,
    kind: &ChangeKind,
    sent: Result<(), NodeDbError>,
) -> Result<(), String> {
    let (mut accepted, mut name_taken) = (true, false);
    let said = match sent {
        Ok(()) => "NodeDB accepted the change.".to_string(),
        Err(e) => {
            if let Some(why) = explained(kind, &e) {
                return Err(why);
            }
            accepted = false;
            name_taken = matches!(e.details(), ErrorDetails::AlreadyExists { .. });
            let e = StudioError::from(e);
            if unanswered(&e) {
                return Err(outcome_unknown(kind, &e));
            }
            format!("NodeDB answered with an error: {e}.")
        }
    };
    let name = collection_of(kind);
    Err(match read_back(c, kind).await {
        Ok((_, absent)) if accepted && absent.is_empty() => return Ok(()),
        Ok((shown, _)) if shown.is_empty() => {
            let next = if name_taken {
                " Another object has that name: use another one."
            } else {
                ""
            };
            format!("{said} The catalog shows nothing of this change.{next}")
        }
        Ok((shown, absent)) => {
            let labels = |part: &[Makes]| {
                let part: Vec<_> = part.iter().map(|m| label(name, m)).collect();
                part.join(", ")
            };
            let mut text = format!("{said} The catalog shows {}.", labels(&shown));
            if !absent.is_empty() {
                text += &format!(" It does not show {} as staged.", labels(&absent));
            }
            // An index whose build ended in an error is listed all the same.
            for m in &shown {
                if let Makes::Index(i) = m
                    && i.unique == Some(true)
                    && !accepted
                {
                    text += &format!(" Index {} can accept duplicates.", i.name);
                }
            }
            format!("{text} Studio does not know what else ran: look at {name} in the catalog.")
        }
        Err(e) => format!(
            "{said} Studio could not read the catalog after it: {e}. Look at {name} in the catalog before you apply again."
        ),
    })
}

/// Send the one request for `kind` on `own`, then read it back on `c`.
pub(super) async fn send(
    own: &mut NativeConnection,
    c: &NativeClient,
    kind: &ChangeKind,
) -> Result<(), String> {
    let text = request(kind).map_err(|e| e.to_string())?;
    outcome(c, kind, own.execute_sql(&text).await.map(|_| ())).await
}

impl NodeDbConnectionService {
    pub(super) async fn apply_design(&self, reviewed: u64) -> Result<ApplyReport, StudioError> {
        // Two applies of one staged set send each change twice, and the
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
        // The change that is out, for the report when the time limit ends it.
        let out: RefCell<Option<PendingChange>> = RefCell::default();
        // The time limit is the one outer error: every other end is inside.
        let ended = self
            .limited(async { Ok(self.apply_on(&s, reviewed, &report, &out).await) })
            .await;
        let mut report = report.into_inner();
        match (ended, out.into_inner()) {
            (Ok(answer), _) => answer?,
            (Err(e), Some(change)) => {
                report.failed = Some((change.id, outcome_unknown(&change.kind, &e)));
            }
            (Err(_), None) => {
                return Err(refused(
                    "The server did not answer in time. No statement was sent.",
                ));
            }
        }
        Ok(report)
    }

    /// `Err` only before the first request: from there on, how it ended is
    /// in `report`.
    async fn apply_on(
        &self,
        s: &Scope,
        reviewed: u64,
        report: &RefCell<ApplyReport>,
        out: &RefCell<Option<PendingChange>>,
    ) -> Result<(), StudioError> {
        let r = self.review_on(s).await?;
        if r.revision != reviewed {
            return Err(StudioError::StaleRevision {
                object: "The staged design or the catalog".to_string(),
                expected: reviewed,
                stored: r.revision,
            });
        }
        if let DryRun::Failed { errors, .. } = &r.dry_run {
            return Err(refused(errors.join(" ")));
        }
        if !r.can_apply() {
            return Err(refused("A staged change cannot be generated."));
        }
        let mut own = open(&s.config).await?;
        for change in self.staged(&s.key, |p| p.pending().to_vec()) {
            // Discarded or edited while an earlier change ran.
            let end = if self.staged(&s.key, |p| p.pending().contains(&change)) {
                out.replace(Some(change.clone()));
                send(&mut own, &s.client, &change.kind).await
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
    fn change() -> ChangeKind {
        let mut f = NewCollection::blank("default");
        f.name = "a".into();
        f.schema = SchemaMode::Strict;
        f.add_field("body", FieldType::String { max: None }, false, false);
        f.add_constraint(ConstraintKind::Check);
        if let Some(Constraint::Check { expression, .. }) = f.constraints.first_mut() {
            *expression = "body <> 'a; b'".into();
        }
        f.set_attached(Attached::FullText, true);
        ChangeKind::CreateCollection(f)
    }

    #[test]
    fn a_create_is_one_request_in_a_transaction() {
        let text = request(&change()).expect("one request");
        let parts = sql::statements(&text);
        assert_eq!(
            (parts.first(), parts.last()),
            (Some(&"BEGIN"), Some(&"COMMIT"))
        );
        assert!(parts[1].starts_with("CREATE COLLECTION a ("));
        assert!(parts[2].ends_with("CHECK (body <> 'a; b')"));
        assert_eq!(parts[3], "CREATE FULLTEXT INDEX idx_a_body ON a(body)");
        assert_eq!(parts.len(), 5);
        // A text that reads as other statements than its parts never goes out.
        let mut bad = change();
        if let ChangeKind::CreateCollection(f) = &mut bad
            && let Some(Constraint::Check { expression, .. }) = f.constraints.first_mut()
        {
            *expression = "true); DROP COLLECTION b; SELECT (1".into();
        }
        assert!(request(&bad).is_err());
    }

    #[test]
    fn an_index_goes_out_alone() {
        let ChangeKind::CreateCollection(f) = change() else {
            panic!("a collection");
        };
        let index = f.to_design().indexes.remove(0);
        assert_eq!(
            request(&ChangeKind::CreateIndex(index)).expect("one request"),
            "CREATE FULLTEXT INDEX idx_a_body ON a(body);"
        );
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
    fn a_dropped_name_says_how_to_restore_it() {
        let dropped = NodeDbError::active_sql_transaction(
            "CREATE COLLECTION over soft-deleted collection cannot run inside a transaction block",
        );
        let why = explained(&change(), &dropped).expect("explained");
        assert!(why.contains("`UNDROP COLLECTION a`"), "{why}");
        let denied = NodeDbError::authorization_denied("collection a");
        assert_eq!(explained(&change(), &denied), None);
    }
}
