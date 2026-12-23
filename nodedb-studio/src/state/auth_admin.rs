//! Live UI state for the optional `nodedb-auth` Administration tabs.

use dioxus::prelude::*;

use crate::models::admin::password::Secret;
use crate::models::auth::{AuthKeyRewrapResult, AuthMintedScimToken, DlqChannel, RlsPreviewResult};
use crate::state::events::feeds::Notice;

/// A time limit typed in seconds. Blank is no limit. Any other text that is
/// not a whole number of seconds is an error, never "no limit".
pub fn parse_secs(text: &str, what: &str) -> Result<Option<u64>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    match text.parse::<u64>() {
        Ok(secs) if secs > 0 => Ok(Some(secs)),
        Ok(_) | Err(_) => Err(format!(
            "{what} must be a whole number of seconds, 1 or more. `{text}` is not."
        )),
    }
}

/// The SCIM token just minted, after the name of its connection. The server shows it once, so it stays at the
/// app root until the user dismisses it: also past a page change, a database
/// pick or a reconnect.
#[derive(Clone, Copy)]
pub struct MintedScim(pub Signal<Option<(String, AuthMintedScimToken)>>);

/// The SAML form. It outlives its page, because the task that sends it does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SamlForm {
    pub name: String,
    pub entity_id: String,
    pub sso_url: String,
    pub cert_pem: String,
    pub email_attr: String,
}

/// The OIDC form, as `SamlForm`. `Debug` redacts the client secret.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OidcForm {
    pub slug: String,
    pub display_name: String,
    pub issuer: String,
    pub client_id: String,
    pub client_secret: Secret,
    pub scopes: String,
}

/// State for `AdminTab::AuthUsers`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthUsersUi {
    pub search_email: String,
    pub status_filter: String,
    pub selected_user_id: Option<String>,
    pub ban_reason: String,
    pub ban_duration_secs: String,
    pub impersonate_reason: String,
    pub impersonate_ttl_secs: String,
    pub notice: Option<Notice>,
    pub busy: bool,
    pub epoch: u64,
}

/// State for `AdminTab::AuthOrgs`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthOrgsUi {
    pub slug_filter: String,
    pub new_role_name: String,
    pub new_role_desc: String,
    pub new_role_perms: String,
    pub new_scim_name: String,
    pub new_scim_perms: String,
    pub new_scim_ttl_secs: String,
    pub saml: SamlForm,
    pub oidc: OidcForm,
    pub notice: Option<Notice>,
    pub busy: bool,
    pub epoch: u64,
}

/// State for `AdminTab::AuthOps`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthOpsUi {
    pub channel: DlqChannel,
    pub audit_org_id: String,
    pub audit_actor_id: String,
    pub audit_action: String,
    pub last_rewrap: Option<AuthKeyRewrapResult>,
    pub notice: Option<Notice>,
    pub busy: bool,
    pub epoch: u64,
}

impl Default for AuthOpsUi {
    fn default() -> Self {
        Self {
            channel: DlqChannel::Email,
            audit_org_id: String::new(),
            audit_actor_id: String::new(),
            audit_action: String::new(),
            last_rewrap: None,
            notice: None,
            busy: false,
            epoch: 0,
        }
    }
}

/// State for `AdminTab::AuthRlsPreview`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuthRlsUi {
    pub user_id: String,
    pub org_id: String,
    pub collection: String,
    pub audit_reason: String,
    pub last_result: Option<RlsPreviewResult>,
    pub notice: Option<Notice>,
    pub busy: bool,
    pub epoch: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_limit_studio_cannot_read_is_never_no_limit() {
        assert_eq!(parse_secs("  ", "TTL"), Ok(None));
        assert_eq!(parse_secs(" 3600 ", "TTL"), Ok(Some(3600)));
        for bad in ["90d", "0", "-1", "1.5", "1 000"] {
            let e = parse_secs(bad, "TTL").expect_err(bad);
            assert!(e.contains(bad) && e.starts_with("TTL"), "{e}");
        }
    }

    #[test]
    fn the_oidc_form_never_prints_its_secret() {
        let form = OidcForm {
            client_secret: Secret::new("zz-oidc-1"),
            ..OidcForm::default()
        };
        assert!(!format!("{form:?}").contains("zz-oidc-1"));
    }
}
