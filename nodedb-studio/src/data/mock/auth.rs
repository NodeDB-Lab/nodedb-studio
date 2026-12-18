//! Realistic in-memory mock data for the optional `nodedb-auth` service.

use std::collections::BTreeMap;

use crate::models::admin::password::Secret;
use crate::models::auth::{
    AuthAuditEntry, AuthAuditQuery, AuthDlqEntry, AuthDlqReplayResult, AuthDomainRow,
    AuthKeyRewrapResult, AuthMemberRow, AuthMetricsSummary, AuthMintedScimToken, AuthOrgRow,
    AuthRoleRow, AuthScimToken, AuthSsoConnection, AuthUserRow, BanUserRequest, CreateRoleRequest,
    CreateScimTokenRequest, DlqChannel, ImpersonateRequest, ImpersonationGrant, RlsPreviewClaims,
    RlsPreviewRequest, RlsPreviewResult, RlsPreviewRow,
};
use crate::services::error::StudioError;

/// In-memory `nodedb-auth` fixture store backing `MockConnectionService`.
#[derive(Debug, Clone)]
pub struct AuthStore {
    pub users: Vec<AuthUserRow>,
    pub orgs: Vec<AuthOrgRow>,
    pub members: Vec<AuthMemberRow>,
    pub roles: Vec<AuthRoleRow>,
    pub domain: AuthDomainRow,
    pub sso: Vec<AuthSsoConnection>,
    pub scim_tokens: Vec<AuthScimToken>,
    pub dlq: Vec<AuthDlqEntry>,
    pub audit: Vec<AuthAuditEntry>,
    pub impersonation: Option<ImpersonationGrant>,
    pub next_seq: u64,
}

impl Default for AuthStore {
    fn default() -> Self {
        Self::seeded()
    }
}

impl AuthStore {
    pub fn seeded() -> Self {
        let user_row = |id: &str,
                        email: &str,
                        name: &str,
                        status: &str,
                        banned_until: Option<&str>,
                        ban_reason: Option<&str>| AuthUserRow {
            id: id.into(),
            email: Some(email.into()),
            phone: None,
            name: Some(name.into()),
            status: status.into(),
            email_verified_at: Some("2026-01-12T08:00:00Z".into()),
            phone_verified_at: None,
            locked_until: None,
            banned_until: banned_until.map(str::to_string),
            ban_reason: ban_reason.map(str::to_string),
            deleted_at: None,
            created_at: "2026-01-12T08:00:00Z".into(),
            updated_at: "2026-12-01T10:15:00Z".into(),
        };
        Self {
            users: vec![
                user_row(
                    "usr_hana",
                    "hana.idris@acme.example",
                    "Hana Idris",
                    "active",
                    None,
                    None,
                ),
                user_row(
                    "usr_arif",
                    "arif.rahman@acme.example",
                    "Arif Rahman",
                    "active",
                    None,
                    None,
                ),
                user_row(
                    "usr_maya",
                    "maya.tan@northstar.example",
                    "Maya Tan",
                    "banned",
                    Some("2027-01-01T00:00:00Z"),
                    Some("Credential stuffing alert"),
                ),
            ],
            orgs: vec![
                AuthOrgRow {
                    id: "org_acme".into(),
                    name: "Acme Robotics".into(),
                    slug: "acme".into(),
                    domain: Some("acme.example".into()),
                    domain_verified_at: Some("2026-01-15T12:00:00Z".into()),
                    created_at: "2026-01-12T07:50:00Z".into(),
                    updated_at: "2026-12-01T10:00:00Z".into(),
                },
                AuthOrgRow {
                    id: "org_northstar".into(),
                    name: "Northstar Labs".into(),
                    slug: "northstar".into(),
                    domain: Some("northstar.example".into()),
                    domain_verified_at: None,
                    created_at: "2026-03-09T16:40:00Z".into(),
                    updated_at: "2026-12-10T17:55:00Z".into(),
                },
            ],
            members: vec![
                AuthMemberRow {
                    user_id: "usr_hana".into(),
                    email: Some("hana.idris@acme.example".into()),
                    name: Some("Hana Idris".into()),
                    roles: vec!["org_admin".into(), "data_engineer".into()],
                    mfa_enabled: true,
                    joined_at: Some("2026-01-12T08:00:00Z".into()),
                },
                AuthMemberRow {
                    user_id: "usr_arif".into(),
                    email: Some("arif.rahman@acme.example".into()),
                    name: Some("Arif Rahman".into()),
                    roles: vec!["analyst".into()],
                    mfa_enabled: true,
                    joined_at: Some("2026-02-04T09:30:00Z".into()),
                },
            ],
            roles: vec![
                AuthRoleRow {
                    id: "role_org_admin".into(),
                    name: "org_admin".into(),
                    description: Some("Full organization administration".into()),
                    permissions: vec!["org:*".into(), "members:*".into(), "audit:read".into()],
                    built_in: true,
                },
                AuthRoleRow {
                    id: "role_data_engineer".into(),
                    name: "data_engineer".into(),
                    description: Some("Read/write analytics collections".into()),
                    permissions: vec!["collections:read".into(), "collections:write".into()],
                    built_in: false,
                },
                AuthRoleRow {
                    id: "role_analyst".into(),
                    name: "analyst".into(),
                    description: Some("Read-only scoped analytics access".into()),
                    permissions: vec!["collections:read".into()],
                    built_in: false,
                },
            ],
            domain: AuthDomainRow {
                domain: "acme.example".into(),
                verified: true,
                verified_at: Some("2026-01-15T12:00:00Z".into()),
                txt_record: Some("_nodedb-verify.acme.example".into()),
            },
            sso: vec![
                AuthSsoConnection {
                    id: "saml_okta_01".into(),
                    protocol: "saml".into(),
                    label: "Okta Workforce".into(),
                    issuer: "https://acme.okta.example/sso/saml".into(),
                    enabled: true,
                },
                AuthSsoConnection {
                    id: "google-workspace".into(),
                    protocol: "oidc".into(),
                    label: "Google Workspace".into(),
                    issuer: "https://accounts.google.com".into(),
                    enabled: true,
                },
            ],
            scim_tokens: vec![AuthScimToken {
                id: "scim_01".into(),
                name: "Okta Provisioning".into(),
                prefix: "ndb_scim_a9f2".into(),
                permissions: vec!["scim:read".into(), "scim:write".into()],
                created_at: "2026-06-01T09:00:00Z".into(),
                expires_at: Some("2027-06-01T09:00:00Z".into()),
                last_used_at: Some("2026-12-17T22:14:00Z".into()),
                revoked_at: None,
            }],
            dlq: vec![
                AuthDlqEntry {
                    id: "dlq_em_01".into(),
                    channel: "email".into(),
                    kind: "verify_email".into(),
                    attempts: 5,
                    last_error: Some("SMTP 451 greylisted".into()),
                    dead_lettered_at: Some("2026-12-18T01:12:00Z".into()),
                    created_at: "2026-12-18T00:40:00Z".into(),
                    expires_at: Some("2026-12-25T00:40:00Z".into()),
                    org_id: None,
                    endpoint_id: None,
                },
                AuthDlqEntry {
                    id: "dlq_sms_01".into(),
                    channel: "sms".into(),
                    kind: "mfa_otp".into(),
                    attempts: 3,
                    last_error: Some("Carrier timeout".into()),
                    dead_lettered_at: Some("2026-12-18T02:05:00Z".into()),
                    created_at: "2026-12-18T02:00:00Z".into(),
                    expires_at: Some("2026-12-19T02:00:00Z".into()),
                    org_id: None,
                    endpoint_id: None,
                },
                AuthDlqEntry {
                    id: "dlq_wh_01".into(),
                    channel: "webhook".into(),
                    kind: "user.banned".into(),
                    attempts: 6,
                    last_error: Some("failed".into()),
                    dead_lettered_at: Some("2026-12-17T19:45:00Z".into()),
                    created_at: "2026-12-17T18:30:00Z".into(),
                    expires_at: None,
                    org_id: Some("org_acme".into()),
                    endpoint_id: Some("wh_sec_01".into()),
                },
            ],
            audit: vec![
                AuthAuditEntry {
                    id: "aud_01".into(),
                    occurred_at: "2026-12-18T03:00:00Z".into(),
                    org_id: Some("org_acme".into()),
                    actor_type: "operator".into(),
                    actor_id: None,
                    actor_key: "operator".into(),
                    action: "operator.keys.rewrap".into(),
                    resource_type: "kek".into(),
                    resource_id: Some("v3".into()),
                    outcome: "success".into(),
                    reason: None,
                    ip_address: Some("10.0.1.22".into()),
                    impersonated_by: None,
                },
                AuthAuditEntry {
                    id: "aud_02".into(),
                    occurred_at: "2026-12-10T18:05:00Z".into(),
                    org_id: Some("org_northstar".into()),
                    actor_type: "operator".into(),
                    actor_id: None,
                    actor_key: "operator".into(),
                    action: "operator.user.ban".into(),
                    resource_type: "user".into(),
                    resource_id: Some("usr_maya".into()),
                    outcome: "success".into(),
                    reason: Some("Credential stuffing alert".into()),
                    ip_address: Some("10.0.1.22".into()),
                    impersonated_by: None,
                },
            ],
            impersonation: None,
            next_seq: 10,
        }
    }

    pub fn ban_user(&mut self, req: &BanUserRequest) -> Result<AuthUserRow, StudioError> {
        let user = self
            .users
            .iter_mut()
            .find(|u| u.id == req.user_id)
            .ok_or_else(|| StudioError::UnknownObject {
                kind: "auth user",
                id: req.user_id.clone(),
            })?;
        user.status = "banned".into();
        user.ban_reason = req.reason.clone();
        user.banned_until = req.duration_secs.map(|secs| format!("+{secs}s from now"));
        Ok(user.clone())
    }

    pub fn unban_user(&mut self, user_id: &str) -> Result<AuthUserRow, StudioError> {
        let user = self
            .users
            .iter_mut()
            .find(|u| u.id == user_id)
            .ok_or_else(|| StudioError::UnknownObject {
                kind: "auth user",
                id: user_id.to_string(),
            })?;
        user.status = "active".into();
        user.ban_reason = None;
        user.banned_until = None;
        Ok(user.clone())
    }

    pub fn impersonate(
        &mut self,
        req: &ImpersonateRequest,
    ) -> Result<ImpersonationGrant, StudioError> {
        let label = self
            .users
            .iter()
            .find(|u| u.id == req.user_id)
            .map(|u| u.display_label().to_string())
            .ok_or_else(|| StudioError::UnknownObject {
                kind: "auth user",
                id: req.user_id.clone(),
            })?;
        self.next_seq += 1;
        let grant = ImpersonationGrant {
            target_user_id: req.user_id.clone(),
            target_label: label,
            reason: req.reason.clone(),
            access_token: Secret::new(format!("mock-imp-tok-{}", self.next_seq)),
            expires_in_secs: req.ttl_secs.unwrap_or(900).clamp(1, 900),
            session_id: format!("sid_imp_{}", self.next_seq),
            impersonated_by: "operator".into(),
        };
        self.impersonation = Some(grant.clone());
        Ok(grant)
    }

    pub fn create_role(&mut self, req: &CreateRoleRequest) -> AuthRoleRow {
        self.next_seq += 1;
        let role = AuthRoleRow {
            id: format!("role_{}", self.next_seq),
            name: req.name.trim().to_string(),
            description: req.description.clone(),
            permissions: req.permissions.clone(),
            built_in: false,
        };
        self.roles.push(role.clone());
        role
    }

    pub fn create_scim_token(&mut self, req: &CreateScimTokenRequest) -> AuthMintedScimToken {
        self.next_seq += 1;
        let seq = self.next_seq;
        let token = AuthScimToken {
            id: format!("scim_{seq}"),
            name: req.name.trim().to_string(),
            prefix: format!("ndb_scim_{seq:04x}"),
            permissions: req.permissions.clone(),
            created_at: "2026-12-18T03:30:00Z".into(),
            expires_at: req.expires_in_secs.map(|s| format!("+{s}s")),
            last_used_at: None,
            revoked_at: None,
        };
        self.scim_tokens.push(token.clone());
        AuthMintedScimToken {
            token: Secret::new(format!("ndb_scim_{seq:04x}_mock_secret_once_only")),
            scim_token: token,
        }
    }

    pub fn replay_dlq(
        &mut self,
        channel: DlqChannel,
        id: &str,
    ) -> Result<AuthDlqReplayResult, StudioError> {
        let Some(pos) = self
            .dlq
            .iter()
            .position(|e| e.channel == channel.as_str() && e.id == id)
        else {
            return Err(StudioError::UnknownObject {
                kind: "DLQ entry",
                id: id.to_string(),
            });
        };
        self.dlq.remove(pos);
        Ok(AuthDlqReplayResult {
            status: "requeued".into(),
            channel: channel.as_str().into(),
            id: id.to_string(),
        })
    }

    pub fn search_audit(&self, query: &AuthAuditQuery) -> Vec<AuthAuditEntry> {
        self.audit
            .iter()
            .filter(|e| {
                query
                    .org_id
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .is_none_or(|o| e.org_id.as_deref() == Some(o))
                    && query
                        .actor_id
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .is_none_or(|a| e.actor_key.contains(a) || e.actor_id.as_deref() == Some(a))
                    && query
                        .action
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .is_none_or(|act| e.action.contains(act))
            })
            .cloned()
            .collect()
    }

    pub fn rewrap_keys(&self) -> AuthKeyRewrapResult {
        AuthKeyRewrapResult {
            target_version: 3,
            total_rewrapped: 42,
            by_collection: vec![
                ("signing_keys".into(), 2),
                ("totp".into(), 18),
                ("webhooks".into(), 6),
                ("oidc_providers".into(), 4),
                ("saml_connections".into(), 2),
                ("outbox".into(), 10),
            ],
        }
    }

    pub fn metrics_summary(&self) -> AuthMetricsSummary {
        AuthMetricsSummary {
            source_url: "http://127.0.0.1:9090/metrics".into(),
            scraped_at: "2026-12-18T03:30:00Z".into(),
            http_requests_total: Some(148_920.0),
            http_errors_total: Some(412.0),
            auth_failures_total: Some(89.0),
            active_sessions: Some(1_244.0),
            dlq_depth: Some(self.dlq.len() as f64),
            key_rewrap_total: Some(42.0),
            raw_line_count: 164,
        }
    }

    pub fn preview_rls(&self, req: &RlsPreviewRequest) -> RlsPreviewResult {
        let user = self.users.iter().find(|u| u.id == req.user_id);
        let member = self.members.iter().find(|m| m.user_id == req.user_id);
        let roles = member.map(|m| m.roles.clone()).unwrap_or_default();
        let mut permissions = Vec::new();
        for role_name in &roles {
            if let Some(role) = self.roles.iter().find(|r| &r.name == role_name) {
                for p in &role.permissions {
                    if !permissions.contains(p) {
                        permissions.push(p.clone());
                    }
                }
            }
        }
        let mut metadata = BTreeMap::new();
        metadata.insert("department".into(), "platform".into());
        let claims = RlsPreviewClaims {
            id: Some(req.user_id.clone()),
            username: user.and_then(|u| u.email.clone().or_else(|| u.name.clone())),
            email: user.and_then(|u| u.email.clone()),
            tenant_id: Some(1),
            tenant_key: req.org_id.clone(),
            org_id: req.org_id.clone(),
            org_ids: req.org_id.iter().cloned().collect(),
            roles,
            groups: vec!["engineering".into()],
            permissions,
            status: user.map(|u| u.status.clone()),
            auth_method: Some("OidcBearer".into()),
            auth_time: Some(1_766_025_000),
            session_id: None,
            database_id: Some(1),
            risk_score: None,
            metadata,
        };
        let none_fields = claims
            .none_fields()
            .into_iter()
            .map(str::to_string)
            .collect();
        let claims_json = claims.to_pretty_json();
        if !req.execute_live {
            return RlsPreviewResult {
                claims,
                claims_json,
                none_fields,
                executed_live: false,
                columns: Vec::new(),
                rows: Vec::new(),
                audit_note: None,
            };
        }
        let col = if req.collection.trim().is_empty() {
            "orders"
        } else {
            req.collection.trim()
        };
        RlsPreviewResult {
            claims,
            claims_json,
            none_fields,
            executed_live: true,
            columns: vec!["id".into(), "org_id".into(), "owner".into(), "total".into()],
            rows: vec![
                RlsPreviewRow {
                    cells: vec![
                        "ord_101".into(),
                        req.org_id.clone().unwrap_or_else(|| "org_acme".into()),
                        req.user_id.clone(),
                        "240.00".into(),
                    ],
                },
                RlsPreviewRow {
                    cells: vec![
                        "ord_102".into(),
                        req.org_id.clone().unwrap_or_else(|| "org_acme".into()),
                        req.user_id.clone(),
                        "1290.50".into(),
                    ],
                },
            ],
            audit_note: Some(format!(
                "Mock audited impersonation executed `SELECT * FROM {col} LIMIT 25` and closed immediately."
            )),
        }
    }
}
