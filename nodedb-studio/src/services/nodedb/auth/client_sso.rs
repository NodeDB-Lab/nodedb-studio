//! SAML 2.0 / OIDC SSO management and metrics helpers for `AuthApiClient`.

use reqwest::Method;

use crate::models::auth::{
    AuthMetricsSummary, AuthSsoConnection, CreateOidcConnectionRequest, CreateSamlConnectionRequest,
};
use crate::services::error::StudioError;
use crate::services::nodedb::auth::client::{AuthApiClient, AuthDomain};
use crate::services::nodedb::auth::dto::{
    CreateOidcBody, CreateSamlBody, OidcListBody, OidcWire, SamlListBody, SamlWire,
};
use crate::services::nodedb::auth::http_error::transport_err;
use crate::services::nodedb::auth::metrics;

impl AuthApiClient {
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

    pub async fn create_saml_connection(
        &self,
        req: &CreateSamlConnectionRequest,
    ) -> Result<AuthSsoConnection, StudioError> {
        let body: SamlWire = self
            .post_json(
                AuthDomain::Session,
                "/v1/org/sso/saml",
                &CreateSamlBody {
                    name: req.name.trim(),
                    enabled: req.enabled,
                    idp_entity_id: req.idp_entity_id.trim(),
                    idp_sso_url: req.idp_sso_url.trim(),
                    idp_certificates_pem: &req.idp_certificates_pem,
                    attribute_email: req
                        .attribute_email
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                    attribute_name: req
                        .attribute_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                },
            )
            .await?;
        Ok(body.into_row())
    }

    pub async fn delete_saml_connection(&self, id: &str) -> Result<(), StudioError> {
        let id = encode_path_segment(id, "SAML connection id")?;
        let path = format!("/v1/org/sso/saml/{id}");
        self.delete_empty(AuthDomain::Session, &path).await
    }

    pub async fn create_oidc_connection(
        &self,
        req: &CreateOidcConnectionRequest,
    ) -> Result<AuthSsoConnection, StudioError> {
        let body: OidcWire = self
            .post_json(
                AuthDomain::Session,
                "/v1/org/sso/oidc",
                &CreateOidcBody {
                    slug: req.slug.trim(),
                    display_name: req.display_name.trim(),
                    issuer: req.issuer.trim(),
                    client_id: req.client_id.trim(),
                    client_secret: req.client_secret.expose(),
                    scopes: &req.scopes,
                    use_discovery: req.use_discovery,
                    enabled: req.enabled,
                },
            )
            .await?;
        Ok(body.into_row())
    }

    pub async fn delete_oidc_connection(&self, slug: &str) -> Result<(), StudioError> {
        let slug = encode_path_segment(slug, "OIDC provider slug")?;
        let path = format!("/v1/org/sso/oidc/{slug}");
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
        let resp = self
            .request(Method::GET, &url)
            .send()
            .await
            .map_err(transport_err)?;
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

pub(super) fn encode_path_segment(raw: &str, label: &str) -> Result<String, StudioError> {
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
