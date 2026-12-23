//! `AuthData` implementation for `NodeDbConnectionService`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use nodedb_client::native::pool::PoolConfig;
use nodedb_types::protocol::AuthMethod as WireAuth;

use crate::models::auth::{
    AuthAuditEntry, AuthAuditQuery, AuthDlqEntry, AuthDlqReplayResult, AuthDomainRow,
    AuthKeyRewrapResult, AuthMemberRow, AuthMetricsSummary, AuthMintedScimToken, AuthOrgRow,
    AuthRoleRow, AuthScimToken, AuthSsoConnection, AuthUserRow, BanUserRequest,
    CreateOidcConnectionRequest, CreateRoleRequest, CreateSamlConnectionRequest,
    CreateScimTokenRequest, DlqChannel, ImpersonateRequest, ImpersonationGrant, RlsPreviewClaims,
    RlsPreviewRequest, RlsPreviewResult, RlsPreviewRow,
};
use crate::services::auth_data::AuthData;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::auth::impersonation::ActiveGrant;
use crate::services::nodedb::auth::{AuthApiClient, jwt};
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::sql::ident;

impl NodeDbConnectionService {
    fn auth_api(&self) -> Result<AuthApiClient, StudioError> {
        let session = self.session.borrow();
        let session = session.as_ref().ok_or(StudioError::NotConnected)?;
        let Some(base_url) = session.auth_url.as_deref().filter(|u| !u.trim().is_empty()) else {
            return Err(StudioError::Refused {
                reason: "No Auth Server URL is configured on this connection. Edit the connection's Auth Server section to configure nodedb-auth.".to_string(),
            });
        };
        Ok(AuthApiClient::new(
            self.auth_http.clone(),
            base_url.to_string(),
            session.auth_metrics_url.clone(),
            session.auth_operator_token.clone(),
            session.auth_session_token.clone(),
        ))
    }

    fn base_pool_config(&self) -> Result<(PoolConfig, String), StudioError> {
        let session = self.session.borrow();
        let session = session.as_ref().ok_or(StudioError::NotConnected)?;
        Ok((session.config.clone(), session.database.clone()))
    }
}

#[async_trait(?Send)]
impl AuthData for NodeDbConnectionService {
    async fn search_users(
        &self,
        email: Option<&str>,
        status: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<AuthUserRow>, StudioError> {
        self.auth_api()?.search_users(email, status, limit).await
    }

    async fn ban_user(&self, req: &BanUserRequest) -> Result<AuthUserRow, StudioError> {
        self.auth_api()?.ban_user(req).await
    }

    async fn unban_user(&self, user_id: &str) -> Result<AuthUserRow, StudioError> {
        self.auth_api()?.unban_user(user_id).await
    }

    async fn impersonate_user(
        &self,
        req: &ImpersonateRequest,
    ) -> Result<ImpersonationGrant, StudioError> {
        self.start_impersonation(self.auth_api()?, req).await
    }

    async fn stop_impersonating(&self) -> Result<(), StudioError> {
        self.end_impersonation().await
    }

    async fn active_impersonation(&self) -> Result<Option<ImpersonationGrant>, StudioError> {
        Ok(self.listed_grant().map(|a| a.grant))
    }

    async fn revoke_member_sessions(&self, user_id: &str) -> Result<(), StudioError> {
        self.auth_api()?.revoke_member_sessions(user_id).await
    }

    async fn search_orgs(
        &self,
        slug: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<AuthOrgRow>, StudioError> {
        self.auth_api()?.search_orgs(slug, limit).await
    }

    async fn org_members(&self) -> Result<Vec<AuthMemberRow>, StudioError> {
        self.auth_api()?.org_members().await
    }

    async fn list_roles(&self) -> Result<Vec<AuthRoleRow>, StudioError> {
        self.auth_api()?.list_roles().await
    }

    async fn create_role(&self, req: &CreateRoleRequest) -> Result<AuthRoleRow, StudioError> {
        self.auth_api()?.create_role(req).await
    }

    async fn delete_role(&self, role_id: &str) -> Result<(), StudioError> {
        self.auth_api()?.delete_role(role_id).await
    }

    async fn verify_domain(&self) -> Result<AuthDomainRow, StudioError> {
        self.auth_api()?.verify_domain().await
    }

    async fn list_sso(&self) -> Result<Vec<AuthSsoConnection>, StudioError> {
        self.auth_api()?.list_sso().await
    }

    async fn create_saml_connection(
        &self,
        req: &CreateSamlConnectionRequest,
    ) -> Result<AuthSsoConnection, StudioError> {
        self.auth_api()?.create_saml_connection(req).await
    }

    async fn delete_saml_connection(&self, id: &str) -> Result<(), StudioError> {
        self.auth_api()?.delete_saml_connection(id).await
    }

    async fn create_oidc_connection(
        &self,
        req: &CreateOidcConnectionRequest,
    ) -> Result<AuthSsoConnection, StudioError> {
        self.auth_api()?.create_oidc_connection(req).await
    }

    async fn delete_oidc_connection(&self, slug: &str) -> Result<(), StudioError> {
        self.auth_api()?.delete_oidc_connection(slug).await
    }

    async fn list_scim_tokens(&self) -> Result<Vec<AuthScimToken>, StudioError> {
        self.auth_api()?.list_scim_tokens().await
    }

    async fn create_scim_token(
        &self,
        req: &CreateScimTokenRequest,
    ) -> Result<AuthMintedScimToken, StudioError> {
        self.auth_api()?.create_scim_token(req).await
    }

    async fn revoke_scim_token(&self, token_id: &str) -> Result<(), StudioError> {
        self.auth_api()?.revoke_scim_token(token_id).await
    }

    async fn list_dlq(
        &self,
        channel: DlqChannel,
        limit: Option<u32>,
    ) -> Result<Vec<AuthDlqEntry>, StudioError> {
        self.auth_api()?.list_dlq(channel, limit).await
    }

    async fn replay_dlq(
        &self,
        channel: DlqChannel,
        id: &str,
    ) -> Result<AuthDlqReplayResult, StudioError> {
        self.auth_api()?.replay_dlq(channel, id).await
    }

    async fn search_audit(
        &self,
        query: &AuthAuditQuery,
    ) -> Result<Vec<AuthAuditEntry>, StudioError> {
        self.auth_api()?.search_audit(query).await
    }

    async fn rewrap_keys(&self) -> Result<AuthKeyRewrapResult, StudioError> {
        self.auth_api()?.rewrap_keys().await
    }

    async fn metrics_summary(&self) -> Result<AuthMetricsSummary, StudioError> {
        self.auth_api()?.metrics_summary().await
    }

    async fn preview_rls(&self, req: &RlsPreviewRequest) -> Result<RlsPreviewResult, StudioError> {
        // Both from one session, before any wait: the grant of this auth
        // server opens only the database of the same connection.
        let api = self.auth_api()?;
        let (base_cfg, database) = self.base_pool_config()?;
        let user = api.find_user_by_id_or_email(&req.user_id).await?;
        let target_user_id = user
            .as_ref()
            .map(|u| u.id.as_str())
            .unwrap_or(req.user_id.trim());
        // A read that failed is not an empty list: the preview says so.
        let mut warnings = Vec::new();
        let members = api.org_members().await.unwrap_or_else(|e| {
            warnings.push(format!("Roles and permissions are unknown: {e}"));
            Vec::new()
        });
        let member = members.into_iter().find(|m| m.user_id == target_user_id);
        let all_roles = api.list_roles().await.unwrap_or_else(|e| {
            warnings.push(format!("Permissions are unknown: {e}"));
            Vec::new()
        });

        let roles = member.map(|m| m.roles).unwrap_or_default();
        let mut permissions: Vec<String> = Vec::new();
        for role_name in &roles {
            if let Some(role) = all_roles.iter().find(|r| &r.name == role_name) {
                for perm in &role.permissions {
                    if !permissions.contains(perm) {
                        permissions.push(perm.clone());
                    }
                }
            }
        }

        let org_ids = req.org_id.iter().cloned().collect();
        let claims = RlsPreviewClaims {
            id: Some(target_user_id.to_string()),
            username: user
                .as_ref()
                .and_then(|u| u.email.clone().or_else(|| u.name.clone())),
            email: user.as_ref().and_then(|u| u.email.clone()),
            tenant_id: None,
            tenant_key: None,
            org_id: req.org_id.clone(),
            org_ids,
            roles,
            groups: Vec::new(),
            permissions,
            scopes: Vec::new(),
            status: user.as_ref().map(|u| u.status.clone()),
            auth_method: Some("OidcBearer".to_string()),
            auth_time: None,
            session_id: None,
            database_id: None,
            risk_score: None,
            impersonated_by: None,
            act: None,
            metadata: BTreeMap::new(),
        };
        let none_fields = claims
            .none_fields()
            .into_iter()
            .map(str::to_string)
            .collect();
        let claims_json = claims.to_pretty_json();

        if !req.execute_live {
            return Ok(RlsPreviewResult {
                claims,
                claims_json,
                none_fields,
                executed_live: false,
                columns: Vec::new(),
                rows: Vec::new(),
                audit_note: None,
                warnings,
            });
        }

        let col = ident(req.collection.trim(), "collection")?;
        let sql = format!("SELECT * FROM {col} LIMIT 25");
        let reason = req
            .audit_reason
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Studio RLS preview (audited impersonation)");
        let grant = api
            .impersonate_user(
                &ImpersonateRequest {
                    user_id: target_user_id.to_string(),
                    reason: reason.to_string(),
                    ttl_secs: Some(60),
                },
                req.user_id.clone(),
            )
            .await?;
        let (claims, claims_json, none_fields) =
            match jwt::decode_jwt_payload(grant.access_token.expose()) {
                Ok(payload) => {
                    let real = jwt::claims_from_jwt_payload(&payload, claims);
                    let missing = real.none_fields().into_iter().map(str::to_string).collect();
                    let pretty = sonic_rs::to_string_pretty(&payload)
                        .unwrap_or_else(|_| real.to_pretty_json());
                    // The token itself names the roles and permissions.
                    warnings.clear();
                    (real, pretty, missing)
                }
                Err(e) => {
                    warnings.push(format!("These are not the claims of the token: {e}"));
                    (claims, claims_json, none_fields)
                }
            };
        let preview_cfg = PoolConfig {
            auth: WireAuth::OidcBearer {
                token: grant.access_token.expose().to_string(),
                provider: None,
            },
            max_size: 1,
            database: Some(database),
            ..base_cfg
        };
        let query_res = {
            let transient = NativeClient::new(preview_cfg);
            transient.query(&sql).await
        };
        // End the short-lived session whatever the query answered.
        let session_id = grant.session_id.clone();
        let ended = self.end_or_keep(ActiveGrant::new(grant, api)).await;
        let closing = match &ended {
            Ok(()) => "was closed immediately".to_string(),
            Err(e) => {
                warnings.push(format!(
                    "Impersonation session {session_id} is still open: {e}. It ends by itself within 60 seconds."
                ));
                "was not closed".to_string()
            }
        };

        let result = match (query_res, ended) {
            (Ok(result), _) => result,
            (Err(e), Ok(())) => return Err(e.into()),
            (Err(e), Err(_)) => {
                return Err(StudioError::Refused {
                    reason: format!("The preview failed: {e}. {}", warnings.join(" ")),
                });
            }
        };
        let rows = result
            .rows
            .iter()
            .map(|r| RlsPreviewRow {
                cells: r.iter().map(ToString::to_string).collect(),
            })
            .collect();
        Ok(RlsPreviewResult {
            claims,
            claims_json,
            none_fields,
            executed_live: true,
            columns: result.columns,
            rows,
            audit_note: Some(format!(
                "Audited impersonation session {} executed `{sql}` and {closing}.",
                session_id
            )),
            warnings,
        })
    }
}
