//! Live UI state for the optional `nodedb-auth` Administration tabs.

use crate::models::auth::{AuthKeyRewrapResult, DlqChannel, RlsPreviewResult};
use crate::state::events::feeds::Notice;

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
