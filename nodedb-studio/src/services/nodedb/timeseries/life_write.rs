//! Lifecycle changes on NodeDB 0.6.2: review, apply, and refresh.
//!
//! The server keeps no revision, applies one statement at a time, and
//! accepts some statements it does not carry out. So an apply reads the
//! lifecycle again and refuses when it moved since the review, sends each
//! change alone, and reads each one back before the next.

use crate::models::format::{date_minute, thousands};
use crate::models::timeseries::ddl;
use crate::models::timeseries::lifecycle::{ChangeReview, Lifecycle, LifecycleChange, Receipt};
use crate::models::timeseries::review::review;
use crate::services::decode::decode_rows;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::timeseries::chart::bare;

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
    let c = bare(collection, "collection")?;
    Ok(match change {
        LifecycleChange::CreateRetention(d) => {
            ddl::create_retention(bare(&d.name, "policy")?, c, d.raw_keep)
        }
        LifecycleChange::DropRetention(p) => ddl::drop_retention(bare(p, "policy")?),
        LifecycleChange::CreateRollup(d) => {
            bare(d.name.trim(), "rollup")?;
            bare(&d.input, "collection")?;
            for o in &d.outputs {
                bare(&o.alias, "output")?;
                if let Some(col) = &o.column {
                    bare(col, "column")?;
                }
            }
            for g in &d.group_by {
                bare(g, "column")?;
            }
            d.sql()
        }
        LifecycleChange::DropRollup(n) => ddl::drop_rollup(bare(n, "rollup")?),
        LifecycleChange::LatePolicy(_) => return Err(no_late_policy()),
    })
}

fn no_late_policy() -> StudioError {
    StudioError::Unsupported {
        what: "a late-data policy: NodeDB 0.6.2 has no statement for one".to_string(),
    }
}

impl NodeDbConnectionService {
    async fn ts_partitions(&self, collection: &str) -> Result<Vec<Partition>, StudioError> {
        let c = bare(collection, "collection")?;
        let t = self.table(&format!("SHOW PARTITIONS FOR {c}")).await?;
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

    pub(in crate::services::nodedb) async fn ts_review(
        &self,
        collection: &str,
        changes: &[LifecycleChange],
    ) -> Result<ChangeReview, StudioError> {
        if changes
            .iter()
            .any(|c| matches!(c, LifecycleChange::LatePolicy(_)))
        {
            return Err(no_late_policy());
        }
        let l = self.ts_lifecycle(collection).await?;
        let parts = self.ts_partitions(collection).await?;
        let now = self.server_now().await?;
        let expiry = |cutoff: i64| expiry_line(&parts, cutoff);
        Ok(review(&l, changes, &expiry, now))
    }

    pub(in crate::services::nodedb) async fn ts_apply(
        &self,
        collection: &str,
        changes: &[LifecycleChange],
        reviewed: u64,
    ) -> Result<Receipt, StudioError> {
        let r = self.ts_review(collection, changes).await?;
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
            let client = self.client(None)?;
            // Checked right before the send: DDL runs on the pool and would
            // escape an open transaction's rollback.
            self.outside_tx()?;
            if let Err(e) = client.query(sql).await {
                return Err(partial(&done, change, e));
            }
            let now = self.ts_lifecycle(collection).await?;
            if !landed(&now, change) {
                return Err(refused(format!(
                    "{}The server accepted `{sql}` but does not report the change. Read the lifecycle again to see what it holds.",
                    applied_prefix(&done)
                )));
            }
            done.push(title(change));
        }
        let after = self.ts_lifecycle(collection).await?;
        Ok(Receipt {
            operation: None,
            applied: done.len(),
            revision: after.revision,
        })
    }

    pub(in crate::services::nodedb) async fn ts_refresh(
        &self,
        collection: &str,
        rollup: &str,
    ) -> Result<Receipt, StudioError> {
        let l = self.ts_lifecycle(collection).await?;
        let r = l.rollup(rollup).ok_or_else(|| {
            refused(format!(
                "{collection} has no rollup named {rollup} now. Refresh the list."
            ))
        })?;
        if let Some(why) = l.rollup_access.why_not() {
            return Err(refused(why));
        }
        if let Some(p) = r.policy() {
            return Err(refused(format!(
                "{rollup} belongs to the retention policy {p}: the server refreshes it, not a person."
            )));
        }
        let sql = ddl::refresh_rollup(bare(rollup, "rollup")?);
        let client = self.client(None)?;
        self.outside_tx()?;
        client.query(&sql).await?;
        Ok(Receipt {
            operation: None,
            applied: 1,
            revision: l.revision,
        })
    }
}

fn applied_prefix(done: &[String]) -> String {
    if done.is_empty() {
        String::new()
    } else {
        format!("Applied: {}. ", done.join(", "))
    }
}

/// The error of a change that failed after `done` were applied. NodeDB 0.6.2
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
