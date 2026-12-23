//! Where the `nodedb-auth` bearer tokens of a saved connection are kept: the
//! OS keychain when its box is checked, else this run's memory. Never
//! `connections.json`.

use crate::models::admin::password::Secret;
use crate::state::connections_registry::SavedConnection;

/// Keychain account kind for the `nodedb-auth` operator bearer token.
pub(in crate::services::nodedb) const AUTH_OPERATOR_KIND: &str = "auth_operator_token";
/// Keychain account kind for the `nodedb-auth` session bearer token.
pub(in crate::services::nodedb) const AUTH_SESSION_KIND: &str = "auth_session_token";

/// Keychain account of a token of `entry`: the kind, the auth URL and when
/// the connection was made, which no edit changes. Two connections to one
/// auth server can act for two organizations, so they share no token.
pub(in crate::services::nodedb) fn auth_secret_key(
    kind: &str,
    entry: &SavedConnection,
) -> Option<String> {
    let url = entry.auth_url.as_deref()?;
    let url = url.trim().trim_end_matches('/').to_lowercase();
    (!url.is_empty())
        .then(|| sonic_rs::to_string(&(kind, url, entry.created)).ok())
        .flatten()
}

/// `tokens`, by kind, under the accounts `entry` files them in. Empty with
/// its box unchecked.
pub(in crate::services::nodedb) fn to_file(
    entry: &SavedConnection,
    tokens: &[(&'static str, Secret)],
) -> Vec<(String, Secret)> {
    tokens
        .iter()
        .filter(|_| entry.keychain)
        .filter_map(|(kind, token)| Some((auth_secret_key(kind, entry)?, token.clone())))
        .collect()
}

/// The accounts `entry` files its tokens in. None with its box unchecked.
pub(in crate::services::nodedb) fn filed_accounts(entry: &SavedConnection) -> Vec<String> {
    [AUTH_OPERATOR_KIND, AUTH_SESSION_KIND]
        .into_iter()
        .filter(|_| entry.keychain)
        .filter_map(|kind| auth_secret_key(kind, entry))
        .collect()
}

/// The accounts `old` files that `new`, the entry that replaces it, does not.
pub(in crate::services::nodedb) fn to_release(
    old: Option<&SavedConnection>,
    new: &SavedConnection,
) -> Vec<String> {
    let kept = filed_accounts(new);
    let mut release = old.map(filed_accounts).unwrap_or_default();
    release.retain(|key| !kept.contains(key));
    release
}
