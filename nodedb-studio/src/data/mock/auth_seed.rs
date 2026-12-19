//! Seeded fixture data for `AuthStore`.

use crate::models::auth::{
    AuthAuditEntry, AuthDlqEntry, AuthDomainRow, AuthMemberRow, AuthOrgRow, AuthRoleRow,
    AuthScimToken, AuthSsoConnection, AuthUserRow,
};

use super::auth::AuthStore;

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
}
