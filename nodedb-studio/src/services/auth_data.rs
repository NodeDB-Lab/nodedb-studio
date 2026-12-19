//! Backend seam trait for the optional `nodedb-auth` service.

use async_trait::async_trait;

use crate::models::auth::{
    AuthAuditEntry, AuthAuditQuery, AuthDlqEntry, AuthDlqReplayResult, AuthDomainRow,
    AuthKeyRewrapResult, AuthMemberRow, AuthMetricsSummary, AuthMintedScimToken, AuthOrgRow,
    AuthRoleRow, AuthScimToken, AuthSsoConnection, AuthUserRow, BanUserRequest,
    CreateOidcConnectionRequest, CreateRoleRequest, CreateSamlConnectionRequest,
    CreateScimTokenRequest, DlqChannel, ImpersonateRequest, ImpersonationGrant, RlsPreviewRequest,
    RlsPreviewResult,
};
use crate::services::error::StudioError;

/// Async seam for `nodedb-auth` operator, organization/RBAC/SSO/SCIM,
/// operations/DLQ/metrics, and exact `$auth.*` RLS preview workflows.
///
/// The real implementation strictly separates credentials:
/// - `operator_token` for `/v1/operator/*`
/// - `session_token` for `/v1/org/*` and `/v1/me/*`
/// - internal `metrics_url` for `GET /metrics` (no bearer token sent)
#[async_trait(?Send)]
pub trait AuthData {
    // ── Users & Sessions ──────────────────────────────────────────────
    async fn search_users(
        &self,
        email: Option<&str>,
        status: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<AuthUserRow>, StudioError>;

    async fn ban_user(&self, req: &BanUserRequest) -> Result<AuthUserRow, StudioError>;

    async fn unban_user(&self, user_id: &str) -> Result<AuthUserRow, StudioError>;

    async fn impersonate_user(
        &self,
        req: &ImpersonateRequest,
    ) -> Result<ImpersonationGrant, StudioError>;

    async fn stop_impersonating(&self) -> Result<(), StudioError>;

    async fn active_impersonation(&self) -> Result<Option<ImpersonationGrant>, StudioError>;

    async fn revoke_member_sessions(&self, user_id: &str) -> Result<(), StudioError>;

    // ── Orgs / RBAC / Domains / SSO / SCIM ────────────────────────────
    async fn search_orgs(
        &self,
        slug: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<AuthOrgRow>, StudioError>;

    async fn org_members(&self) -> Result<Vec<AuthMemberRow>, StudioError>;

    async fn list_roles(&self) -> Result<Vec<AuthRoleRow>, StudioError>;

    async fn create_role(&self, req: &CreateRoleRequest) -> Result<AuthRoleRow, StudioError>;

    async fn delete_role(&self, role_id: &str) -> Result<(), StudioError>;

    async fn verify_domain(&self) -> Result<AuthDomainRow, StudioError>;

    async fn list_sso(&self) -> Result<Vec<AuthSsoConnection>, StudioError>;

    async fn create_saml_connection(
        &self,
        req: &CreateSamlConnectionRequest,
    ) -> Result<AuthSsoConnection, StudioError>;

    async fn delete_saml_connection(&self, id: &str) -> Result<(), StudioError>;

    async fn create_oidc_connection(
        &self,
        req: &CreateOidcConnectionRequest,
    ) -> Result<AuthSsoConnection, StudioError>;

    async fn delete_oidc_connection(&self, slug: &str) -> Result<(), StudioError>;

    async fn list_scim_tokens(&self) -> Result<Vec<AuthScimToken>, StudioError>;

    async fn create_scim_token(
        &self,
        req: &CreateScimTokenRequest,
    ) -> Result<AuthMintedScimToken, StudioError>;

    async fn revoke_scim_token(&self, token_id: &str) -> Result<(), StudioError>;

    // ── Ops / DLQ / Audit / KEK / Metrics ─────────────────────────────
    async fn list_dlq(
        &self,
        channel: DlqChannel,
        limit: Option<u32>,
    ) -> Result<Vec<AuthDlqEntry>, StudioError>;

    async fn replay_dlq(
        &self,
        channel: DlqChannel,
        id: &str,
    ) -> Result<AuthDlqReplayResult, StudioError>;

    async fn search_audit(
        &self,
        query: &AuthAuditQuery,
    ) -> Result<Vec<AuthAuditEntry>, StudioError>;

    async fn rewrap_keys(&self) -> Result<AuthKeyRewrapResult, StudioError>;

    async fn metrics_summary(&self) -> Result<AuthMetricsSummary, StudioError>;

    // ── RLS Preview ───────────────────────────────────────────────────
    /// Builds exact `$auth.*` claim JSON from user + org + roles/permissions.
    ///
    /// When `req.execute_live` is `true` (explicit user trigger only), runs an
    /// audited impersonated `SELECT * FROM <collection> LIMIT 25` via a
    /// transient bearer `nodedb-client` connection and closes it immediately.
    async fn preview_rls(&self, req: &RlsPreviewRequest) -> Result<RlsPreviewResult, StudioError>;
}
