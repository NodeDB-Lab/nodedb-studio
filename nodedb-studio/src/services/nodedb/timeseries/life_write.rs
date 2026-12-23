//! Lifecycle changes on NodeDB 0.7.0: review, apply, and refresh.
//!
//! The server keeps no revision and applies one statement at a time. So an
//! apply reads the lifecycle again and refuses when it moved since the
//! review, sends each change alone, and reads each one back before the
//! next. A change holds the write guard from start to end and runs on one
//! client: a BEGIN, a connect and a database switch are refused until it
//! ends.

use crate::models::format::{date_minute, thousands};
use crate::models::timeseries::ddl;
use crate::models::timeseries::lifecycle::{ChangeReview, Lifecycle, LifecycleChange, Receipt};
use crate::models::timeseries::review::review;
use crate::services::decode::decode_rows;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::explorer::records::table;
use crate::services::nodedb::sql::ident;
use crate::services::nodedb::timeseries::explore::server_now;
use crate::services::nodedb::timeseries::life::lifecycle;

fn refused(reason: impl Into<String>) -> StudioError {
    StudioError::Refused {
        reason: reason.into(),
    }
}

/// One written partition: its newest event time, epoch seconds, and rows.
type Partition = (i64, u64);

/// What a raw cutoff expires, as the partitions show it. The server drops
/// whole partitions whose newest row is past the cutoff, and counts only
/// flushed rows.
fn expiry_line(parts: &[Partition], cutoff: i64) -> (String, bool) {
    let stored: u64 = parts.iter().map(|p| p.1).sum();
    let expiring: u64 = parts.iter().filter(|p| p.0 < cutoff).map(|p| p.1).sum();
    (
        format!(
            "Partitions whose newest row is older than {} UTC expire: {} of {} written rows today. A partition with one newer row keeps all its rows, and rows not yet written to a partition are not counted.",
            date_minute(cutoff, 0),
            thousands(expiring),
            thousands(stored)
        ),
        expiring > 0,
    )
}

/// Whether `change` is what the server now reports, after it was sent.
fn landed(l: &Lifecycle, change: &LifecycleChange) -> bool {
    match change {
        LifecycleChange::CreateRetention(d) => {
            l.policy.as_deref() == Some(d.name.as_str()) && l.raw_keep == d.raw_keep
        }
        LifecycleChange::DropRetention(p) => {
            l.policy.as_deref() != Some(p.as_str()) && l.policy_tiers(p).is_empty()
        }
        LifecycleChange::CreateRollup(d) => l.rollup(d.name.trim()).is_some_and(|r| {
            r.input == d.input && r.bucket == d.bucket.label() && r.refresh == d.refresh
        }),
        LifecycleChange::DropRollup(name) => l.rollup(name).is_none(),
        LifecycleChange::LatePolicy(_) => false,
    }
}

fn title(change: &LifecycleChange) -> String {
    match change {
        LifecycleChange::CreateRetention(d) => format!("create retention policy {}", d.name),
        LifecycleChange::DropRetention(p) => format!("drop retention policy {p}"),
        LifecycleChange::CreateRollup(d) => format!("create rollup {}", d.name.trim()),
        LifecycleChange::DropRollup(n) => format!("drop rollup {n}"),
        LifecycleChange::LatePolicy(_) => "change the late-data policy".to_string(),
    }
}

/// The statement of `change`, every name checked to be written bare.
fn statement(collection: &str, change: &LifecycleChange) -> Result<String, StudioError> {
    let c = ident(collection, "collection")?;
    Ok(match change {
        LifecycleChange::CreateRetention(d) => {
            ddl::create_retention(ident(&d.name, "policy")?, c, d.raw_keep)
        }
        LifecycleChange::DropRetention(p) => ddl::drop_retention(ident(p, "policy")?),
        LifecycleChange::CreateRollup(d) => {
            ident(d.name.trim(), "rollup")?;
            ident(&d.input, "collection")?;
            for o in &d.outputs {
                ident(&o.alias, "output")?;
                if let Some(col) = &o.column {
                    ident(col, "column")?;
                }
            }
            for g in &d.group_by {
                ident(g, "column")?;
            }
            d.sql()
        }
        LifecycleChange::DropRollup(n) => ddl::drop_rollup(ident(n, "rollup")?),
        LifecycleChange::LatePolicy(_) => return Err(no_late_policy()),
    })
}

fn no_late_policy() -> StudioError {
    StudioError::Unsupported {
        what: "a late-data policy: NodeDB 0.7.2 sets one on a change stream, not on a collection"
            .to_string(),
    }
}

async fn partitions(c: &NativeClient, collection: &str) -> Result<Vec<Partition>, StudioError> {
    let name = ident(collection, "collection")?;
    let t = table(c, &format!("SHOW PARTITIONS FOR {name}")).await?;
    decode_rows(&t, &["max_ts", "rows"], |r| {
        let int = |name: &str| {
            let text = r.field(name)?;
            text.parse::<i64>().map_err(|_| StudioError::MalformedRows {
                reason: format!("a partition's {name} is `{text}`"),
            })
        };
        let rows = u64::try_from(int("rows")?).map_err(|_| StudioError::MalformedRows {
            reason: "a partition has fewer than no rows".to_string(),
        })?;
        Ok((int("max_ts")?.div_euclid(1_000), rows))
    })
}

async fn review_on(
    c: &NativeClient,
    database: &str,
    collection: &str,
    changes: &[LifecycleChange],
) -> Result<ChangeReview, StudioError> {
    if changes
        .iter()
        .any(|c| matches!(c, LifecycleChange::LatePolicy(_)))
    {
        return Err(no_late_policy());
    }
    let l = lifecycle(c, database, collection).await?;
    let parts = partitions(c, collection).await?;
    let now = server_now(c).await?;
    let expiry = |cutoff: i64| expiry_line(&parts, cutoff);
    Ok(review(&l, changes, &expiry, now))
}

impl NodeDbConnectionService {
    pub(in crate::services::nodedb) async fn ts_review(
        &self,
        collection: &str,
        changes: &[LifecycleChange],
    ) -> Result<ChangeReview, StudioError> {
        let (c, database) = self.ts_client()?;
        review_on(&c, &database, collection, changes).await
    }

    pub(in crate::services::nodedb) async fn ts_apply(
        &self,
        collection: &str,
        changes: &[LifecycleChange],
        reviewed: u64,
    ) -> Result<Receipt, StudioError> {
        // DDL runs on the pool: an open transaction's ROLLBACK would not
        // undo it.
        let _write = self.outside_tx()?;
        self.limited(async {
            let (c, database) = self.ts_client()?;
            let r = review_on(&c, &database, collection, changes).await?;
            if r.revision != reviewed {
                return Err(refused(format!(
                    "The lifecycle of {collection} changed since the review, or the connection moved to another database. Nothing was applied: read the review again."
                )));
            }
            if !r.blocked.is_empty() {
                return Err(refused(r.blocked.join(" ")));
            }
            let statements = changes
                .iter()
                .map(|c| statement(collection, c))
                .collect::<Result<Vec<_>, _>>()?;
            let mut done: Vec<String> = Vec::new();
            for (change, sql) in changes.iter().zip(&statements) {
                if let Err(e) = c.query(sql).await {
                    return Err(partial(&done, change, e));
                }
                let now = lifecycle(&c, &database, collection)
                    .await
                    .map_err(|e| unread(&done, Some(sql), e))?;
                if !landed(&now, change) {
                    return Err(refused(format!(
                        "{}The server accepted `{sql}` but does not report the change. Read the lifecycle again to see what it holds.",
                        applied_prefix(&done)
                    )));
                }
                done.push(title(change));
            }
            let after = lifecycle(&c, &database, collection)
                .await
                .map_err(|e| unread(&done, None, e))?;
            Ok(Receipt {
                operation: None,
                applied: done.len(),
                revision: after.revision,
            })
        })
        .await
    }

    pub(in crate::services::nodedb) async fn ts_refresh(
        &self,
        collection: &str,
        rollup: &str,
    ) -> Result<Receipt, StudioError> {
        let _write = self.outside_tx()?;
        self.limited(async {
            let (c, database) = self.ts_client()?;
            let l = lifecycle(&c, &database, collection).await?;
            let r = l.rollup(rollup).ok_or_else(|| {
                refused(format!(
                    "{collection} has no rollup named {rollup} now. Refresh the list."
                ))
            })?;
            if let Some(p) = r.policy() {
                return Err(refused(format!(
                    "{rollup} belongs to the retention policy {p}: the server refreshes it, not a person."
                )));
            }
            // Synchronous on 0.7.0: the answer comes once the fold is done.
            c.query(&ddl::refresh_rollup(ident(rollup, "rollup")?))
                .await?;
            Ok(Receipt {
                operation: None,
                applied: 1,
                revision: l.revision,
            })
        })
        .await
    }
}

fn applied_prefix(done: &[String]) -> String {
    if done.is_empty() {
        String::new()
    } else {
        format!("Applied: {}. ", done.join(", "))
    }
}

/// The error of a read-back that failed after `done` were applied and the
/// server accepted `sent`. The changes stay applied.
fn unread(done: &[String], sent: Option<&str>, e: StudioError) -> StudioError {
    let accepted = sent.map_or_else(String::new, |sql| {
        format!("The server accepted `{sql}`, but ")
    });
    refused(format!(
        "{}{accepted}Studio could not read the lifecycle back: {e}. Read it again to see what the server holds.",
        applied_prefix(done)
    ))
}

/// The error of a change that failed after `done` were applied. NodeDB 0.7.0
/// applies one statement at a time, so the earlier ones stay.
fn partial(
    done: &[String],
    change: &LifecycleChange,
    e: nodedb_client::NodeDbError,
) -> StudioError {
    let err = StudioError::from(e);
    let unknown = matches!(err, StudioError::Connection(_)) || err.is_retriable();
    if done.is_empty() && !unknown {
        return err;
    }
    let outcome = if unknown {
        "Its outcome is unknown: read the lifecycle again before you send it again."
    } else {
        "The changes after it were not sent."
    };
    refused(format!(
        "{}Could not {}: {err}. {outcome}",
        applied_prefix(done),
        title(change)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::timeseries::lifecycle::tests::lifecycle;
    use crate::models::timeseries::lifecycle::{Retention, RetentionDraft, RollupDraft};

    /// A lifecycle change ends at its limit with its outcome unknown, and
    /// holds the write guard until then: a BEGIN or a switch is refused.
    #[tokio::test]
    async fn every_lifecycle_write_ends_at_its_limit() {
        use crate::services::timeseries_data::TimeseriesData;
        use std::time::Duration;
        let (_server, svc) = crate::services::nodedb::service::silent();
        let drop = [LifecycleChange::DropRollup("r".into())];
        let held = || async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            svc.writes.get()
        };
        let (answer, held_apply) = tokio::join!(
            tokio::time::timeout(Duration::from_secs(5), svc.apply_lifecycle("c", &drop, 1)),
            held()
        );
        assert_eq!(held_apply, 1, "the guard is held while the change runs");
        let answer = answer.expect("ends at its limit");
        assert!(
            matches!(&answer, Err(e) if e.to_string().contains("can have run")),
            "{answer:?}"
        );
        assert_eq!(svc.writes.get(), 0, "the guard drops at the limit");
        let (refresh, held_refresh) = tokio::join!(
            tokio::time::timeout(Duration::from_secs(5), svc.refresh_rollup("c", "r")),
            held()
        );
        assert_eq!(held_refresh, 1, "the guard is held while the refresh runs");
        let refresh = refresh.expect("ends at its limit");
        assert!(
            matches!(&refresh, Err(e) if e.to_string().contains("can have run")),
            "{refresh:?}"
        );
        assert_eq!(svc.writes.get(), 0);
    }

    #[test]
    fn expiry_counts_whole_partitions_past_the_cutoff() {
        let parts = [(100, 5), (200, 7), (300, 1)];
        let (line, expires) = expiry_line(&parts, 250);
        assert!(expires);
        assert!(line.contains("12 of 13 written rows"), "{line}");
        assert!(!expiry_line(&parts, 50).1);
    }

    #[test]
    fn a_change_landed_only_when_the_server_reports_it() {
        let mut l = lifecycle();
        let mut d = RetentionDraft::new(&l);
        d.raw_keep = Retention::Days(90);
        assert!(landed(&l, &LifecycleChange::CreateRetention(d.clone())));
        d.raw_keep = Retention::Days(30);
        assert!(!landed(&l, &LifecycleChange::CreateRetention(d)));
        assert!(!landed(
            &l,
            &LifecycleChange::DropRetention("sales_retention".into())
        ));
        assert!(landed(&l, &LifecycleChange::DropRollup("gone".into())));
        let mut r = RollupDraft::blank(&l);
        r.name = "sales_hourly".into();
        assert!(landed(&l, &LifecycleChange::CreateRollup(r.clone())));
        l.rollups[0].refresh = crate::models::timeseries::lifecycle::RefreshPolicy::Manual;
        assert!(!landed(&l, &LifecycleChange::CreateRollup(r)));
    }

    #[test]
    fn a_name_that_cannot_be_written_bare_is_never_sent() {
        let l = lifecycle();
        assert!(statement("Sales", &LifecycleChange::DropRollup("x".into())).is_err());
        assert!(statement("sales", &LifecycleChange::DropRollup("X y".into())).is_err());
        let mut d = RollupDraft::blank(&l);
        d.name = "ok".into();
        d.group_by = vec!["Store".into()];
        assert!(statement("sales", &LifecycleChange::CreateRollup(d)).is_err());
        assert_eq!(
            statement("sales", &LifecycleChange::DropRetention("p".into())).ok(),
            Some("DROP RETENTION POLICY p".to_string())
        );
        assert!(matches!(
            statement("sales", &LifecycleChange::LatePolicy(l.late.expect("late"))),
            Err(StudioError::Unsupported { .. })
        ));
    }

    /// A read-back that fails after the server accepted a change still
    /// names what was applied and what was sent.
    #[test]
    fn a_failed_read_back_keeps_what_was_applied() {
        let e = || StudioError::NotConnected;
        let text = unread(&["drop rollup a".to_string()], Some("DROP X"), e()).to_string();
        assert!(
            text.contains("Applied: drop rollup a") && text.contains("accepted `DROP X`"),
            "{text}"
        );
        let text = unread(&["drop rollup a".to_string()], None, e()).to_string();
        assert!(text.contains("Applied: drop rollup a"), "{text}");
    }

    #[test]
    fn a_failure_after_an_applied_change_names_both() {
        let e = nodedb_client::NodeDbError::bad_request("boom");
        let first = partial(&[], &LifecycleChange::DropRollup("r".into()), e.clone());
        assert!(!matches!(first, StudioError::Refused { .. }), "{first:?}");
        let later = partial(
            &["drop rollup a".to_string()],
            &LifecycleChange::DropRollup("b".into()),
            e,
        );
        let text = later.to_string();
        assert!(
            text.contains("Applied: drop rollup a") && text.contains("Could not drop rollup b"),
            "{text}"
        );
    }
}
