//! Organization, membership, role, domain, SSO, and SCIM DTOs for `nodedb-auth`.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::models::admin::password::Secret;

/// Summary row from `GET /v1/operator/orgs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthOrgRow {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub domain: Option<String>,
    pub domain_verified_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Organization member row from `GET /v1/org/members`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthMemberRow {
    pub user_id: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub roles: Vec<String>,
    pub mfa_enabled: bool,
    pub joined_at: Option<String>,
}

/// Custom or built-in role from `GET /v1/org/roles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthRoleRow {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub permissions: Vec<String>,
    pub built_in: bool,
}

/// Input to `POST /v1/org/roles`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateRoleRequest {
    pub name: String,
    pub description: Option<String>,
    pub permissions: Vec<String>,
}

/// Organization verified domain state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthDomainRow {
    pub domain: String,
    pub verified: bool,
    pub verified_at: Option<String>,
    pub txt_record: Option<String>,
}

/// Summary row for either a SAML connection or OIDC provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthSsoConnection {
    pub id: String,
    /// `"saml"` or `"oidc"`.
    pub protocol: String,
    pub label: String,
    pub issuer: String,
    pub enabled: bool,
}

/// Redacted SCIM bearer token metadata from `GET /v1/org/scim-tokens`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthScimToken {
    pub id: String,
    pub name: String,
    pub prefix: String,
    pub permissions: Vec<String>,
    pub created_at: String,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub revoked_at: Option<String>,
}

/// Input to `POST /v1/org/scim-tokens`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateScimTokenRequest {
    pub name: String,
    pub permissions: Vec<String>,
    pub expires_in_secs: Option<u64>,
}

/// One-time response from minting a SCIM bearer token.
///
/// `token` holds the plaintext bearer credential solely for single-display
/// ephemeral UI state and is redacted unconditionally in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthMintedScimToken {
    pub token: Secret,
    pub scim_token: AuthScimToken,
}

impl fmt::Debug for AuthMintedScimToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthMintedScimToken")
            .field("token", &"<redacted>")
            .field("scim_token", &self.scim_token)
            .finish()
    }
}
