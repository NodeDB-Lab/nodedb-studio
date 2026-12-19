//! `AuthData` implementation for `MockConnectionService`.

use async_trait::async_trait;

use crate::models::auth::{
    AuthAuditEntry, AuthAuditQuery, AuthDlqEntry, AuthDlqReplayResult, AuthDomainRow,
    AuthKeyRewrapResult, AuthMemberRow, AuthMetricsSummary, AuthMintedScimToken, AuthOrgRow,
    AuthRoleRow, AuthScimToken, AuthSsoConnection, AuthUserRow, BanUserRequest,
    CreateOidcConnectionRequest, CreateRoleRequest, CreateSamlConnectionRequest,
    CreateScimTokenRequest, DlqChannel, ImpersonateRequest, ImpersonationGrant, RlsPreviewRequest,
    RlsPreviewResult,
};
use crate::services::auth_data::AuthData;
use crate::services::error::StudioError;
use crate::services::mock::MockConnectionService;

#[async_trait(?Send)]
impl AuthData for MockConnectionService {
    async fn search_users(
        &self,
        email: Option<&str>,
        status: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<AuthUserRow>, StudioError> {
        let store = self.auth.borrow();
        let needle_email = email.map(|s| s.trim().to_lowercase()).unwrap_or_default();
        let needle_status = status.map(|s| s.trim().to_lowercase()).unwrap_or_default();
        let mut out: Vec<AuthUserRow> = store
            .users
            .iter()
            .filter(|u| {
                (needle_email.is_empty()
                    || u.email
                        .as_deref()
                        .is_some_and(|e| e.to_lowercase().contains(&needle_email))
                    || u.name
                        .as_deref()
                        .is_some_and(|n| n.to_lowercase().contains(&needle_email)))
                    && (needle_status.is_empty() || u.status.to_lowercase() == needle_status)
            })
            .cloned()
            .collect();
        if let Some(lim) = limit {
            out.truncate(lim as usize);
        }
        Ok(out)
    }

    async fn ban_user(&self, req: &BanUserRequest) -> Result<AuthUserRow, StudioError> {
        self.auth.borrow_mut().ban_user(req)
    }

    async fn unban_user(&self, user_id: &str) -> Result<AuthUserRow, StudioError> {
        self.auth.borrow_mut().unban_user(user_id)
    }

    async fn impersonate_user(
        &self,
        req: &ImpersonateRequest,
    ) -> Result<ImpersonationGrant, StudioError> {
        self.auth.borrow_mut().impersonate(req)
    }

    async fn stop_impersonating(&self) -> Result<(), StudioError> {
        self.auth.borrow_mut().impersonation = None;
        Ok(())
    }

    async fn active_impersonation(&self) -> Result<Option<ImpersonationGrant>, StudioError> {
        Ok(self.auth.borrow().impersonation.clone())
    }

    async fn revoke_member_sessions(&self, _user_id: &str) -> Result<(), StudioError> {
        Ok(())
    }

    async fn search_orgs(
        &self,
        slug: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<AuthOrgRow>, StudioError> {
        let store = self.auth.borrow();
        let needle = slug.map(|s| s.trim().to_lowercase()).unwrap_or_default();
        let mut out: Vec<AuthOrgRow> = store
            .orgs
            .iter()
            .filter(|o| needle.is_empty() || o.slug.to_lowercase().contains(&needle))
            .cloned()
            .collect();
        if let Some(lim) = limit {
            out.truncate(lim as usize);
        }
        Ok(out)
    }

    async fn org_members(&self) -> Result<Vec<AuthMemberRow>, StudioError> {
        Ok(self.auth.borrow().members.clone())
    }

    async fn list_roles(&self) -> Result<Vec<AuthRoleRow>, StudioError> {
        Ok(self.auth.borrow().roles.clone())
    }

    async fn create_role(&self, req: &CreateRoleRequest) -> Result<AuthRoleRow, StudioError> {
        Ok(self.auth.borrow_mut().create_role(req))
    }

    async fn delete_role(&self, role_id: &str) -> Result<(), StudioError> {
        self.auth.borrow_mut().roles.retain(|r| r.id != role_id);
        Ok(())
    }

    async fn verify_domain(&self) -> Result<AuthDomainRow, StudioError> {
        let mut store = self.auth.borrow_mut();
        store.domain.verified = true;
        store.domain.verified_at = Some("2026-12-18T03:30:00Z".into());
        Ok(store.domain.clone())
    }

    async fn list_sso(&self) -> Result<Vec<AuthSsoConnection>, StudioError> {
        Ok(self.auth.borrow().sso.clone())
    }

    async fn create_saml_connection(
        &self,
        req: &CreateSamlConnectionRequest,
    ) -> Result<AuthSsoConnection, StudioError> {
        Ok(self.auth.borrow_mut().create_saml_connection(req))
    }

    async fn delete_saml_connection(&self, id: &str) -> Result<(), StudioError> {
        self.auth
            .borrow_mut()
            .sso
            .retain(|c| !(c.protocol == "saml" && c.id == id));
        Ok(())
    }

    async fn create_oidc_connection(
        &self,
        req: &CreateOidcConnectionRequest,
    ) -> Result<AuthSsoConnection, StudioError> {
        Ok(self.auth.borrow_mut().create_oidc_connection(req))
    }

    async fn delete_oidc_connection(&self, slug: &str) -> Result<(), StudioError> {
        self.auth
            .borrow_mut()
            .sso
            .retain(|c| !(c.protocol == "oidc" && c.id == slug));
        Ok(())
    }

    async fn list_scim_tokens(&self) -> Result<Vec<AuthScimToken>, StudioError> {
        Ok(self.auth.borrow().scim_tokens.clone())
    }

    async fn create_scim_token(
        &self,
        req: &CreateScimTokenRequest,
    ) -> Result<AuthMintedScimToken, StudioError> {
        Ok(self.auth.borrow_mut().create_scim_token(req))
    }

    async fn revoke_scim_token(&self, token_id: &str) -> Result<(), StudioError> {
        let mut store = self.auth.borrow_mut();
        if let Some(t) = store.scim_tokens.iter_mut().find(|t| t.id == token_id) {
            t.revoked_at = Some("2026-12-18T03:30:00Z".into());
        }
        Ok(())
    }

    async fn list_dlq(
        &self,
        channel: DlqChannel,
        limit: Option<u32>,
    ) -> Result<Vec<AuthDlqEntry>, StudioError> {
        let store = self.auth.borrow();
        let mut out: Vec<AuthDlqEntry> = store
            .dlq
            .iter()
            .filter(|e| e.channel == channel.as_str())
            .cloned()
            .collect();
        if let Some(lim) = limit {
            out.truncate(lim as usize);
        }
        Ok(out)
    }

    async fn replay_dlq(
        &self,
        channel: DlqChannel,
        id: &str,
    ) -> Result<AuthDlqReplayResult, StudioError> {
        self.auth.borrow_mut().replay_dlq(channel, id)
    }

    async fn search_audit(
        &self,
        query: &AuthAuditQuery,
    ) -> Result<Vec<AuthAuditEntry>, StudioError> {
        Ok(self.auth.borrow().search_audit(query))
    }

    async fn rewrap_keys(&self) -> Result<AuthKeyRewrapResult, StudioError> {
        Ok(self.auth.borrow().rewrap_keys())
    }

    async fn metrics_summary(&self) -> Result<AuthMetricsSummary, StudioError> {
        Ok(self.auth.borrow().metrics_summary())
    }

    async fn preview_rls(&self, req: &RlsPreviewRequest) -> Result<RlsPreviewResult, StudioError> {
        Ok(self.auth.borrow().preview_rls(req))
    }
}
