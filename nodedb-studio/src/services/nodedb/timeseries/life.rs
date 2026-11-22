//! A collection's lifecycle as NodeDB 0.6.2 reports it: its retention
//! policy, its rollups, its partition length, and what the session may
//! change.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use crate::models::collection::Profile;
use crate::models::timeseries::lifecycle::{
    Lifecycle, Manage, RefreshPolicy, Retention, RollupDef,
};
use crate::services::decode::{Table, decode_rows};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::timeseries::chart::bare;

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
    pub enabled: String,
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
        Ok(PolicyRow {
            name: r.field("policy_name")?.to_string(),
            enabled: r.field("enabled")?.to_string(),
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

/// What the session may change, from its `SHOW SESSION` row. A superuser
/// or a `tenant_admin` changes anything. NodeDB 0.6.2 reports no owner of a
/// rollup, and only its owner or a `tenant_admin` may drop or refresh one.
pub(in crate::services::nodedb) fn access_of(roles: &str, superuser: bool) -> (Manage, Manage) {
    if superuser || roles.split(',').any(|r| r.trim() == "tenant_admin") {
        return (Manage::Allowed, Manage::Allowed);
    }
    (
        Manage::Denied(
            "Only a superuser or a tenant_admin manages retention policies.".to_string(),
        ),
        Manage::Unknown(
            "NodeDB 0.6.2 does not report who owns a rollup, and only its owner or a tenant_admin may change one, so Studio offers no rollup change to this role.".to_string(),
        ),
    )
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

impl NodeDbConnectionService {
    pub(in crate::services::nodedb) async fn ts_policy(
        &self,
        collection: &str,
    ) -> Result<Option<PolicyRow>, StudioError> {
        let c = bare(collection, "collection")?;
        let rows = decode_policies(&self.table(&format!("SHOW RETENTION POLICY ON {c}")).await?)?;
        Ok(rows.into_iter().next())
    }

    pub(in crate::services::nodedb) async fn ts_rollups(
        &self,
        collection: &str,
    ) -> Result<Vec<RollupRow>, StudioError> {
        let all = decode_rollups(&self.table("SHOW CONTINUOUS AGGREGATES").await?)?;
        Ok(rollups_of(collection, &all))
    }

    /// The partition length of `collection`'s first written partition.
    async fn ts_partition(&self, collection: &str) -> Result<Option<String>, StudioError> {
        let c = bare(collection, "collection")?;
        let t = self.table(&format!("SHOW PARTITIONS FOR {c}")).await?;
        let lengths = decode_rows(&t, &["interval_ms"], |r| {
            let text = r.field("interval_ms")?;
            text.parse::<u64>()
                .map_err(|_| malformed(format!("a partition is `{text}` ms long")))
        })?;
        Ok(lengths.first().map(|ms| duration_text(*ms)))
    }

    /// The session's rights, from `SHOW SESSION`.
    async fn ts_access(&self) -> Result<(Manage, Manage), StudioError> {
        let t = self.table("SHOW SESSION").await?;
        let rows = decode_rows(&t, &["roles", "is_superuser"], |r| {
            let flag = r.field("is_superuser")?;
            Ok((r.field("roles")?.to_string(), flag == "t" || flag == "true"))
        })?;
        let (roles, superuser) = rows
            .into_iter()
            .next()
            .ok_or_else(|| malformed("SHOW SESSION returned no row".to_string()))?;
        Ok(access_of(&roles, superuser))
    }

    fn ts_database(&self) -> Result<String, StudioError> {
        self.session
            .borrow()
            .as_ref()
            .map(|s| s.database.clone())
            .ok_or(StudioError::NotConnected)
    }

    pub(in crate::services::nodedb) async fn ts_lifecycle(
        &self,
        collection: &str,
    ) -> Result<Lifecycle, StudioError> {
        let database = self.ts_database()?;
        let schema = self.ts_schema(collection).await?;
        if schema.profile() != Profile::Timeseries {
            return Err(StudioError::Unsupported {
                what: format!(
                    "a lifecycle of {collection}: only a timeseries collection has retention and rollups"
                ),
            });
        }
        let policy = self.ts_policy(collection).await?;
        let rows = self.ts_rollups(collection).await?;
        let partition = self.ts_partition(collection).await?;
        let (retention_access, rollup_access) = self.ts_access().await?;
        let numeric = schema.names_of(true);
        let text = schema.names_of(false);
        let revision = Read {
            database: &database,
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
            policy: policy.map(|p| p.name),
            archive: None,
            rollups,
            late: None,
            numeric_fields: numeric,
            group_fields: text,
            retention_access,
            rollup_access,
            revision,
        })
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

    /// Every policy `RefreshPolicy`'s `Debug` prints on 0.6.2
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
    fn only_a_superuser_or_a_tenant_admin_is_offered_changes() {
        assert_eq!(
            access_of("superuser", true),
            (Manage::Allowed, Manage::Allowed)
        );
        assert_eq!(
            access_of("readwrite, tenant_admin", false),
            (Manage::Allowed, Manage::Allowed)
        );
        let (retention, rollups) = access_of("readwrite", false);
        assert!(matches!(retention, Manage::Denied(_)));
        assert!(matches!(rollups, Manage::Unknown(_)), "owner not reported");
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
