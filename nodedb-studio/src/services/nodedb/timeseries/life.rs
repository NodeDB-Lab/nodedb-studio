//! A collection's lifecycle as NodeDB 0.7.0 reports it: its retention
//! policy, its rollups and its partition length.
//!
//! Studio offers every change to every role and shows the server's refusal.
//! Under the default `ddl_authorization = open` any role may create a rollup,
//! and the server does not report a rollup's owner, so a role check here
//! would hide changes the server allows.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::models::collection::Profile;
use crate::models::timeseries::lifecycle::{Lifecycle, RefreshPolicy, Retention, RollupDef};
use crate::services::decode::{Table, decode_rows};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::explorer::records::table;
use crate::services::nodedb::sql::ident;
use crate::services::nodedb::timeseries::explore::schema;

const DAY_MS: u64 = 86_400_000;
const YEAR_MS: u64 = 365 * DAY_MS;

fn malformed(reason: String) -> StudioError {
    StudioError::MalformedRows { reason }
}

/// A length in milliseconds as the server prints one: `1y`, `7d`, `1h`.
pub(in crate::services::nodedb) fn duration_text(ms: u64) -> String {
    const UNITS: [(u64, &str); 5] = [
        (YEAR_MS, "y"),
        (DAY_MS, "d"),
        (3_600_000, "h"),
        (60_000, "m"),
        (1_000, "s"),
    ];
    if ms == 0 {
        return "0".to_string();
    }
    UNITS
        .iter()
        .find(|(unit, _)| ms.is_multiple_of(*unit))
        .map_or_else(
            || format!("{ms}ms"),
            |(unit, s)| format!("{}{s}", ms / unit),
        )
}

/// A retention the server printed (`400d`, `2y`, `forever`). A server year
/// is 365 days. A length that is not whole days has no Studio form.
pub(in crate::services::nodedb) fn retention_of(text: &str) -> Result<Retention, StudioError> {
    if text == "forever" {
        return Ok(Retention::Forever);
    }
    let days = |n: &str, per: u32| {
        n.parse::<u32>()
            .ok()
            .and_then(|n| n.checked_mul(per))
            .filter(|n| *n > 0)
    };
    let parsed = match text.strip_suffix('y') {
        Some(n) => days(n, 365),
        None => text.strip_suffix('d').and_then(|n| days(n, 1)),
    };
    parsed.map(Retention::Days).ok_or_else(|| StudioError::Unsupported {
        what: format!(
            "a retention of `{text}`: Studio shows retention in whole days, and the server reports this one otherwise"
        ),
    })
}

/// A refresh policy as `SHOW CONTINUOUS AGGREGATES` prints it: the
/// server's own debug text of `RefreshPolicy`.
pub(in crate::services::nodedb) fn refresh_of(text: &str) -> Result<RefreshPolicy, StudioError> {
    match text {
        "OnFlush" => Ok(RefreshPolicy::OnFlush),
        "OnSeal" => Ok(RefreshPolicy::OnSeal),
        "Manual" => Ok(RefreshPolicy::Manual),
        other => other
            .strip_prefix("Periodic(")
            .and_then(|r| r.strip_suffix(')'))
            .and_then(|ms| ms.parse::<u64>().ok())
            .map(|ms| RefreshPolicy::Interval(duration_text(ms)))
            .ok_or_else(|| {
                malformed(format!(
                    "a rollup refreshes `{other}`, a policy Studio does not know"
                ))
            }),
    }
}

/// One `SHOW RETENTION POLICY ON` row.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(in crate::services::nodedb) struct PolicyRow {
    pub name: String,
    pub enabled: bool,
    pub tiers: String,
}

impl PolicyRow {
    /// Each tier's resolution and retention, raw first: `RAW (400d) → 1h
    /// (2y)`. An archive target follows its tier as ` → s3://...`.
    fn tiers(&self) -> Result<Vec<(String, Retention)>, StudioError> {
        self.tiers
            .split(" → ")
            .filter(|part| part.contains(" ("))
            .map(|part| {
                let (res, rest) = part.split_once(" (").ok_or_else(|| self.bad())?;
                let keep = rest.strip_suffix(')').ok_or_else(|| self.bad())?;
                Ok((res.to_string(), retention_of(keep)?))
            })
            .collect()
    }

    fn bad(&self) -> StudioError {
        malformed(format!(
            "retention policy {} has tiers `{}`, a form Studio does not read",
            self.name, self.tiers
        ))
    }

    /// The raw tier's retention.
    pub(in crate::services::nodedb) fn raw_keep(&self) -> Result<Retention, StudioError> {
        match self.tiers()?.first() {
            Some((res, keep)) if res == "RAW" => Ok(*keep),
            _ => Err(self.bad()),
        }
    }

    /// The retention of tier `n` (1 is the first after raw).
    fn tier_keep(&self, n: usize) -> Result<Option<Retention>, StudioError> {
        Ok(self.tiers()?.get(n).map(|(_, keep)| *keep))
    }
}

/// One `SHOW CONTINUOUS AGGREGATES` row.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(in crate::services::nodedb) struct RollupRow {
    pub name: String,
    pub source: String,
    pub bucket: String,
    pub refresh: String,
}

pub(in crate::services::nodedb) fn decode_policies(
    t: &Table,
) -> Result<Vec<PolicyRow>, StudioError> {
    decode_rows(t, &["policy_name", "collection", "enabled", "tiers"], |r| {
        let name = r.field("policy_name")?.to_string();
        // The server prints a Rust bool.
        let enabled = match r.field("enabled")? {
            "true" => true,
            "false" => false,
            other => {
                return Err(malformed(format!(
                    "retention policy {name} is enabled `{other}`, neither true nor false"
                )));
            }
        };
        Ok(PolicyRow {
            name,
            enabled,
            tiers: r.field("tiers")?.to_string(),
        })
    })
}

pub(in crate::services::nodedb) fn decode_rollups(
    t: &Table,
) -> Result<Vec<RollupRow>, StudioError> {
    decode_rows(
        t,
        &["name", "source", "bucket_interval", "refresh_policy"],
        |r| {
            Ok(RollupRow {
                name: r.field("name")?.to_string(),
                source: r.field("source")?.to_string(),
                bucket: r.field("bucket_interval")?.to_string(),
                refresh: r.field("refresh_policy")?.to_string(),
            })
        },
    )
}

/// The rollups that read `collection`, directly or through another rollup
/// (a retention policy chains its tiers), sorted by name.
pub(in crate::services::nodedb) fn rollups_of(
    collection: &str,
    all: &[RollupRow],
) -> Vec<RollupRow> {
    let mut out: Vec<RollupRow> = Vec::new();
    let mut frontier = vec![collection.to_string()];
    while let Some(input) = frontier.pop() {
        for r in all.iter().filter(|r| r.source == input) {
            if !out.iter().any(|o| o.name == r.name) {
                out.push(r.clone());
                frontier.push(r.name.clone());
            }
        }
    }
    out.sort();
    out
}

/// What the lifecycle was read from. Studio's own token, never shown: it
/// changes when the database, the policy, the rollups, or the columns do.
pub(in crate::services::nodedb) struct Read<'a> {
    pub database: &'a str,
    pub collection: &'a str,
    pub policy: Option<&'a PolicyRow>,
    pub rollups: &'a [RollupRow],
    pub numeric: &'a [String],
    pub text: &'a [String],
}

impl Read<'_> {
    pub(in crate::services::nodedb) fn fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        (
            self.database,
            self.collection,
            self.policy,
            self.rollups,
            self.numeric,
            self.text,
        )
            .hash(&mut h);
        h.finish()
    }
}

async fn policy_of(c: &NativeClient, collection: &str) -> Result<Option<PolicyRow>, StudioError> {
    let name = ident(collection, "collection")?;
    let rows = decode_policies(&table(c, &format!("SHOW RETENTION POLICY ON {name}")).await?)?;
    Ok(rows.into_iter().next())
}

async fn rollup_rows(c: &NativeClient, collection: &str) -> Result<Vec<RollupRow>, StudioError> {
    let all = decode_rollups(&table(c, "SHOW CONTINUOUS AGGREGATES").await?)?;
    Ok(rollups_of(collection, &all))
}

/// A partition length from its milliseconds. The server prints 0 for every
/// interval that is not a fixed length: month, year, unbounded and auto.
fn partition_length(ms: u64) -> String {
    if ms == 0 {
        "Not a fixed length".to_string()
    } else {
        duration_text(ms)
    }
}

/// The partition length of `collection`'s first written partition. NodeDB
/// 0.7.0 lists no partition until rows are flushed to one.
async fn partition_of(c: &NativeClient, collection: &str) -> Result<Option<String>, StudioError> {
    let name = ident(collection, "collection")?;
    let t = table(c, &format!("SHOW PARTITIONS FOR {name}")).await?;
    let lengths = decode_rows(&t, &["interval_ms"], |r| {
        let text = r.field("interval_ms")?;
        text.parse::<u64>()
            .map_err(|_| malformed(format!("a partition is `{text}` ms long")))
    })?;
    Ok(lengths.first().map(|ms| partition_length(*ms)))
}

/// The lifecycle of `collection` in `database`, the database `c` reads.
pub(in crate::services::nodedb) async fn lifecycle(
    c: &NativeClient,
    database: &str,
    collection: &str,
) -> Result<Lifecycle, StudioError> {
    let schema = schema(c, collection).await?;
    if schema.profile() != Profile::Timeseries {
        return Err(StudioError::Unsupported {
            what: format!(
                "a lifecycle of {collection}: only a timeseries collection has retention and rollups"
            ),
        });
    }
    let policy = policy_of(c, collection).await?;
    let rows = rollup_rows(c, collection).await?;
    let partition = partition_of(c, collection).await?;
    let numeric = schema.names_of(true);
    let text = schema.names_of(false);
    let revision = Read {
        database,
        collection,
        policy: policy.as_ref(),
        rollups: &rows,
        numeric: &numeric,
        text: &text,
    }
    .fingerprint();
    let mut rollups = Vec::with_capacity(rows.len());
    for r in &rows {
        let mut def = RollupDef {
            name: r.name.clone(),
            input: r.source.clone(),
            bucket: r.bucket.clone(),
            outputs: None,
            group_by: None,
            refresh: refresh_of(&r.refresh)?,
            keep: None,
        };
        // A policy's tier reports its retention in the policy's tiers.
        if let (Some(p), Some(n)) = (&policy, tier_number(&def)) {
            def.keep = p.tier_keep(n)?;
        }
        rollups.push(def);
    }
    let time = schema.time_fields();
    let time_field = time
        .iter()
        .find(|t| t.time_key)
        .or(time.first())
        .map(|t| t.name.clone())
        .ok_or_else(|| StudioError::Unsupported {
            what: format!("a lifecycle of {collection}: it has no timestamp column"),
        })?;
    Ok(Lifecycle {
        collection: collection.to_string(),
        time_field,
        partition,
        raw_keep: match &policy {
            Some(p) => p.raw_keep()?,
            None => Retention::Forever,
        },
        policy_disabled: policy.as_ref().is_some_and(|p| !p.enabled),
        policy: policy.map(|p| p.name),
        archive: None,
        rollups,
        late: None,
        numeric_fields: numeric,
        group_fields: text,
        revision,
    })
}

impl NodeDbConnectionService {
    /// The session's client and its database, resolved once: every step of
    /// one operation runs on them, whatever happens to the session meanwhile.
    pub(in crate::services::nodedb) fn ts_client(
        &self,
    ) -> Result<(Rc<NativeClient>, String), StudioError> {
        let database = self
            .session
            .borrow()
            .as_ref()
            .map(|s| s.database.clone())
            .ok_or(StudioError::NotConnected)?;
        Ok((self.client(Some(&database))?, database))
    }

    pub(in crate::services::nodedb) async fn ts_lifecycle(
        &self,
        collection: &str,
    ) -> Result<Lifecycle, StudioError> {
        let (c, database) = self.ts_client()?;
        lifecycle(&c, &database, collection).await
    }
}

/// The tier number of a policy's rollup `_policy_<p>_tier<n>`.
fn tier_number(r: &RollupDef) -> Option<usize> {
    r.policy()?;
    r.name.rsplit_once("_tier")?.1.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(cols: &[&str], rows: &[&[&str]]) -> Table {
        Table {
            columns: cols.iter().map(|s| s.to_string()).collect(),
            rows: rows
                .iter()
                .map(|r| r.iter().map(|s| s.to_string()).collect())
                .collect(),
        }
    }

    const POLICY_COLS: &[&str] = &[
        "policy_name",
        "collection",
        "enabled",
        "auto_tier",
        "tier_count",
        "tiers",
        "eval_interval",
        "owner",
        "created_at",
    ];
    const CA_COLS: &[&str] = &[
        "name",
        "source",
        "bucket_interval",
        "refresh_policy",
        "watermark_ts",
        "rows_aggregated",
        "materialized_buckets",
        "stale",
    ];

    #[test]
    fn durations_print_as_the_server_prints_them() {
        for (ms, text) in [
            (YEAR_MS, "1y"),
            (730 * DAY_MS, "2y"),
            (400 * DAY_MS, "400d"),
            (86_400_000, "1d"),
            (3_600_000, "1h"),
            (300_000, "5m"),
            (60_000, "1m"),
            (1_500, "1500ms"),
            (0, "0"),
        ] {
            assert_eq!(duration_text(ms), text, "{ms}");
        }
    }

    /// `SHOW PARTITIONS FOR` prints 0 ms for a month, a year, an unbounded
    /// and an auto interval alike (`as_millis().unwrap_or(0)`).
    #[test]
    fn a_partition_of_no_fixed_length_says_so() {
        assert_eq!(partition_length(0), "Not a fixed length");
        assert_eq!(partition_length(86_400_000), "1d");
    }

    /// A server year is 365 days. A length below whole days has no form.
    #[test]
    fn a_retention_reads_in_days() {
        assert_eq!(retention_of("400d").ok(), Some(Retention::Days(400)));
        assert_eq!(retention_of("10y").ok(), Some(Retention::Days(3_650)));
        assert_eq!(retention_of("forever").ok(), Some(Retention::Forever));
        for bad in ["36h", "90m", "0d", "d", "1w", "banana"] {
            assert!(retention_of(bad).is_err(), "{bad}");
        }
    }

    /// Every policy `RefreshPolicy`'s `Debug` prints on 0.7.0
    /// (`nodedb-types/src/timeseries/continuous_agg.rs`).
    #[test]
    fn every_refresh_policy_the_server_prints_reads() {
        assert_eq!(refresh_of("OnFlush").ok(), Some(RefreshPolicy::OnFlush));
        assert_eq!(refresh_of("OnSeal").ok(), Some(RefreshPolicy::OnSeal));
        assert_eq!(refresh_of("Manual").ok(), Some(RefreshPolicy::Manual));
        assert_eq!(
            refresh_of("Periodic(300000)").ok(),
            Some(RefreshPolicy::Interval("5m".into()))
        );
        for bad in ["Periodic(x)", "OnCommit", "", "periodic(1)"] {
            assert!(refresh_of(bad).is_err(), "{bad}");
        }
    }

    /// The rows `SHOW RETENTION POLICY ON` gave live.
    #[test]
    fn a_policy_reads_its_raw_and_tier_retention() {
        let t = table(
            POLICY_COLS,
            &[&[
                "p1",
                "c1",
                "true",
                "false",
                "2",
                "RAW (forever) → 1h (2y)",
                "1h",
                "nodedb",
                "1795279353",
            ]],
        );
        let p = &decode_policies(&t).expect("decodes")[0];
        assert_eq!(p.raw_keep().ok(), Some(Retention::Forever));
        assert_eq!(p.tier_keep(1).ok(), Some(Some(Retention::Days(730))));
        assert_eq!(p.tier_keep(2).ok(), Some(None));
        let archived = PolicyRow {
            tiers: "RAW (7d) → s3://bucket/x".into(),
            ..p.clone()
        };
        assert_eq!(archived.raw_keep().ok(), Some(Retention::Days(7)));
        let odd = PolicyRow {
            tiers: "1h (2y)".into(),
            ..p.clone()
        };
        assert!(odd.raw_keep().is_err());
    }

    /// `SHOW RETENTION POLICY ON` prints `enabled` as `true` or `false`
    /// (`policy.enabled.to_string()`). Any other text is an error.
    #[test]
    fn a_policy_reads_whether_it_is_enabled() {
        let row = |enabled: &str| {
            table(
                POLICY_COLS,
                &[&[
                    "p1",
                    "c1",
                    enabled,
                    "false",
                    "1",
                    "RAW (90d)",
                    "1h",
                    "nodedb",
                    "1795279353",
                ]],
            )
        };
        assert!(decode_policies(&row("true")).expect("decodes")[0].enabled);
        assert!(!decode_policies(&row("false")).expect("decodes")[0].enabled);
        for bad in ["t", "", "TRUE", "yes"] {
            assert!(decode_policies(&row(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_settings_fallback_is_an_error_not_an_empty_list() {
        let t = table(&["setting"], &[&[""]]);
        assert!(decode_policies(&t).is_err());
        assert!(decode_rollups(&t).is_err());
    }

    #[test]
    fn rollups_follow_the_chain_from_the_collection() {
        let row = |name: &str, source: &str| RollupRow {
            name: name.into(),
            source: source.into(),
            bucket: "1h".into(),
            refresh: "OnFlush".into(),
        };
        let all = [
            row("_policy_p_tier2", "_policy_p_tier1"),
            row("_policy_p_tier1", "c1"),
            row("other", "c2"),
            row("hourly", "c1"),
        ];
        let names: Vec<String> = rollups_of("c1", &all).into_iter().map(|r| r.name).collect();
        assert_eq!(names, ["_policy_p_tier1", "_policy_p_tier2", "hourly"]);
        let t = table(
            CA_COLS,
            &[&[
                "ca1",
                "c1",
                "15m",
                "Periodic(300000)",
                "-9223372036854775808",
                "0",
                "0",
                "false",
            ]],
        );
        assert_eq!(decode_rollups(&t).expect("decodes")[0].bucket, "15m");
    }

    #[test]
    fn the_token_moves_with_the_database_and_the_catalog() {
        let rollups = [RollupRow {
            name: "r".into(),
            source: "c".into(),
            bucket: "1h".into(),
            refresh: "Manual".into(),
        }];
        let read = |database| Read {
            database,
            collection: "c",
            policy: None,
            rollups: &rollups,
            numeric: &[],
            text: &[],
        };
        assert_eq!(read("a").fingerprint(), read("a").fingerprint());
        assert_ne!(read("a").fingerprint(), read("b").fingerprint());
        let none = Read {
            rollups: &[],
            ..read("a")
        };
        assert_ne!(none.fingerprint(), read("a").fingerprint());
    }
}
