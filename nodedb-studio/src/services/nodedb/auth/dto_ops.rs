//! Wire DTOs for operator DLQ, audit, and key-rewrap responses.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::models::auth::{AuthAuditEntry, AuthDlqEntry, AuthDlqReplayResult, AuthKeyRewrapResult};

#[derive(Debug, Deserialize)]
pub(super) struct DlqListBody {
    #[serde(default)]
    pub entries: Vec<DlqEntryWire>,
}

#[derive(Debug, Deserialize)]
pub(super) struct DlqEntryWire {
    pub id: String,
    pub channel: String,
    pub kind: String,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub dead_lettered_at: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub org_id: Option<String>,
    #[serde(default)]
    pub endpoint_id: Option<String>,
}

impl From<DlqEntryWire> for AuthDlqEntry {
    fn from(w: DlqEntryWire) -> Self {
        Self {
            id: w.id,
            channel: w.channel,
            kind: w.kind,
            attempts: w.attempts,
            last_error: w.last_error,
            dead_lettered_at: w.dead_lettered_at,
            created_at: w.created_at,
            expires_at: w.expires_at,
            org_id: w.org_id,
            endpoint_id: w.endpoint_id,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct DlqReplayWire {
    pub status: String,
    pub channel: String,
    pub id: String,
}

impl From<DlqReplayWire> for AuthDlqReplayResult {
    fn from(w: DlqReplayWire) -> Self {
        Self {
            status: w.status,
            channel: w.channel,
            id: w.id,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct AuditListBody {
    #[serde(default)]
    pub events: Vec<AuditEventWire>,
}

#[derive(Debug, Deserialize)]
pub(super) struct AuditEventWire {
    pub id: String,
    #[serde(default)]
    pub occurred_at: String,
    #[serde(default)]
    pub org_id: Option<String>,
    #[serde(default)]
    pub actor_type: String,
    #[serde(default)]
    pub actor_id: Option<String>,
    #[serde(default)]
    pub actor_key: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub resource_type: String,
    #[serde(default)]
    pub resource_id: Option<String>,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub ip_address: Option<String>,
    #[serde(default)]
    pub impersonated_by: Option<String>,
}

impl From<AuditEventWire> for AuthAuditEntry {
    fn from(w: AuditEventWire) -> Self {
        Self {
            id: w.id,
            occurred_at: w.occurred_at,
            org_id: w.org_id,
            actor_type: w.actor_type,
            actor_id: w.actor_id,
            actor_key: w.actor_key,
            action: w.action,
            resource_type: w.resource_type,
            resource_id: w.resource_id,
            outcome: w.outcome,
            reason: w.reason,
            ip_address: w.ip_address,
            impersonated_by: w.impersonated_by,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RewrapReportWire {
    pub target_version: u32,
    #[serde(default)]
    pub rewrapped_by_collection: BTreeMap<String, u64>,
    pub total_rewrapped: u64,
}

impl From<RewrapReportWire> for AuthKeyRewrapResult {
    fn from(w: RewrapReportWire) -> Self {
        Self {
            target_version: w.target_version,
            total_rewrapped: w.total_rewrapped,
            by_collection: w.rewrapped_by_collection.into_iter().collect(),
        }
    }
}
