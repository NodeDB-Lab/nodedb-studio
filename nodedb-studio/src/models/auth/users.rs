//! Users, sessions, bans, and impersonation DTOs for `nodedb-auth`.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::models::admin::password::Secret;

/// Summary row from `GET /v1/operator/users`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthUserRow {
    pub id: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub name: Option<String>,
    pub status: String,
    pub email_verified_at: Option<String>,
    pub phone_verified_at: Option<String>,
    pub locked_until: Option<String>,
    pub banned_until: Option<String>,
    pub ban_reason: Option<String>,
    pub deleted_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl AuthUserRow {
    pub fn display_label(&self) -> &str {
        self.email
            .as_deref()
            .or(self.name.as_deref())
            .or(self.phone.as_deref())
            .unwrap_or(&self.id)
    }

    pub fn is_banned(&self) -> bool {
        self.status.eq_ignore_ascii_case("banned") || self.banned_until.is_some()
    }
}

/// Input to `POST /v1/operator/users/{id}/ban`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BanUserRequest {
    pub user_id: String,
    pub reason: Option<String>,
    /// Optional ban duration in seconds. `None` means indefinite.
    pub duration_secs: Option<u64>,
}

/// Input to `POST /v1/operator/users/{id}/impersonate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImpersonateRequest {
    pub user_id: String,
    pub reason: String,
    /// Optional TTL in seconds (server clamps to 1..=900).
    pub ttl_secs: Option<u64>,
}

/// Live short-lived impersonation grant returned by
/// `POST /v1/operator/users/{id}/impersonate`.
///
/// `access_token` is held in `Secret` and redacted unconditionally in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ImpersonationGrant {
    pub target_user_id: String,
    pub target_label: String,
    pub reason: String,
    pub access_token: Secret,
    pub expires_in_secs: u64,
    pub session_id: String,
    pub impersonated_by: String,
}

impl fmt::Debug for ImpersonationGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImpersonationGrant")
            .field("target_user_id", &self.target_user_id)
            .field("target_label", &self.target_label)
            .field("reason", &self.reason)
            .field("access_token", &"<redacted>")
            .field("expires_in_secs", &self.expires_in_secs)
            .field("session_id", &self.session_id)
            .field("impersonated_by", &self.impersonated_by)
            .finish()
    }
}
