//! Where the `nodedb-auth` bearer tokens of a saved connection are kept: the
//! OS keychain when its box is checked, else this run's memory. Never
//! `connections.json`.

use crate::models::admin::password::Secret;
use crate::state::connections_registry::SavedConnection;

/// Keychain account kind for the `nodedb-auth` operator bearer token.
pub(in crate::services::nodedb) const AUTH_OPERATOR_KIND: &str = "auth_operator_token";
/// Keychain account kind for the `nodedb-auth` session bearer token.
pub(in crate::services::nodedb) const AUTH_SESSION_KIND: &str = "auth_session_token";

/// Keychain account string for a token bound to `auth_url`.
pub(in crate::services::nodedb) fn auth_secret_key(
    kind: &str,
    auth_url: Option<&str>,
) -> Option<String> {
    let url = auth_url?.trim().trim_end_matches('/').to_lowercase();
    if url.is_empty() {
        return None;
    }
    let tls = url.starts_with("https://");
    sonic_rs::to_string(&(kind, "", url, 0u16, tls)).ok()
}

/// The accounts `entry` files in the keychain: none with its box unchecked.
fn filed(entry: &SavedConnection) -> Vec<String> {
    if !entry.keychain {
        return Vec::new();
    }
    [AUTH_OPERATOR_KIND, AUTH_SESSION_KIND]
        .into_iter()
        .filter_map(|kind| auth_secret_key(kind, entry.auth_url.as_deref()))
        .collect()
}

/// What a save does to the auth tokens in the keychain.
#[derive(Debug, Default, PartialEq, Eq)]
pub(in crate::services::nodedb) struct AuthPlan {
    /// The accounts and the tokens to store.
    pub set: Vec<(String, Secret)>,
    /// Accounts the old entry filed and nothing uses now.
    pub release: Vec<String>,
}

/// `old` is the entry `new` replaces, `others` the rest of the saved list.
pub(in crate::services::nodedb) fn auth_plan(
    old: Option<&SavedConnection>,
    new: &SavedConnection,
    others: &[SavedConnection],
    tokens: &[(String, Secret)],
) -> AuthPlan {
    let kept: Vec<String> = others.iter().chain([new]).flat_map(filed).collect();
    AuthPlan {
        set: if new.keychain {
            tokens.to_vec()
        } else {
            Vec::new()
        },
        release: old
            .map(filed)
            .unwrap_or_default()
            .into_iter()
            .filter(|key| !kept.contains(key))
            .collect(),
    }
}
