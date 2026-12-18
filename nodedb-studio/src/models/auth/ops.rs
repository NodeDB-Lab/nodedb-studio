//! Operations, DLQ, audit, key rewrap, and Prometheus metrics DTOs.

use serde::{Deserialize, Serialize};

/// Dead-letter queue channels supported by `nodedb-auth`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DlqChannel {
    Email,
    Sms,
    Webhook,
}

impl DlqChannel {
    pub const ALL: &[Self] = &[Self::Email, Self::Sms, Self::Webhook];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Sms => "sms",
            Self::Webhook => "webhook",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Email => "Email",
            Self::Sms => "SMS",
            Self::Webhook => "Webhook",
        }
    }
}

/// Redacted entry from `GET /v1/operator/dlq/{channel}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthDlqEntry {
    pub id: String,
    pub channel: String,
    pub kind: String,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub dead_lettered_at: Option<String>,
    pub created_at: String,
    pub expires_at: Option<String>,
    pub org_id: Option<String>,
    pub endpoint_id: Option<String>,
}

/// Result of `POST /v1/operator/dlq/{channel}/{id}/replay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthDlqReplayResult {
    pub status: String,
    pub channel: String,
    pub id: String,
}

/// Audit event from `GET /v1/operator/audit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthAuditEntry {
    pub id: String,
    pub occurred_at: String,
    pub org_id: Option<String>,
    pub actor_type: String,
    pub actor_id: Option<String>,
    pub actor_key: String,
    pub action: String,
    pub resource_type: String,
    pub resource_id: Option<String>,
    pub outcome: String,
    pub reason: Option<String>,
    pub ip_address: Option<String>,
    pub impersonated_by: Option<String>,
}

/// Filter parameters for `GET /v1/operator/audit`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthAuditQuery {
    pub org_id: Option<String>,
    pub actor_id: Option<String>,
    pub action: Option<String>,
    pub limit: Option<u32>,
}

/// Result of `POST /v1/operator/keys/rewrap`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthKeyRewrapResult {
    pub target_version: u32,
    pub total_rewrapped: u64,
    pub by_collection: Vec<(String, u64)>,
}

/// Parsed summary of the internal `GET /metrics` Prometheus endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthMetricsSummary {
    pub source_url: String,
    pub scraped_at: String,
    pub http_requests_total: Option<f64>,
    pub http_errors_total: Option<f64>,
    pub auth_failures_total: Option<f64>,
    pub active_sessions: Option<f64>,
    pub dlq_depth: Option<f64>,
    pub key_rewrap_total: Option<f64>,
    pub raw_line_count: usize,
}
