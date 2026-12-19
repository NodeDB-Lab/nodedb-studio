//! Wire DTOs for `nodedb-auth` HTTP endpoints and converters to Studio models.

use serde::{Deserialize, Serialize};

use crate::models::admin::password::Secret;
use crate::models::auth::{
    AuthDomainRow, AuthMemberRow, AuthMintedScimToken, AuthOrgRow, AuthRoleRow, AuthScimToken,
    AuthSsoConnection, AuthUserRow, ImpersonationGrant,
};

#[derive(Debug, Deserialize)]
pub(super) struct ErrorBody {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct UsersBody {
    #[serde(default)]
    pub users: Vec<UserWire>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct UserWire {
    pub id: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub phone: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    pub status: String,
    #[serde(default)]
    pub email_verified_at: Option<String>,
    #[serde(default)]
    pub phone_verified_at: Option<String>,
    #[serde(default)]
    pub locked_until: Option<String>,
    #[serde(default)]
    pub banned_until: Option<String>,
    #[serde(default)]
    pub ban_reason: Option<String>,
    #[serde(default)]
    pub deleted_at: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

impl From<UserWire> for AuthUserRow {
    fn from(w: UserWire) -> Self {
        Self {
            id: w.id,
            email: w.email,
            phone: w.phone,
            name: w.name,
            status: w.status,
            email_verified_at: w.email_verified_at,
            phone_verified_at: w.phone_verified_at,
            locked_until: w.locked_until,
            banned_until: w.banned_until,
            ban_reason: w.ban_reason,
            deleted_at: w.deleted_at,
            created_at: w.created_at,
            updated_at: w.updated_at,
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct BanBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct BanRespWire {
    pub user_id: String,
    pub status: String,
    #[serde(default)]
    pub banned_until: Option<String>,
    #[serde(default)]
    pub ban_reason: Option<String>,
}

impl BanRespWire {
    pub(super) fn into_row(self) -> AuthUserRow {
        AuthUserRow {
            id: self.user_id,
            email: None,
            phone: None,
            name: None,
            status: self.status,
            email_verified_at: None,
            phone_verified_at: None,
            locked_until: None,
            banned_until: self.banned_until,
            ban_reason: self.ban_reason,
            deleted_at: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct ImpersonateBody<'a> {
    pub reason: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
}

#[derive(Deserialize)]
pub(super) struct ImpersonateRespWire {
    pub access_token: String,
    pub expires_in: u64,
    pub session_id: String,
    pub impersonated_by: String,
}

impl ImpersonateRespWire {
    pub(super) fn into_grant(
        self,
        target_user_id: String,
        target_label: String,
        reason: String,
    ) -> ImpersonationGrant {
        ImpersonationGrant {
            target_user_id,
            target_label,
            reason,
            access_token: Secret::new(self.access_token),
            expires_in_secs: self.expires_in,
            session_id: self.session_id,
            impersonated_by: self.impersonated_by,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct OrgsBody {
    #[serde(default)]
    pub orgs: Vec<OrgWire>,
}

#[derive(Debug, Deserialize)]
pub(super) struct OrgWire {
    pub id: String,
    pub name: String,
    pub slug: String,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub domain_verified_at: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

impl From<OrgWire> for AuthOrgRow {
    fn from(w: OrgWire) -> Self {
        Self {
            id: w.id,
            name: w.name,
            slug: w.slug,
            domain: w.domain,
            domain_verified_at: w.domain_verified_at,
            created_at: w.created_at,
            updated_at: w.updated_at,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct MembersBody {
    #[serde(default)]
    pub members: Vec<MemberWire>,
}

#[derive(Debug, Deserialize)]
pub(super) struct MemberWire {
    pub user_id: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub mfa_enabled: bool,
    #[serde(default)]
    pub joined_at: Option<String>,
}

impl From<MemberWire> for AuthMemberRow {
    fn from(w: MemberWire) -> Self {
        Self {
            user_id: w.user_id,
            email: w.email,
            name: w.name,
            roles: w.roles,
            mfa_enabled: w.mfa_enabled,
            joined_at: w.joined_at,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RolesBody {
    #[serde(default)]
    pub roles: Vec<RoleWire>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RoleWire {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default, alias = "is_builtin")]
    pub built_in: bool,
}

impl From<RoleWire> for AuthRoleRow {
    fn from(w: RoleWire) -> Self {
        Self {
            id: w.id,
            name: w.name,
            description: w.description,
            permissions: w.permissions,
            built_in: w.built_in,
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct CreateRoleBody<'a> {
    pub name: &'a str,
    pub permissions: &'a [String],
}

#[derive(Debug, Deserialize)]
pub(super) struct DomainWire {
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub verified_at: Option<String>,
    #[serde(default)]
    pub txt_record: Option<String>,
}

impl From<DomainWire> for AuthDomainRow {
    fn from(w: DomainWire) -> Self {
        Self {
            domain: w.domain,
            verified: w.verified || w.verified_at.is_some(),
            verified_at: w.verified_at,
            txt_record: w.txt_record,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct SamlListBody {
    #[serde(default)]
    pub connections: Vec<SamlWire>,
}

#[derive(Debug, Deserialize)]
pub(super) struct SamlWire {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, alias = "entity_id")]
    pub idp_entity_id: String,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct CreateSamlBody<'a> {
    pub name: &'a str,
    pub enabled: bool,
    pub idp_entity_id: &'a str,
    pub idp_sso_url: &'a str,
    pub idp_certificates_pem: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribute_email: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribute_name: Option<&'a str>,
}

#[derive(Debug, Deserialize)]
pub(super) struct OidcListBody {
    #[serde(default)]
    pub providers: Vec<OidcWire>,
}

#[derive(Debug, Deserialize)]
pub(super) struct OidcWire {
    #[serde(default)]
    pub slug: String,
    #[serde(default, alias = "name")]
    pub display_name: String,
    #[serde(default)]
    pub issuer: String,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Serialize)]
pub(super) struct CreateOidcBody<'a> {
    pub slug: &'a str,
    pub display_name: &'a str,
    pub issuer: &'a str,
    pub client_id: &'a str,
    pub client_secret: &'a str,
    pub scopes: &'a [String],
    pub use_discovery: bool,
    pub enabled: bool,
}

impl std::fmt::Debug for CreateOidcBody<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateOidcBody")
            .field("slug", &self.slug)
            .field("display_name", &self.display_name)
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .field("scopes", &self.scopes)
            .field("use_discovery", &self.use_discovery)
            .field("enabled", &self.enabled)
            .finish()
    }
}

impl SamlWire {
    pub(super) fn into_row(self) -> AuthSsoConnection {
        AuthSsoConnection {
            id: self.id,
            protocol: "saml".to_string(),
            label: self.name,
            issuer: self.idp_entity_id,
            enabled: self.enabled,
        }
    }
}

impl OidcWire {
    pub(super) fn into_row(self) -> AuthSsoConnection {
        AuthSsoConnection {
            id: self.slug.clone(),
            protocol: "oidc".to_string(),
            label: if self.display_name.is_empty() {
                self.slug
            } else {
                self.display_name
            },
            issuer: self.issuer,
            enabled: self.enabled,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct ScimTokensBody {
    #[serde(default)]
    pub scim_tokens: Vec<ScimTokenWire>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ScimTokenWire {
    pub id: String,
    pub name: String,
    pub prefix: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub last_used_at: Option<String>,
    #[serde(default)]
    pub revoked_at: Option<String>,
}

impl From<ScimTokenWire> for AuthScimToken {
    fn from(w: ScimTokenWire) -> Self {
        Self {
            id: w.id,
            name: w.name,
            prefix: w.prefix,
            permissions: w.permissions,
            created_at: w.created_at,
            expires_at: w.expires_at,
            last_used_at: w.last_used_at,
            revoked_at: w.revoked_at,
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct CreateScimTokenBody<'a> {
    pub name: &'a str,
    pub permissions: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
}

#[derive(Deserialize)]
pub(super) struct MintedScimTokenWire {
    pub token: String,
    pub scim_token: ScimTokenWire,
}

impl From<MintedScimTokenWire> for AuthMintedScimToken {
    fn from(w: MintedScimTokenWire) -> Self {
        Self {
            token: Secret::new(w.token),
            scim_token: w.scim_token.into(),
        }
    }
}
