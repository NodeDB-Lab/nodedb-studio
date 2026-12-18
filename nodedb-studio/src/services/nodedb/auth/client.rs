//! HTTP client for `nodedb-auth` with strict credential-domain separation.
//!
//! - `/v1/operator/*` sends ONLY `operator_token`.
//! - `/v1/org/*` and `/v1/me/*` send ONLY `session_token` (or active
//!   impersonation token for `stop_impersonating`).
//! - `GET /metrics` calls the separate internal `metrics_url` with NO bearer
//!   token attached.

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::models::admin::password::Secret;
use crate::models::auth::{
    AuthAuditEntry, AuthAuditQuery, AuthDlqEntry, AuthDlqReplayResult, AuthDomainRow,
    AuthKeyRewrapResult, AuthMemberRow, AuthMetricsSummary, AuthMintedScimToken, AuthOrgRow,
    AuthRoleRow, AuthScimToken, AuthSsoConnection, AuthUserRow, BanUserRequest, CreateRoleRequest,
    CreateScimTokenRequest, DlqChannel, ImpersonateRequest, ImpersonationGrant,
};
use crate::services::error::StudioError;
use crate::services::nodedb::auth::dto::{
    BanBody, BanRespWire, CreateRoleBody, CreateScimTokenBody, DomainWire, ErrorBody,
    ImpersonateBody, ImpersonateRespWire, MembersBody, MintedScimTokenWire, OidcListBody, OrgsBody,
    RolesBody, SamlListBody, ScimTokensBody, UsersBody,
};
use crate::services::nodedb::auth::dto_ops::{
    AuditListBody, DlqListBody, DlqReplayWire, RewrapReportWire,
};
use crate::services::nodedb::auth::metrics;

/// Which credential domain an endpoint belongs to.
#[derive(Clone, Copy)]
enum AuthDomain {
    Operator,
    Session,
}

/// Thin async client around `reqwest::Client` using `sonic_rs` for all JSON.
pub struct AuthApiClient {
    http: reqwest::Client,
    base_url: String,
    metrics_url: Option<String>,
    operator_token: Option<Secret>,
    session_token: Option<Secret>,
}

impl AuthApiClient {
    pub fn new(
        http: reqwest::Client,
        base_url: String,
        metrics_url: Option<String>,
        operator_token: Option<Secret>,
        session_token: Option<Secret>,
    ) -> Self {
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            metrics_url: metrics_url.map(|u| u.trim_end_matches('/').to_string()),
            operator_token,
            session_token,
        }
    }

    fn bearer_for(&self, domain: AuthDomain) -> Result<&str, StudioError> {
        let (tok, label) = match domain {
            AuthDomain::Operator => (self.operator_token.as_ref(), "operator token"),
            AuthDomain::Session => (self.session_token.as_ref(), "session token"),
        };
        tok.filter(|s| !s.is_empty())
            .map(Secret::expose)
            .ok_or_else(|| StudioError::Refused {
                reason: format!(
                    "No {label} is configured for this connection. Edit the connection's Auth Server section to add it."
                ),
            })
    }

    async fn decode_or_err<T: DeserializeOwned>(resp: reqwest::Response) -> Result<T, StudioError> {
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| StudioError::AuthService {
            status: status.as_u16(),
            code: "read_error".to_string(),
            message: e.to_string(),
        })?;
        if !status.is_success() {
            return Err(map_http_error(status.as_u16(), &bytes));
        }
        sonic_rs::from_slice(&bytes).map_err(|e| StudioError::AuthService {
            status: status.as_u16(),
            code: "decode_error".to_string(),
            message: format!("invalid JSON from nodedb-auth: {e}"),
        })
    }

    async fn expect_ok(resp: reqwest::Response) -> Result<(), StudioError> {
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let bytes = resp.bytes().await.unwrap_or_default();
        Err(map_http_error(status.as_u16(), &bytes))
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        domain: AuthDomain,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, StudioError> {
        let token = self.bearer_for(domain)?;
        let url = format!("{}{path}", self.base_url);
        let mut req = self.http.get(&url).bearer_auth(token);
        if !query.is_empty() {
            req = req.query(query);
        }
        let resp = req.send().await.map_err(transport_err)?;
        Self::decode_or_err(resp).await
    }

    async fn post_json<B: Serialize, T: DeserializeOwned>(
        &self,
        domain: AuthDomain,
        path: &str,
        body: &B,
    ) -> Result<T, StudioError> {
        let token = self.bearer_for(domain)?;
        let payload = sonic_rs::to_vec(body).map_err(|e| StudioError::AuthService {
            status: 0,
            code: "encode_error".to_string(),
            message: e.to_string(),
        })?;
        let url = format!("{}{path}", self.base_url);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload)
            .send()
            .await
            .map_err(transport_err)?;
        Self::decode_or_err(resp).await
    }

    async fn post_empty<T: DeserializeOwned>(
        &self,
        domain: AuthDomain,
        path: &str,
    ) -> Result<T, StudioError> {
        let token = self.bearer_for(domain)?;
        let url = format!("{}{path}", self.base_url);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(transport_err)?;
        Self::decode_or_err(resp).await
    }

    async fn delete_empty(&self, domain: AuthDomain, path: &str) -> Result<(), StudioError> {
        let token = self.bearer_for(domain)?;
        let url = format!("{}{path}", self.base_url);
        let resp = self
            .http
            .delete(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(transport_err)?;
        Self::expect_ok(resp).await
    }

    // ── Operator endpoints (`/v1/operator/*`) ─────────────────────────

    pub async fn search_users(
        &self,
        email: Option<&str>,
        status: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<AuthUserRow>, StudioError> {
        let mut q = Vec::new();
        if let Some(e) = email.filter(|s| !s.trim().is_empty()) {
            q.push(("email", e.trim().to_string()));
        }
        if let Some(s) = status.filter(|s| !s.trim().is_empty()) {
            q.push(("status", s.trim().to_string()));
        }
        if let Some(l) = limit {
            q.push(("limit", l.to_string()));
        }
        let body: UsersBody = self
            .get_json(AuthDomain::Operator, "/v1/operator/users", &q)
            .await?;
        Ok(body.users.into_iter().map(Into::into).collect())
    }

    pub async fn ban_user(&self, req: &BanUserRequest) -> Result<AuthUserRow, StudioError> {
        let user_id = encode_path_segment(&req.user_id, "user id")?;
        let path = format!("/v1/operator/users/{user_id}/ban");
        let resp: BanRespWire = self
            .post_json(
                AuthDomain::Operator,
                &path,
                &BanBody {
                    reason: req.reason.as_deref(),
                    duration_secs: req.duration_secs,
                },
            )
            .await?;
        Ok(resp.into_row())
    }

    pub async fn unban_user(&self, user_id: &str) -> Result<AuthUserRow, StudioError> {
        let user_id = encode_path_segment(user_id, "user id")?;
        let path = format!("/v1/operator/users/{user_id}/unban");
        let resp: BanRespWire = self.post_empty(AuthDomain::Operator, &path).await?;
        Ok(resp.into_row())
    }

    pub async fn impersonate_user(
        &self,
        req: &ImpersonateRequest,
        target_label: String,
    ) -> Result<ImpersonationGrant, StudioError> {
        let user_id = encode_path_segment(&req.user_id, "user id")?;
        let path = format!("/v1/operator/users/{user_id}/impersonate");
        let resp: ImpersonateRespWire = self
            .post_json(
                AuthDomain::Operator,
                &path,
                &ImpersonateBody {
                    reason: req.reason.trim(),
                    ttl_secs: req.ttl_secs,
                },
            )
            .await?;
        Ok(resp.into_grant(req.user_id.clone(), target_label, req.reason.clone()))
    }

    pub async fn stop_impersonating(&self, grant_token: &Secret) -> Result<(), StudioError> {
        let url = format!("{}/v1/me/stop-impersonating", self.base_url);
        let resp = self
            .http
            .post(&url)
            .bearer_auth(grant_token.expose())
            .send()
            .await
            .map_err(transport_err)?;
        Self::expect_ok(resp).await
    }

    pub async fn search_orgs(
        &self,
        slug: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<AuthOrgRow>, StudioError> {
        let mut q = Vec::new();
        if let Some(s) = slug.filter(|s| !s.trim().is_empty()) {
            q.push(("slug", s.trim().to_string()));
        }
        if let Some(l) = limit {
            q.push(("limit", l.to_string()));
        }
        let body: OrgsBody = self
            .get_json(AuthDomain::Operator, "/v1/operator/orgs", &q)
            .await?;
        Ok(body.orgs.into_iter().map(Into::into).collect())
    }

    pub async fn list_dlq(
        &self,
        channel: DlqChannel,
        limit: Option<u32>,
    ) -> Result<Vec<AuthDlqEntry>, StudioError> {
        let path = format!("/v1/operator/dlq/{}", channel.as_str());
        let mut q = Vec::new();
        if let Some(l) = limit {
            q.push(("limit", l.to_string()));
        }
        let body: DlqListBody = self.get_json(AuthDomain::Operator, &path, &q).await?;
        Ok(body.entries.into_iter().map(Into::into).collect())
    }

    pub async fn replay_dlq(
        &self,
        channel: DlqChannel,
        id: &str,
    ) -> Result<AuthDlqReplayResult, StudioError> {
        let id = encode_path_segment(id, "DLQ entry id")?;
        let path = format!("/v1/operator/dlq/{}/{id}/replay", channel.as_str());
        let body: DlqReplayWire = self.post_empty(AuthDomain::Operator, &path).await?;
        Ok(body.into())
    }

    pub async fn search_audit(
        &self,
        query: &AuthAuditQuery,
    ) -> Result<Vec<AuthAuditEntry>, StudioError> {
        let mut q = Vec::new();
        if let Some(v) = query.org_id.as_deref().filter(|s| !s.trim().is_empty()) {
            q.push(("org_id", v.trim().to_string()));
        }
        if let Some(v) = query.actor_id.as_deref().filter(|s| !s.trim().is_empty()) {
            q.push(("actor_id", v.trim().to_string()));
        }
        if let Some(v) = query.action.as_deref().filter(|s| !s.trim().is_empty()) {
            q.push(("action", v.trim().to_string()));
        }
        if let Some(l) = query.limit {
            q.push(("limit", l.to_string()));
        }
        let body: AuditListBody = self
            .get_json(AuthDomain::Operator, "/v1/operator/audit", &q)
            .await?;
        Ok(body.events.into_iter().map(Into::into).collect())
    }

    pub async fn rewrap_keys(&self) -> Result<AuthKeyRewrapResult, StudioError> {
        let body: RewrapReportWire = self
            .post_empty(AuthDomain::Operator, "/v1/operator/keys/rewrap")
            .await?;
        Ok(body.into())
    }

    // ── Org / Me endpoints (`/v1/org/*`, `/v1/me/*`) ──────────────────

    pub async fn revoke_member_sessions(&self, user_id: &str) -> Result<(), StudioError> {
        let user_id = encode_path_segment(user_id, "user id")?;
        let path = format!("/v1/org/members/{user_id}/sessions");
        self.delete_empty(AuthDomain::Session, &path).await
    }

    pub async fn org_members(&self) -> Result<Vec<AuthMemberRow>, StudioError> {
        let body: MembersBody = self
            .get_json(AuthDomain::Session, "/v1/org/members", &[])
            .await?;
        Ok(body.members.into_iter().map(Into::into).collect())
    }

    pub async fn list_roles(&self) -> Result<Vec<AuthRoleRow>, StudioError> {
        let body: RolesBody = self
            .get_json(AuthDomain::Session, "/v1/org/roles", &[])
            .await?;
        Ok(body.roles.into_iter().map(Into::into).collect())
    }

    pub async fn create_role(&self, req: &CreateRoleRequest) -> Result<AuthRoleRow, StudioError> {
        let body: super::dto::RoleWire = self
            .post_json(
                AuthDomain::Session,
                "/v1/org/roles",
                &CreateRoleBody {
                    name: req.name.trim(),
                    description: req.description.as_deref(),
                    permissions: &req.permissions,
                },
            )
            .await?;
        Ok(body.into())
    }

    pub async fn delete_role(&self, role_id: &str) -> Result<(), StudioError> {
        let role_id = encode_path_segment(role_id, "role id")?;
        let path = format!("/v1/org/roles/{role_id}");
        self.delete_empty(AuthDomain::Session, &path).await
    }

    pub async fn verify_domain(&self) -> Result<AuthDomainRow, StudioError> {
        let body: DomainWire = self
            .post_empty(AuthDomain::Session, "/v1/org/domain/verify")
            .await?;
        Ok(body.into())
    }

    pub async fn list_sso(&self) -> Result<Vec<AuthSsoConnection>, StudioError> {
        let saml: SamlListBody = self
            .get_json(AuthDomain::Session, "/v1/org/sso/saml", &[])
            .await?;
        let oidc: OidcListBody = self
            .get_json(AuthDomain::Session, "/v1/org/sso/oidc", &[])
            .await?;
        let mut out: Vec<AuthSsoConnection> =
            saml.connections.into_iter().map(|s| s.into_row()).collect();
        out.extend(oidc.providers.into_iter().map(|o| o.into_row()));
        Ok(out)
    }

    pub async fn list_scim_tokens(&self) -> Result<Vec<AuthScimToken>, StudioError> {
        let body: ScimTokensBody = self
            .get_json(AuthDomain::Session, "/v1/org/scim-tokens", &[])
            .await?;
        Ok(body.scim_tokens.into_iter().map(Into::into).collect())
    }

    pub async fn create_scim_token(
        &self,
        req: &CreateScimTokenRequest,
    ) -> Result<AuthMintedScimToken, StudioError> {
        let body: MintedScimTokenWire = self
            .post_json(
                AuthDomain::Session,
                "/v1/org/scim-tokens",
                &CreateScimTokenBody {
                    name: req.name.trim(),
                    permissions: &req.permissions,
                    expires_in_secs: req.expires_in_secs,
                },
            )
            .await?;
        Ok(body.into())
    }

    pub async fn revoke_scim_token(&self, token_id: &str) -> Result<(), StudioError> {
        let token_id = encode_path_segment(token_id, "SCIM token id")?;
        let path = format!("/v1/org/scim-tokens/{token_id}");
        self.delete_empty(AuthDomain::Session, &path).await
    }

    // ── Internal Prometheus endpoint (`GET /metrics`) ─────────────────

    pub async fn metrics_summary(&self) -> Result<AuthMetricsSummary, StudioError> {
        let Some(base) = self.metrics_url.as_deref().filter(|s| !s.is_empty()) else {
            return Err(StudioError::Refused {
                reason: "No Auth Metrics URL is configured for this connection. Add the internal Prometheus listener URL in the Auth Server section.".to_string(),
            });
        };
        let url = if base.ends_with("/metrics") {
            base.to_string()
        } else {
            format!("{base}/metrics")
        };
        let resp = self.http.get(&url).send().await.map_err(transport_err)?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| StudioError::AuthService {
            status: status.as_u16(),
            code: "read_error".to_string(),
            message: e.to_string(),
        })?;
        if !status.is_success() {
            return Err(StudioError::AuthService {
                status: status.as_u16(),
                code: "metrics_error".to_string(),
                message: text,
            });
        }
        Ok(metrics::parse_summary(url, &text))
    }
}

fn encode_path_segment(raw: &str, label: &str) -> Result<String, StudioError> {
    let seg = raw.trim();
    if seg.is_empty()
        || seg == "."
        || seg == ".."
        || seg.contains(['/', '\\'])
        || seg.chars().any(char::is_whitespace)
    {
        return Err(StudioError::Refused {
            reason: format!(
                "Invalid {label}: path segment cannot be empty, '.', '..', or contain slashes or spaces."
            ),
        });
    }
    let mut out = String::with_capacity(seg.len());
    for b in seg.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(out)
}

fn transport_err(e: reqwest::Error) -> StudioError {
    StudioError::AuthService {
        status: e.status().map(|s| s.as_u16()).unwrap_or(0),
        code: "transport_error".to_string(),
        message: e.to_string(),
    }
}

fn map_http_error(status: u16, bytes: &[u8]) -> StudioError {
    let parsed = sonic_rs::from_slice::<ErrorBody>(bytes).ok();
    let code = parsed
        .as_ref()
        .and_then(|p| p.code.clone().or_else(|| p.error.clone()))
        .unwrap_or_else(|| format!("http_{status}"));
    let message = parsed
        .and_then(|p| p.detail.or(p.message))
        .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned());
    StudioError::AuthService {
        status,
        code,
        message,
    }
}
