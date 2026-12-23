//! Exact `$auth.*` claim preview and audited RLS preview DTOs.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Exact 20 `$auth.*` claim fields (17 base fields plus `scopes`,
/// `impersonated_by`, and `act`).
///
/// Any `None` field evaluates to absent/deny-by-default in RLS predicates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RlsPreviewClaims {
    pub id: Option<String>,
    pub username: Option<String>,
    pub email: Option<String>,
    pub tenant_id: Option<u64>,
    pub tenant_key: Option<String>,
    pub org_id: Option<String>,
    pub org_ids: Vec<String>,
    pub roles: Vec<String>,
    pub groups: Vec<String>,
    pub permissions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    pub status: Option<String>,
    pub auth_method: Option<String>,
    pub auth_time: Option<i64>,
    pub session_id: Option<String>,
    pub database_id: Option<u64>,
    pub risk_score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impersonated_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act: Option<String>,
    pub metadata: BTreeMap<String, String>,
}

impl RlsPreviewClaims {
    /// Field names that are currently `None` (or empty where fail-closed matters).
    pub fn none_fields(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.id.is_none() {
            out.push("id");
        }
        if self.username.is_none() {
            out.push("username");
        }
        if self.email.is_none() {
            out.push("email");
        }
        if self.tenant_id.is_none() {
            out.push("tenant_id");
        }
        if self.tenant_key.is_none() {
            out.push("tenant_key");
        }
        if self.org_id.is_none() {
            out.push("org_id");
        }
        if self.status.is_none() {
            out.push("status");
        }
        if self.auth_method.is_none() {
            out.push("auth_method");
        }
        if self.auth_time.is_none() {
            out.push("auth_time");
        }
        if self.session_id.is_none() {
            out.push("session_id");
        }
        if self.database_id.is_none() {
            out.push("database_id");
        }
        if self.risk_score.is_none() {
            out.push("risk_score");
        }
        out
    }

    /// Pretty-printed JSON representation via `sonic_rs` (never `serde_json`).
    pub fn to_pretty_json(&self) -> String {
        sonic_rs::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }
}

/// Request to build exact `$auth.*` claim preview and optionally execute an
/// audited impersonated `SELECT * FROM <collection> LIMIT 25`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RlsPreviewRequest {
    pub user_id: String,
    pub org_id: Option<String>,
    pub collection: String,
    /// When `false`, ONLY constructs and returns claims JSON without any
    /// impersonation or database read. Must be explicitly triggered by user click.
    pub execute_live: bool,
    /// Optional audit reason recorded when `execute_live` is `true`.
    pub audit_reason: Option<String>,
}

/// One row returned by an audited impersonated preview query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RlsPreviewRow {
    pub cells: Vec<String>,
}

/// Result of `AuthData::preview_rls`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RlsPreviewResult {
    pub claims: RlsPreviewClaims,
    pub claims_json: String,
    pub none_fields: Vec<String>,
    pub executed_live: bool,
    pub columns: Vec<String>,
    pub rows: Vec<RlsPreviewRow>,
    pub audit_note: Option<String>,
    /// What the preview could not read, or could not close.
    #[serde(default)]
    pub warnings: Vec<String>,
}
