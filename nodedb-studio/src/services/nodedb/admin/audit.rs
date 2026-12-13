//! The audit trail.
//!
//! NodeDB 0.7.0 rows hold `seq, timestamp_us, event, tenant_id, source,
//! detail`, and `SHOW AUDIT LOG` adds `database_id`. `event` is the
//! snake_case kind name. There is no actor column, no result, no
//! before/after permissions, no client name, and no correlation id. Each
//! field here is one of those columns, read from the text of one, or empty.
//!
//! Both reads hold the in-memory tail and the catalog, newest first.
//! `_system.audit_log` takes `WHERE`, `ORDER BY` and `LIMIT`, reads at most
//! the newest 100,000 rows, and has no `database_id`.
//!
//! So Studio reads both and merges them by `seq`: `_system.audit_log` with
//! the time range and the action pushed down, and `SHOW AUDIT LOG` for the
//! database. A list that may miss a matching event says so
//! (`AuditPage::truncated`).
//!
//! `KINDS` classifies every event kind the server defines: its result,
//! what it acts on, and which column names the acting user.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use crate::models::admin::audit::{
    AuditEvent, AuditPage, AuditQuery, AuditResult, RequestOrigin, TargetType,
};
use crate::services::decode::{Table, decode_rows};
use crate::services::error::StudioError;
use crate::services::nodedb::admin::access::Caller;

/// The most events one read keeps. Each statement asks for one more, so a
/// full read shows that more exist.
pub(in crate::services::nodedb) const FETCH_LIMIT: usize = 5000;

/// The newest events, at most `FETCH_LIMIT + 1`, `$1` the oldest
/// `timestamp_us`.
pub(in crate::services::nodedb) const FRESH_SQL: &str = "SELECT seq, timestamp_us, event, tenant_id, source, detail FROM _system.audit_log WHERE timestamp_us >= $1 ORDER BY seq DESC LIMIT $2";
/// `FRESH_SQL` for one action, `$3` the event name.
pub(in crate::services::nodedb) const FRESH_ACTION_SQL: &str = "SELECT seq, timestamp_us, event, tenant_id, source, detail FROM _system.audit_log WHERE timestamp_us >= $1 AND event = $3 ORDER BY seq DESC LIMIT $2";
/// One event by `seq`.
pub(in crate::services::nodedb) const ONE_SQL: &str = "SELECT seq, timestamp_us, event, tenant_id, source, detail FROM _system.audit_log WHERE seq = $1";

/// Where an event kind names the acting user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Actor {
    /// `source` holds the acting user or the server component that acted.
    Source,
    /// A login: `source` is the client socket, the user name is in `detail`.
    Login,
    /// No column names one.
    Nobody,
}

/// What one server event kind means. `target` is `None` when the detail
/// text tells it.
struct Kind {
    name: &'static str,
    result: AuditResult,
    target: Option<TargetType>,
    actor: Actor,
}

const fn kind(
    name: &'static str,
    result: AuditResult,
    target: Option<TargetType>,
    actor: Actor,
) -> Kind {
    Kind {
        name,
        result,
        target,
        actor,
    }
}

use Actor::{Login, Nobody, Source};
use AuditResult::{Denied, Failed, Success, Unknown};
use TargetType as T;

/// Every `AuditEvent` of NodeDB 0.7.0 (`control/security/audit/event.rs`),
/// in its order. A kind the server never emits takes `Nobody`.
const KINDS: [Kind; 48] = [
    kind("auth_success", Success, Some(T::Principal), Login),
    kind("auth_failure", Denied, Some(T::Principal), Login),
    // A sync write refused: `source` is the sync session id.
    kind("authz_denied", Denied, Some(T::Collection), Nobody),
    kind("privilege_change", Success, None, Source),
    kind("tenant_created", Success, Some(T::Tenant), Source),
    kind("tenant_deleted", Success, Some(T::Tenant), Source),
    kind("snapshot_begin", Success, Some(T::Snapshot), Nobody),
    kind("snapshot_end", Success, Some(T::Snapshot), Nobody),
    kind("restore_begin", Success, Some(T::Snapshot), Nobody),
    kind("restore_end", Success, Some(T::Snapshot), Nobody),
    kind("cert_rotation", Success, Some(T::Credential), Source),
    kind("cert_rotation_failed", Failed, Some(T::Credential), Source),
    kind("key_rotation", Success, Some(T::Credential), Nobody),
    // Emitted for collection changes: materialized sums, period locks.
    kind("config_change", Success, Some(T::Collection), Source),
    kind("node_joined", Success, Some(T::Node), Nobody),
    kind("node_left", Success, Some(T::Node), Nobody),
    kind("admin_action", Success, None, Source),
    kind("session_connect", Success, Some(T::Principal), Nobody),
    kind("session_disconnect", Success, Some(T::Principal), Nobody),
    kind("query_exec", Success, Some(T::Data), Nobody),
    kind("rls_denied", Denied, Some(T::Collection), Nobody),
    kind("row_change", Success, Some(T::Data), Nobody),
    kind("ddl_change", Success, None, Source),
    kind(
        "session_handle_fingerprint_mismatch",
        Denied,
        Some(T::Other),
        Source,
    ),
    kind(
        "session_handle_resolve_miss_spike",
        Denied,
        Some(T::Other),
        Source,
    ),
    kind("audit_checkpoint", Success, Some(T::Other), Source),
    kind("session_revoked", Success, Some(T::Principal), Source),
    // Audit rows may be missing: the trail itself failed.
    kind("audit_bus_lagged", Failed, Some(T::Other), Source),
    kind("permission_denied", Denied, None, Source),
    kind("rls_rejected", Denied, Some(T::Collection), Source),
    // `source` is the locked user.
    kind("lockout_triggered", Denied, Some(T::Principal), Source),
    kind("login_rate_limited", Denied, Some(T::Principal), Login),
    kind("database_created", Success, Some(T::Database), Source),
    kind("database_dropped", Success, Some(T::Database), Source),
    kind("database_renamed", Success, Some(T::Database), Source),
    kind("database_quota_changed", Success, Some(T::Database), Source),
    kind("database_cloned", Success, Some(T::Database), Source),
    kind("database_mirrored", Success, Some(T::Database), Source),
    kind("database_promoted", Success, Some(T::Database), Source),
    kind("database_materialized", Success, Some(T::Database), Source),
    kind("tenant_moved", Success, Some(T::Tenant), Nobody),
    kind("database_backed_up", Success, Some(T::Snapshot), Nobody),
    kind("database_restored", Success, Some(T::Snapshot), Nobody),
    // `source` is the user id, or `unknown`.
    kind("dml_audit", Success, Some(T::Data), Source),
    kind(
        "database_audit_dml_changed",
        Success,
        Some(T::Database),
        Source,
    ),
    kind(
        "database_idle_timeout_changed",
        Success,
        Some(T::Database),
        Source,
    ),
    kind("oidc_provider_changed", Success, Some(T::Config), Source),
    // Written before the action commits: the row does not prove it ran.
    kind("action_intent", Unknown, None, Source),
];

/// Sources that relay an event for another actor and name none.
const RELAYS: [&str; 4] = [
    "metadata_group",
    "user_change_bus",
    "session_invalidation_bus",
    "unknown",
];

/// The event kinds the action filter offers.
pub(in crate::services::nodedb) fn actions() -> Vec<String> {
    KINDS.iter().map(|k| k.name.to_string()).collect()
}

/// The user a login event names in `detail`: `... auth: <user>`, `...
/// failed: <user>`, `(ip=...): <user>`, `user '<user>' ...`, or
/// `sub=<user> ...`.
fn login_user(detail: &str) -> String {
    if let Some((_, rest)) = detail.split_once("user '")
        && let Some((name, _)) = rest.split_once('\'')
    {
        return name.to_string();
    }
    let Some((_, tail)) = detail.rsplit_once(": ") else {
        return String::new();
    };
    let tail = tail
        .strip_prefix("sub=")
        .map_or(tail, |t| t.split_whitespace().next().unwrap_or_default());
    let name = tail.split(" (").next().unwrap_or_default().trim();
    if name.is_empty() || name.contains(char::is_whitespace) {
        String::new()
    } else {
        name.to_string()
    }
}

/// A collection name as a physical plan writes it: `<database id>/<name>`
/// outside the default database. Grants use the bare name.
fn bare(name: &str) -> &str {
    match name.split_once('/') {
        Some((db, rest)) if !db.is_empty() && db.bytes().all(|b| b.is_ascii_digit()) => rest,
        _ => name,
    }
}

/// What a `permission_denied` detail names, and the object's name (empty
/// when the text names none). The server writes a fixed set of texts:
/// `authorization/service.rs`, `security/permission/check.rs`, the DDL
/// gates (the statement refused), `USE DATABASE`, and the sync schema
/// check.
fn denied(detail: &str) -> (TargetType, String) {
    use TargetType as T;
    // The word after `mark`, up to a space or a colon.
    let word = |mark: &str| {
        let (_, rest) = detail.split_once(mark)?;
        rest.split([' ', ':']).next().map(str::to_string)
    };
    // The `'quoted'` name right after `mark`.
    let quoted = |mark: &str| {
        let (_, rest) = detail.split_once(mark)?;
        let (name, _) = rest.strip_prefix('\'')?.split_once('\'')?;
        Some(name.to_string())
    };
    if let Some(id) = word("does not have access to ").or_else(|| word(" on database ")) {
        (T::Database, format!("database {id}"))
    } else if let Some(id) = word(" on tenant ").or_else(|| word("task tenant ")) {
        (T::Tenant, format!("tenant {id}"))
    } else if let Some(f) = quoted(" on function ") {
        // Studio has no function target type.
        (T::Other, f)
    } else if let Some(c) = quoted(" permission on ").or_else(|| quoted(" denied on ")) {
        (T::Collection, bare(&c).to_string())
    } else if let Some(c) = detail
        .strip_prefix("permission denied: system catalog access requires superuser (")
        .and_then(|r| r.strip_suffix(')'))
    {
        (T::Collection, c.to_string())
    } else if let Some(db) = detail.strip_prefix("USE DATABASE access denied: ") {
        (T::Database, db.to_string())
    } else if let Some(t) = word("MOVE TENANT ") {
        (T::Tenant, t)
    } else if detail.contains("SERVICE ACCOUNT") {
        (T::Principal, String::new())
    } else if let Some(id) = quoted("KILL SESSION ") {
        (T::Principal, id)
    } else if detail.contains("OIDC providers") {
        (T::Config, String::new())
    } else if detail == "CollectionSchema tenant mismatch" {
        (T::Tenant, String::new())
    } else if detail.contains("DATABASE") || detail == "CollectionSchema database mismatch" {
        // A refused statement: `CREATE DATABASE x`, `ALTER DATABASE x …`.
        (T::Database, word("DATABASE ").unwrap_or_default())
    } else {
        (T::Other, String::new())
    }
}

/// What a detail-driven kind acts on.
fn target_of(kind: &str, detail: &str) -> TargetType {
    let kind = kind.to_ascii_lowercase();
    let detail = detail.to_ascii_lowercase();
    if kind.contains("api_key") || detail.contains("api key") {
        TargetType::Credential
    } else if kind.contains("rls") || detail.contains("rls policy") {
        TargetType::Policy
    } else if kind.contains("role") || detail.contains(" role ") {
        TargetType::Role
    } else if kind.contains("user") || detail.contains(" user ") {
        TargetType::Principal
    } else if kind.contains("index") || detail.contains(" index ") {
        TargetType::Index
    } else if kind.contains("collection") || detail.contains(" collection ") {
        TargetType::Collection
    } else if kind.contains("database") || detail.contains(" database ") {
        TargetType::Database
    } else {
        TargetType::Other
    }
}

struct Ddl {
    kind: String,
    name: String,
    sql: String,
}

fn ddl(detail: &str) -> Option<Ddl> {
    use sonic_rs::JsonValueTrait;
    let v: sonic_rs::Value = sonic_rs::from_str(detail).ok()?;
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    Some(Ddl {
        kind: text("descriptor_kind")?,
        name: text("descriptor_name").unwrap_or_default(),
        sql: text("sql_statement").unwrap_or_default(),
    })
}

/// The label of a `database_id`. The server writes `0` both for the default
/// database and for an event with no database.
fn database_label(id: &str) -> String {
    if id == "0" {
        "default or none".to_string()
    } else {
        format!("database {id}")
    }
}

fn event_of(
    micros: &str,
    seq: u64,
    event: &str,
    database_id: Option<&str>,
    source: &str,
    detail: &str,
) -> Result<AuditEvent, StudioError> {
    let at = micros
        .parse::<i64>()
        .map_err(|_| StudioError::MalformedRows {
            reason: format!("audit timestamp_us `{micros}` is not a number"),
        })?
        / 1_000_000;
    let known = KINDS.iter().find(|k| k.name == event);
    let structured = ddl(detail);
    let ddl_kind = structured.as_ref().map_or("", |d| d.kind.as_str());
    let actor = match known.map_or(Nobody, |k| k.actor) {
        Source if RELAYS.contains(&source) => String::new(),
        Source => source.to_string(),
        Login => login_user(detail),
        Nobody => String::new(),
    };
    let result = match known {
        None => AuditResult::Unknown,
        Some(_) if source == "event_trigger_failed" => AuditResult::Failed,
        Some(k) => k.result,
    };
    let (target_type, named) = match known.map(|k| k.target) {
        None => (TargetType::Other, String::new()),
        Some(Some(t)) => (t, String::new()),
        Some(None) if event == "permission_denied" => denied(detail),
        Some(None) => (target_of(ddl_kind, detail), String::new()),
    };
    let (target, object) = match &structured {
        Some(d) => (d.name.clone(), d.sql.clone()),
        None => (named, detail.to_string()),
    };
    Ok(AuditEvent {
        id: seq.to_string(),
        at,
        actor,
        action: event.to_string(),
        target_type,
        target,
        database: database_id.map(database_label),
        tenant: None,
        object,
        result,
        correlation: String::new(),
        before: vec![],
        after: vec![],
        origin: RequestOrigin {
            ip: source
                .parse::<SocketAddr>()
                .map(|a| a.ip().to_string())
                .unwrap_or_default(),
            client: String::new(),
            method: String::new(),
        },
    })
}

/// A user name as the actor filter lists it: bare in the caller's tenant,
/// with its tenant in any other. A name can repeat across tenants.
pub(in crate::services::nodedb) fn actor_label(name: &str, tenant: u64, caller: Caller) -> String {
    if tenant == caller.tenant {
        name.to_string()
    } else {
        format!("{name} (tenant {tenant})")
    }
}

fn number(what: &str, text: &str) -> Result<u64, StudioError> {
    text.parse().map_err(|_| StudioError::MalformedRows {
        reason: format!("audit {what} `{text}` is not a number"),
    })
}

/// The columns both audit reads hold.
const COLUMNS: [&str; 6] = [
    "seq",
    "timestamp_us",
    "event",
    "tenant_id",
    "source",
    "detail",
];

/// The events of `SHOW AUDIT LOG` or `_system.audit_log`, keyed by `seq`.
/// The second has no `database_id`, so its events report no database. Both
/// list every tenant: a superuser keeps each event, labelled with its
/// tenant, and anyone else keeps the caller's tenant only.
pub(in crate::services::nodedb) fn events(
    table: &Table,
    caller: Caller,
) -> Result<Vec<(u64, AuditEvent)>, StudioError> {
    let with_db = table.columns.iter().any(|c| c == "database_id");
    let rows = decode_rows(table, &COLUMNS, |r| {
        let seq = number("seq", r.field("seq")?)?;
        let database_id = with_db.then(|| r.field("database_id")).transpose()?;
        let mut e = event_of(
            r.field("timestamp_us")?,
            seq,
            r.field("event")?,
            database_id,
            r.field("source")?,
            r.field("detail")?,
        )?;
        let tenant = number("tenant_id", r.field("tenant_id")?)?;
        e.tenant = Some(tenant);
        if !e.actor.is_empty() {
            e.actor = actor_label(&e.actor, tenant, caller);
        }
        Ok((seq, tenant, e))
    })?;
    Ok(rows
        .into_iter()
        .filter(|(_, tenant, _)| caller.superuser || *tenant == caller.tenant)
        .map(|(seq, _, e)| (seq, e))
        .collect())
}

/// The two reads of one page. `fresh`: `_system.audit_log` with the range
/// and action pushed down. `stored`: `SHOW AUDIT LOG`. Each holds at most
/// `FETCH_LIMIT + 1` rows. `gap`: the catalog holds more rows than
/// `_system.audit_log` reads, so `fresh` skips the newest persisted ones.
pub(in crate::services::nodedb) struct Fetched {
    pub fresh: Vec<(u64, AuditEvent)>,
    pub stored: Vec<(u64, AuditEvent)>,
    pub gap: bool,
}

/// The events `query` keeps, newest first, and the page it asks for.
pub(in crate::services::nodedb) fn page(f: Fetched, query: &AuditQuery, now: i64) -> AuditPage {
    let from = now - query.range.seconds();
    let stored_full = f.stored.len() > FETCH_LIMIT;
    // Below the oldest stored row, `fresh` has a hole when there is a gap.
    let floor = f
        .stored
        .last()
        .filter(|_| f.gap && stored_full)
        .map(|(seq, e)| (*seq, e.at));
    let mut truncated = f.fresh.len() > FETCH_LIMIT || floor.is_some_and(|(_, at)| at >= from);
    let mut by_seq: BTreeMap<u64, AuditEvent> = f
        .fresh
        .into_iter()
        .filter(|(seq, _)| floor.is_none_or(|(low, _)| *seq >= low))
        .collect();
    // A stored row carries the database: it replaces the fresh copy.
    by_seq.extend(f.stored);
    let mut kept: Vec<AuditEvent> = by_seq
        .into_values()
        .rev()
        .filter(|e| e.at >= from)
        .filter(|e| query.actor.as_ref().is_none_or(|a| &e.actor == a))
        .filter(|e| query.action.as_ref().is_none_or(|a| &e.action == a))
        .filter(|e| query.target.is_none_or(|t| e.target_type == t))
        .filter(|e| query.result.is_none_or(|r| e.result == r))
        .collect();
    if kept.len() > FETCH_LIMIT {
        kept.truncate(FETCH_LIMIT);
        truncated = true;
    }
    let size = query.page_size.max(1);
    AuditPage {
        total: kept.len(),
        events: kept
            .into_iter()
            .skip(query.page.saturating_mul(size))
            .take(size)
            .collect(),
        page: query.page,
        page_size: size,
        truncated,
        observed_at: now,
    }
}

/// Event `seq` from either read. The stored copy names its database.
pub(in crate::services::nodedb) fn find(
    fresh: Vec<(u64, AuditEvent)>,
    stored: Vec<(u64, AuditEvent)>,
    seq: u64,
) -> Option<AuditEvent> {
    stored
        .into_iter()
        .chain(fresh)
        .find(|(s, _)| *s == seq)
        .map(|(_, e)| e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::admin::audit::AuditRange;

    /// A superuser of tenant 0.
    const ROOT: Caller = Caller {
        tenant: 0,
        admin: true,
        superuser: true,
    };

    const COLS: [&str; 7] = [
        "seq",
        "timestamp_us",
        "event",
        "tenant_id",
        "database_id",
        "source",
        "detail",
    ];

    /// `SHOW AUDIT LOG` rows: `seq, timestamp_us, event, database_id,
    /// source, detail`.
    fn table(rows: &[[&str; 6]]) -> Table {
        Table {
            columns: COLS.iter().map(|s| (*s).to_string()).collect(),
            rows: rows
                .iter()
                .map(|r| {
                    let mut v: Vec<String> = r.iter().map(|s| (*s).to_string()).collect();
                    v.insert(3, "0".to_string());
                    v
                })
                .collect(),
        }
    }

    fn one(row: [&str; 6]) -> AuditEvent {
        events(&table(&[row]), ROOT).expect("decodes").remove(0).1
    }

    /// Every `AuditEvent` variant of the NodeDB 0.7.0 server.
    const SERVER_KINDS: [&str; 48] = [
        "auth_success",
        "auth_failure",
        "authz_denied",
        "privilege_change",
        "tenant_created",
        "tenant_deleted",
        "snapshot_begin",
        "snapshot_end",
        "restore_begin",
        "restore_end",
        "cert_rotation",
        "cert_rotation_failed",
        "key_rotation",
        "config_change",
        "node_joined",
        "node_left",
        "admin_action",
        "session_connect",
        "session_disconnect",
        "query_exec",
        "rls_denied",
        "row_change",
        "ddl_change",
        "session_handle_fingerprint_mismatch",
        "session_handle_resolve_miss_spike",
        "audit_checkpoint",
        "session_revoked",
        "audit_bus_lagged",
        "permission_denied",
        "rls_rejected",
        "lockout_triggered",
        "login_rate_limited",
        "database_created",
        "database_dropped",
        "database_renamed",
        "database_quota_changed",
        "database_cloned",
        "database_mirrored",
        "database_promoted",
        "database_materialized",
        "tenant_moved",
        "database_backed_up",
        "database_restored",
        "dml_audit",
        "database_audit_dml_changed",
        "database_idle_timeout_changed",
        "oidc_provider_changed",
        "action_intent",
    ];

    #[test]
    fn every_server_event_kind_is_classified_and_no_other() {
        let ours: Vec<&str> = KINDS.iter().map(|k| k.name).collect();
        for k in SERVER_KINDS {
            assert!(
                ours.contains(&k),
                "`{k}` has no result, target or actor rule"
            );
        }
        assert_eq!(
            ours, SERVER_KINDS,
            "one rule per kind, in the server's order"
        );
    }

    #[test]
    fn an_unknown_kind_is_never_a_success() {
        let e = one(["1", "1000000", "Teleported", "0", "nodedb", "x"]);
        assert_eq!(e.result, AuditResult::Unknown);
        assert_eq!(e.target_type, TargetType::Other);
        assert_eq!(e.actor, "", "no rule, no actor");
    }

    #[test]
    fn an_intent_names_its_user_and_never_reads_as_done() {
        let e = one([
            "1",
            "1000000",
            "action_intent",
            "0",
            "ann",
            "DDL intent: put_collection CREATE COLLECTION orders",
        ]);
        assert_eq!(e.result, AuditResult::Unknown);
        assert_eq!(e.actor, "ann");
        assert_eq!(e.target_type, TargetType::Collection);
    }

    #[test]
    fn denials_and_failures_read_as_such() {
        for (kind, result) in [
            ("auth_failure", AuditResult::Denied),
            ("rls_denied", AuditResult::Denied),
            ("rls_rejected", AuditResult::Denied),
            ("session_handle_fingerprint_mismatch", AuditResult::Denied),
            ("session_handle_resolve_miss_spike", AuditResult::Denied),
            ("cert_rotation_failed", AuditResult::Failed),
            ("audit_bus_lagged", AuditResult::Failed),
            ("ddl_change", AuditResult::Success),
        ] {
            assert_eq!(
                one(["1", "1000000", kind, "0", "s", "d"]).result,
                result,
                "{kind}"
            );
        }
        let failed = one([
            "1",
            "1000000",
            "admin_action",
            "0",
            "event_trigger_failed",
            "t",
        ]);
        assert_eq!(failed.result, AuditResult::Failed);
    }

    #[test]
    fn a_query_or_row_event_is_data_not_config() {
        for (kind, target) in [
            ("query_exec", TargetType::Data),
            ("row_change", TargetType::Data),
            ("dml_audit", TargetType::Data),
            ("node_joined", TargetType::Node),
            ("key_rotation", TargetType::Credential),
            ("cert_rotation", TargetType::Credential),
            ("tenant_moved", TargetType::Tenant),
            ("database_renamed", TargetType::Database),
            ("audit_checkpoint", TargetType::Other),
            ("admin_action", TargetType::Other),
        ] {
            assert_eq!(
                one(["1", "1000000", kind, "0", "nodedb", "CREATE FUNCTION f"]).target_type,
                target,
                "{kind}"
            );
        }
    }

    #[test]
    fn a_denied_permission_names_the_denied_user_as_actor() {
        let e = one([
            "5",
            "1000000",
            "permission_denied",
            "0",
            "ann",
            "permission Drop denied on 'orders' for user 'ann'",
        ]);
        assert_eq!(e.actor, "ann");
        assert_eq!(e.target_type, TargetType::Collection);
        assert_eq!(e.target, "orders");
        let q = AuditQuery {
            range: AuditRange::Last24Hours,
            actor: Some("ann".into()),
            page_size: 10,
            ..AuditQuery::default()
        };
        let p = page(
            Fetched {
                fresh: vec![(5, e)],
                stored: vec![],
                gap: false,
            },
            &q,
            1,
        );
        assert_eq!(p.total, 1, "the actor filter keeps the denial");
    }

    /// Every `permission_denied` detail NodeDB 0.7.0 writes, as it writes it.
    #[test]
    fn a_denial_names_what_was_denied() {
        use TargetType::{Collection, Config, Database, Other, Principal, Tenant};
        for (detail, kind, target) in [
            // authorization/service.rs: SQL reads and writes.
            (
                "permission denied: user 'ann' lacks Write permission on 'orders'",
                Collection,
                "orders",
            ),
            (
                "permission denied: user 'ann' lacks Read permission on '1024/orders'",
                Collection,
                "orders",
            ),
            (
                "permission denied: system catalog access requires superuser (_system.audit_log)",
                Collection,
                "_system.audit_log",
            ),
            (
                "permission denied for database: user 'ann' does not have access to 1024",
                Database,
                "database 1024",
            ),
            (
                "permission denied: user 'ann' lacks Create permission on database 1024",
                Database,
                "database 1024",
            ),
            (
                "permission denied: database grants do not support Write on database 1024",
                Database,
                "database 1024",
            ),
            (
                "permission denied: unable to verify Create permission on database 1024: io",
                Database,
                "database 1024",
            ),
            (
                "permission denied: user 'ann' lacks Backup permission on tenant 3",
                Tenant,
                "tenant 3",
            ),
            (
                "permission denied: task tenant 3 is outside authenticated tenant",
                Tenant,
                "tenant 3",
            ),
            // security/permission/check.rs.
            (
                "permission Drop denied on 'orders' for user 'ann'",
                Collection,
                "orders",
            ),
            (
                "EXECUTE permission denied on function 'score' for user 'ann'",
                Other,
                "score",
            ),
            (
                "permission Backup denied on tenant 3 for user 'ann'",
                Tenant,
                "tenant 3",
            ),
            // pgwire USE, the sync schema check, and the DDL gates.
            (
                "USE DATABASE access denied: analytics",
                Database,
                "analytics",
            ),
            ("CollectionSchema tenant mismatch", Tenant, ""),
            ("CollectionSchema database mismatch", Database, ""),
            ("CREATE DATABASE analytics", Database, "analytics"),
            ("ALTER DATABASE analytics SET QUOTA", Database, "analytics"),
            ("RESTORE DATABASE analytics", Database, "analytics"),
            ("CLONE DATABASE", Database, ""),
            ("MOVE TENANT acme FROM a TO b", Tenant, "acme"),
            ("ALTER SERVICE ACCOUNT SET DATABASES", Principal, ""),
            ("KILL SESSION 'abc'", Principal, "abc"),
            ("create OIDC providers", Config, ""),
            ("something new", Other, ""),
        ] {
            let e = one(["1", "1000000", "permission_denied", "0", "ann", detail]);
            assert_eq!(
                (e.target_type, e.target.as_str()),
                (kind, target),
                "{detail}"
            );
            assert_eq!(e.object, detail, "the full text stays");
        }
    }

    #[test]
    fn a_superuser_sees_every_tenant_labelled_and_anyone_else_its_own() {
        let t = Table {
            columns: COLS.iter().map(|s| (*s).to_string()).collect(),
            rows: [["1", "2"], ["2", "0"]]
                .iter()
                .map(|[seq, tenant]| {
                    [
                        *seq,
                        "1000000",
                        "privilege_change",
                        tenant,
                        "0",
                        "alice",
                        "x",
                    ]
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect()
                })
                .collect(),
        };
        let all = events(&t, ROOT).expect("decodes");
        let tagged: Vec<_> = all
            .iter()
            .map(|(_, e)| (e.actor.as_str(), e.tenant))
            .collect();
        assert_eq!(tagged, [("alice (tenant 2)", Some(2)), ("alice", Some(0))]);
        let admin = Caller {
            superuser: false,
            ..ROOT
        };
        let own = events(&t, admin).expect("decodes");
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].1.actor, "alice");
        assert_eq!(actor_label("alice", 2, ROOT), "alice (tenant 2)");
    }

    #[test]
    fn a_login_names_its_user_wherever_the_detail_puts_it() {
        for (detail, user) in [
            ("SCRAM-SHA-256 auth: nodedb", "nodedb"),
            ("native password auth failed: ann", "ann"),
            ("native api_key auth: bot (key 7)", "bot"),
            ("user 'ann' is locked out", "ann"),
            ("login rate limited (ip=10.0.0.1): ann", "ann"),
            ("OIDC bearer login: sub=ann method=oidc_bearer", "ann"),
            ("trust auth rejected: server requires authentication", ""),
            ("mTLS auth failed: no user for cert CN 'x'", ""),
        ] {
            assert_eq!(login_user(detail), user, "{detail}");
        }
        let e = one([
            "7",
            "1795255176946394",
            "auth_success",
            "0",
            "127.0.0.1:57299",
            "SCRAM-SHA-256 auth: nodedb",
        ]);
        assert_eq!(e.actor, "nodedb");
        assert_eq!(e.origin.ip, "127.0.0.1");
        assert_eq!(e.at, 1_795_255_176);
        assert_eq!(e.database.as_deref(), Some("default or none"));
    }

    #[test]
    fn an_admin_event_takes_its_actor_from_the_source() {
        let e = one([
            "8",
            "1000000",
            "privilege_change",
            "1024",
            "nodedb",
            "revoked SELECT on collection 'c' from 'r'",
        ]);
        assert_eq!(e.actor, "nodedb");
        assert_eq!(e.origin.ip, "");
        assert_eq!(e.target_type, TargetType::Collection);
        assert_eq!(e.database.as_deref(), Some("database 1024"));
    }

    #[test]
    fn a_ddl_event_reads_its_json_and_a_relay_is_no_actor() {
        let d = r#"{"descriptor_kind":"put_rls_policy","descriptor_name":"p1","sql_statement":"CREATE RLS POLICY p1"}"#;
        let e = one(["9", "1000000", "ddl_change", "0", "metadata_group", d]);
        assert_eq!(e.target_type, TargetType::Policy);
        assert_eq!(e.target, "p1");
        assert_eq!(e.actor, "");
    }

    #[test]
    fn a_bad_number_is_an_error() {
        let t = table(&[["x", "1", "auth_success", "0", "s", "d"]]);
        assert!(events(&t, ROOT).is_err());
        assert!(
            events(
                &Table {
                    columns: vec!["setting".into()],
                    rows: vec![vec![String::new()]]
                },
                ROOT
            )
            .is_err()
        );
    }

    /// `n` login events, seq `first..`, one second apart from `at`.
    fn run(first: u64, n: u64, at: i64, with_db: bool) -> Vec<(u64, AuditEvent)> {
        (first..first + n)
            .map(|i| {
                let t = i64::try_from(i).unwrap_or(0) + at;
                let e = event_of(
                    &(t * 1_000_000).to_string(),
                    i,
                    if i % 2 == 0 {
                        "auth_failure"
                    } else {
                        "auth_success"
                    },
                    with_db.then_some("0"),
                    "127.0.0.1:1",
                    "auth: u",
                )
                .expect("event");
                (i, e)
            })
            .collect()
    }

    fn query(range: AuditRange) -> AuditQuery {
        AuditQuery {
            range,
            page_size: 10,
            ..AuditQuery::default()
        }
    }

    #[test]
    fn the_unflushed_tail_shows_first_and_a_stored_copy_names_its_database() {
        // Seq 1-20 are in the catalog, 21-25 only in memory.
        let p = page(
            Fetched {
                fresh: run(1, 25, 1_000_000, false).into_iter().rev().collect(),
                stored: run(1, 20, 1_000_000, true).into_iter().rev().collect(),
                gap: false,
            },
            &query(AuditRange::Last24Hours),
            1_000_100,
        );
        assert_eq!(p.events[0].id, "25", "newest first");
        assert_eq!(p.events[0].database, None, "not flushed yet");
        assert_eq!(p.events[5].id, "20");
        assert_eq!(p.events[5].database.as_deref(), Some("default or none"));
        assert_eq!(p.total, 25);
        assert!(!p.truncated);
    }

    #[test]
    fn a_full_read_says_the_list_is_cut() {
        let n = u64::try_from(FETCH_LIMIT).unwrap_or(0) + 1;
        let p = page(
            Fetched {
                fresh: run(1, n, 1_000_000, false).into_iter().rev().collect(),
                stored: vec![],
                gap: false,
            },
            &query(AuditRange::Last30Days),
            1_010_000,
        );
        assert!(p.truncated);
        assert_eq!(p.total, FETCH_LIMIT);
        assert_eq!(p.events[0].id, n.to_string(), "the newest are kept");
    }

    #[test]
    fn past_the_catalog_read_limit_the_list_stops_at_the_stored_rows() {
        let n = u64::try_from(FETCH_LIMIT).unwrap_or(0) + 1;
        // `_system.audit_log` reads seq 1-10 of the catalog and the tail
        // 300000-300004. The catalog's newest rows are seq 200000 up.
        let mut fresh = run(300_000, 5, 1_000_000, false);
        fresh.extend(run(1, 10, 0, false));
        fresh.reverse();
        let stored: Vec<_> = run(200_000, n, 800_000, true).into_iter().rev().collect();
        let p = page(
            Fetched {
                fresh,
                stored,
                gap: true,
            },
            &query(AuditRange::Last30Days),
            1_310_000,
        );
        assert!(p.truncated, "older events in range are not read");
        assert!(
            p.events
                .iter()
                .all(|e| e.id.parse::<u64>().unwrap_or(0) >= 200_000)
        );
        assert_eq!(p.events[0].id, "300004");
    }

    #[test]
    fn filters_and_pages_cut_the_trail() {
        let all = run(1, 25, 1_000_000, true)
            .into_iter()
            .rev()
            .collect::<Vec<_>>();
        let q = AuditQuery {
            range: AuditRange::Last24Hours,
            result: Some(AuditResult::Denied),
            page: 1,
            page_size: 5,
            ..AuditQuery::default()
        };
        let fetched = |v: &Vec<(u64, AuditEvent)>| Fetched {
            fresh: v.clone(),
            stored: vec![],
            gap: false,
        };
        let p = page(fetched(&all), &q, 1_000_100);
        assert_eq!(p.total, 12);
        assert_eq!(p.events.len(), 5);
        let old = page(fetched(&all), &query(AuditRange::Last24Hours), 1_200_000);
        assert_eq!(old.total, 0, "everything is older than a day");
    }

    #[test]
    fn one_event_prefers_the_stored_copy() {
        let fresh = run(3, 1, 0, false);
        let stored = run(3, 1, 0, true);
        let e = find(fresh.clone(), stored, 3).expect("found");
        assert!(e.database.is_some());
        assert!(find(fresh, vec![], 4).is_none());
    }
}
