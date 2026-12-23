//! Saved connections on disk, and their secrets in the OS keychain.
//!
//! `connections.json` holds names, targets, user names and flags, never a
//! secret. A password or token is filed in the keychain under the service
//! `nodedb-studio` and an account string made of what it opens: the auth
//! kind, the user name and the target. A rename moves nothing. An edit that
//! points an entry at another host or user finds no secret there, and the
//! user types it again.
//!
//! `NodeDbConnectionService::default()` has no disk and no keychain. Only
//! `with_keychain` builds the persistent one.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::models::admin::password::Secret;
use crate::models::connections::{
    AuthMethod, ConnStatus, ConnectionDraft, ConnectionTarget, Observation,
};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::auth::tokens::{
    AUTH_OPERATOR_KIND, AUTH_SESSION_KIND, auth_secret_key, filed_accounts, to_file, to_release,
};
use crate::state::connections_registry::{Credentials, SavedConnection};
use crate::state::persist::{CONNECTIONS, PersistError, PersistMode, config_dir};

const SERVICE: &str = "nodedb-studio";

/// The keychain account of the secret that signs in as `username` to
/// `target` with `auth`. `None` when the connection has no secret to file.
/// A token belongs to no user name. The host ignores case. TLS is part of
/// the key: a password filed for a TLS connection never goes out in clear
/// text to the same host with TLS off.
pub(super) fn secret_key(
    auth: AuthMethod,
    username: &str,
    target: &ConnectionTarget,
    tls: bool,
) -> Option<String> {
    let ConnectionTarget::Origin { host, port } = target else {
        return None;
    };
    let (kind, user) = match auth {
        AuthMethod::UserPassword => ("password", username.trim()),
        AuthMethod::Token => ("token", ""),
        AuthMethod::SystemCredentials => return None,
    };
    // A JSON array keeps the parts apart whatever characters they hold.
    sonic_rs::to_string(&(kind, user, host.trim().to_lowercase(), port, tls)).ok()
}

/// The key of a saved entry, as a connect without a typed user name uses it.
fn entry_key(entry: &SavedConnection) -> Option<String> {
    secret_key(
        entry.auth,
        &entry.credentials().username,
        &entry.target,
        entry.tls.required,
    )
}

// The real keychain. Each call can block, and macOS can wait on a dialog:
// run them off the UI thread.
fn os_get(service: &str, key: &str) -> Result<Option<String>, keyring::Error> {
    match keyring::Entry::new(service, key)?.get_password() {
        Ok(secret) => Ok(Some(secret)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e),
    }
}

fn os_set(service: &str, key: &str, secret: &str) -> Result<(), keyring::Error> {
    keyring::Entry::new(service, key)?.set_password(secret)
}

fn os_delete(service: &str, key: &str) -> Result<(), keyring::Error> {
    match keyring::Entry::new(service, key)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Where secrets go. The tests use `Fake`.
#[derive(Clone)]
pub(super) enum Vault {
    Os,
    #[cfg(test)]
    Fake(std::sync::Arc<Fake>),
}

/// An in-memory keychain, by account. `refuse` makes every call fail as a
/// locked keychain does. `missing` fails as a computer with no keychain
/// service does.
#[cfg(test)]
#[derive(Default)]
pub(super) struct Fake {
    pub items: std::sync::Mutex<std::collections::HashMap<String, String>>,
    pub refuse: std::sync::atomic::AtomicBool,
    pub missing: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
impl Fake {
    fn check(&self) -> Result<(), keyring::Error> {
        use std::sync::atomic::Ordering::SeqCst;
        if self.missing.load(SeqCst) {
            return Err(keyring::Error::NoDefaultStore);
        }
        if self.refuse.load(SeqCst) {
            return Err(keyring::Error::NoStorageAccess(
                "the keychain is locked".into(),
            ));
        }
        Ok(())
    }
}

impl Vault {
    fn get(&self, key: &str) -> Result<Option<String>, keyring::Error> {
        match self {
            Vault::Os => os_get(SERVICE, key),
            #[cfg(test)]
            Vault::Fake(f) => f
                .check()
                .map(|()| f.items.lock().ok().and_then(|m| m.get(key).cloned())),
        }
    }

    fn set(&self, key: &str, secret: &str) -> Result<(), keyring::Error> {
        match self {
            Vault::Os => os_set(SERVICE, key, secret),
            #[cfg(test)]
            Vault::Fake(f) => f.check().map(|()| {
                if let Ok(mut m) = f.items.lock() {
                    m.insert(key.to_string(), secret.to_string());
                }
            }),
        }
    }

    fn delete(&self, key: &str) -> Result<(), keyring::Error> {
        match self {
            Vault::Os => os_delete(SERVICE, key),
            #[cfg(test)]
            Vault::Fake(f) => f.check().map(|()| {
                if let Ok(mut m) = f.items.lock() {
                    m.remove(key);
                }
            }),
        }
    }
}

/// Where the file and the keychain are. A service without one is memory
/// only.
#[derive(Clone)]
pub(super) struct Persist {
    /// `None` when the OS names no per-user config directory.
    dir: Option<PathBuf>,
    vault: Vault,
}

impl Persist {
    pub(super) fn dir(&self) -> Result<&Path, StudioError> {
        self.dir
            .as_deref()
            .ok_or_else(|| unreadable(CONNECTIONS_FILE, PersistError::NoConfigDir))
    }
}

/// The document `connections.json` holds.
#[derive(Serialize, Deserialize)]
struct File {
    connections: Vec<SavedConnection>,
}

/// What the user knows `connections.json` as.
const CONNECTIONS_FILE: &str = "saved connections";

/// Studio cannot read `file`, so it will not write it either.
pub(super) fn unreadable(file: &str, e: PersistError) -> StudioError {
    let why = match e {
        PersistError::NoConfigDir => {
            "Studio finds no per-user config folder, so it saves nothing. Set HOME (or APPDATA \
             on Windows) and restart Studio."
                .to_string()
        }
        PersistError::Parse { path, source } => format!(
            "{} cannot be read by this version of Studio, or is damaged ({source}). Studio \
             saves nothing, so the file stays as it is. Restore it or move it away, then \
             restart Studio.{}",
            path.display(),
            if file == CONNECTIONS_FILE {
                " A connection made again does not find its old saved queries and dashboards."
            } else {
                ""
            }
        ),
        other => format!(
            "{other}. Studio saves nothing until the file can be read. Restart Studio once it \
             can."
        ),
    };
    StudioError::Refused {
        reason: format!("Studio cannot use its {file}: {why}"),
    }
}

/// The keychain's own words for `e`, and the way out. The crate starts its
/// store once per process and keeps the error, so with no Secret Service a
/// retry cannot work: the way out is to start one and restart Studio.
fn keychain_why(e: &keyring::Error, way_out: &str) -> String {
    match e {
        keyring::Error::NoDefaultStore => "No keychain service is running. Start a Secret Service \
             (GNOME Keyring or KWallet) and restart Studio, or uncheck Save in keychain."
            .to_string(),
        // The crate's error text names the failure, never the secret.
        other => format!("The keychain refused: {other}. {way_out}"),
    }
}

fn keychain_refused(prefix: &str, e: &keyring::Error, way_out: &str) -> StudioError {
    StudioError::Refused {
        reason: format!("{prefix}{}", keychain_why(e, way_out)),
    }
}

/// What a save does to the keychain.
// No `Debug` over a secret: `Secret` redacts its own.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Plan {
    /// The account and the secret to store.
    set: Option<(String, Secret)>,
    /// An account the entry filed before and no longer uses: its box is
    /// unchecked, or it points elsewhere. Another checked entry with the
    /// same key keeps it.
    release: Option<String>,
}

/// The keychain work a save of `new` needs. `old` is the entry it
/// replaces, `others` the other entries of the saved list. `secret` is what
/// to store: the typed one, else the one this run remembers.
fn plan(
    old: Option<&SavedConnection>,
    new: &SavedConnection,
    others: &[SavedConnection],
    secret: Option<&str>,
) -> Plan {
    let new_key = entry_key(new);
    let set = match (&new_key, secret) {
        (Some(k), Some(s)) if new.keychain => Some((k.clone(), Secret::new(s))),
        _ => None,
    };
    let in_use = |k: &str| {
        others
            .iter()
            .any(|o| o.keychain && entry_key(o).as_deref() == Some(k))
    };
    // The entry owns the item its old self filed.
    let release = old
        .filter(|o| o.keychain)
        .and_then(entry_key)
        .filter(|k| !new.keychain || Some(k) != new_key.as_ref())
        .filter(|k| !in_use(k));
    Plan { set, release }
}

/// Read the list from the file. A missing file is an empty list. A file that
/// cannot be read or parsed is an error: nothing is written over it.
fn read_list(dir: &Path) -> Result<Vec<SavedConnection>, StudioError> {
    let file: Option<File> = CONNECTIONS
        .read_in(dir)
        .map_err(|e| unreadable(CONNECTIONS_FILE, e))?;
    let mut list = file.map(|f| f.connections).unwrap_or_default();
    // An older Studio could make two in one second. Saved queries are filed
    // by this, so no two entries share it.
    let mut made = HashSet::new();
    for c in &mut list {
        while !made.insert(c.created) {
            c.created += 1;
        }
    }
    let mut names = HashSet::new();
    if let Some(twice) = list.iter().find(|c| !names.insert(c.name.as_str())) {
        return Err(StudioError::Refused {
            reason: format!(
                "Two saved connections are named `{}` in connections.json. Studio saves \
                 nothing until the file is fixed. Fix the file and restart Studio.",
                twice.name
            ),
        });
    }
    Ok(list)
}

fn write_list(
    dir: &Path,
    list: Vec<SavedConnection>,
) -> Result<Vec<SavedConnection>, PersistError> {
    let file = File { connections: list };
    CONNECTIONS.write_in(dir, &file)?;
    Ok(file.connections)
}

/// One save, as the blocking closure runs it.
struct Save {
    draft: ConnectionDraft,
    replacing: Option<String>,
    /// To file in the keychain: the typed secret, else the one this run
    /// remembers.
    secret: Option<String>,
    /// The auth tokens to file, by kind.
    auth_tokens: Vec<(&'static str, Secret)>,
    now: i64,
}

/// What a save wrote: the file's list and the entry the save made.
struct Written {
    list: Vec<SavedConnection>,
    entry: SavedConnection,
    /// The save stands, and the keychain still holds the old secret.
    warning: Option<String>,
}

/// Store the new secret, write the file, then release the old secret. Runs
/// off the UI thread. The file is the truth: it is locked and read again for
/// the write, so what another Studio window added meanwhile stays.
fn commit(vault: &Vault, dir: &Path, save: &Save) -> Result<Written, StudioError> {
    let Save {
        draft,
        replacing,
        secret,
        auth_tokens,
        now,
    } = save;
    let replacing = replacing.as_deref();
    let off = "Uncheck \"Save in keychain\" to save without it.";
    let mut list = read_list(dir)?;
    let old = replacing.and_then(|n| list.iter().find(|c| c.name == n).cloned());
    let entry = apply(&mut list, draft, replacing, *now)?;
    let others: Vec<_> = list
        .iter()
        .filter(|c| c.name != entry.name)
        .cloned()
        .collect();
    let plan = plan(old.as_ref(), &entry, &others, secret.as_deref());
    let filed = to_file(&entry, auth_tokens);
    for (key, secret) in plan.set.iter().chain(&filed) {
        vault
            .set(key, secret.expose())
            .map_err(|e| keychain_refused("The connection was not saved. ", &e, off))?;
    }
    // The store can wait on the user: read the file again.
    let held = if plan.set.is_some() {
        " The keychain already holds the new password."
    } else if !filed.is_empty() {
        " The keychain already holds the new auth token."
    } else {
        ""
    };
    let not_saved = |e: &dyn std::fmt::Display| StudioError::Refused {
        reason: format!("The connection was not saved: {e}.{held}"),
    };
    let _lock = CONNECTIONS.lock_in(dir).map_err(|e| not_saved(&e))?;
    let mut list = read_list(dir).map_err(|e| not_saved(&e))?;
    let before = list.clone();
    let entry = apply(&mut list, draft, replacing, *now).map_err(|e| not_saved(&e))?;
    // What to release follows this list: another window can have saved an
    // entry that uses the old password while the keychain waited.
    let old = replacing.and_then(|n| before.iter().find(|c| c.name == n));
    let others: Vec<_> = list
        .iter()
        .filter(|c| c.name != entry.name)
        .cloned()
        .collect();
    let release = self::plan(old, &entry, &others, None).release;
    let auth_release = to_release(old, &entry);
    // A new entry is numbered after the newest one, so another window's save
    // moves its accounts.
    let now_filed = to_file(&entry, auth_tokens);
    if now_filed != filed {
        for (key, secret) in &now_filed {
            vault
                .set(key, secret.expose())
                .map_err(|e| keychain_refused("The connection was not saved. ", &e, off))?;
        }
        // Another window's new entry can have taken the number, and the account.
        let taken: Vec<_> = others.iter().flat_map(filed_accounts).collect();
        for (key, _) in filed.iter().filter(|(key, _)| !taken.contains(key)) {
            if let Err(e) = vault.delete(key) {
                tracing::warn!("an unused auth token stays in the keychain: {e}");
            }
        }
    }
    let list = write_list(dir, list).map_err(|e| not_saved(&e))?;
    // Every item is tried: one that stays does not keep the next.
    let releases = release.iter().map(|key| ("password", key));
    let releases = releases.chain(auth_release.iter().map(|key| ("auth token", key)));
    let kept: Vec<_> = releases
        .filter_map(|(what, key)| Some((what, vault.delete(key).err()?)))
        .collect();
    let warning = kept.first().map(|(what, e)| {
        format!(
            "The connection was saved, but the keychain still holds the old {what}: {e}. \
             Remove the `nodedb-studio` item for it in your keychain app."
        )
    });
    Ok(Written {
        list,
        entry,
        warning,
    })
}

/// Write what a connect saw of `name`: its last use and observation. An
/// entry another window removed or renamed is skipped.
fn commit_seen(
    dir: &Path,
    name: &str,
    seen: (i64, Option<Observation>),
) -> Result<Vec<SavedConnection>, StudioError> {
    let refused = |e: PersistError| StudioError::Refused {
        reason: e.to_string(),
    };
    let _lock = CONNECTIONS.lock_in(dir).map_err(refused)?;
    let mut list = read_list(dir)?;
    if let Some(entry) = list.iter_mut().find(|c| c.name == name) {
        (entry.last_used, entry.observation) = seen;
        return write_list(dir, list).map_err(refused);
    }
    Ok(list)
}

/// Apply a save to `list`: add the entry, or edit the one `replacing` names.
fn apply(
    list: &mut Vec<SavedConnection>,
    draft: &ConnectionDraft,
    replacing: Option<&str>,
    now: i64,
) -> Result<SavedConnection, StudioError> {
    if list
        .iter()
        .any(|c| c.name == draft.name && replacing != Some(c.name.as_str()))
    {
        return Err(StudioError::NameTaken(draft.name.clone()));
    }
    match replacing {
        Some(old) => {
            let entry = list
                .iter_mut()
                .find(|c| c.name == old)
                .ok_or_else(|| StudioError::UnknownConnection(old.to_string()))?;
            entry.apply_draft(draft);
            Ok(entry.clone())
        }
        None => {
            // Unique, as in `read_list`.
            let newest = list.iter().map(|c| c.created).max();
            let created = newest.map_or(now, |at| now.max(at + 1));
            let entry = SavedConnection {
                name: draft.name.clone(),
                description: String::new(),
                target: draft.target.clone(),
                database: draft.database.clone(),
                auth: draft.auth,
                username: draft.username.clone(),
                keychain: draft.keychain,
                tls: draft.tls.clone(),
                status: ConnStatus::NotConnected,
                last_used: now,
                created,
                observation: None,
                profile: None,
                auth_url: draft.auth_url.clone(),
                auth_metrics_url: draft.auth_metrics_url.clone(),
            };
            list.push(entry.clone());
            Ok(entry)
        }
    }
}

/// Marks the disk as busy until dropped, also when the future is dropped.
struct Slot<'a>(&'a Cell<bool>);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

pub(super) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, StudioError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| StudioError::Refused {
            reason: "The task stopped before it answered. Try again.".to_string(),
        })
}

impl NodeDbConnectionService {
    /// The service the app runs on: connections in `connections.json` of the
    /// per-user config directory and secrets in the OS keychain. `Off`
    /// gives the memory-only service.
    pub fn with_keychain(mode: PersistMode) -> Self {
        let mut svc = Self::default();
        if mode == PersistMode::On {
            let dir = config_dir()
                .inspect_err(|e| tracing::warn!("nodedb-studio: {e}"))
                .ok();
            svc.persist = Some(Persist {
                dir,
                vault: Vault::Os,
            });
        }
        svc
    }

    /// A persistent service on `dir` and a fake keychain, for the tests.
    #[cfg(test)]
    pub(super) fn persistent_in(dir: PathBuf, vault: Vault) -> Self {
        let mut svc = Self::default();
        svc.persist = Some(Persist {
            dir: Some(dir),
            vault,
        });
        svc
    }

    /// Read the file once. A missing file is an empty list. A file that
    /// cannot be read or parsed is an error, and the next call reads it
    /// again: the list stays unloaded, so a save cannot overwrite it.
    pub(super) fn ensure_loaded(&self) -> Result<(), StudioError> {
        let Some(persist) = &self.persist else {
            return Ok(());
        };
        if self.loaded.get() {
            return Ok(());
        }
        let mut list = read_list(persist.dir()?)?;
        // Nothing is connected at start, whatever the file says.
        for c in &mut list {
            c.status = ConnStatus::NotConnected;
        }
        *self.saved.borrow_mut() = list;
        self.loaded.set(true);
        Ok(())
    }

    fn slot(&self) -> Option<Slot<'_>> {
        (!self.writing.replace(true)).then_some(Slot(&self.writing))
    }

    pub(super) async fn save(
        &self,
        draft: ConnectionDraft,
        creds: Credentials,
        replacing: Option<String>,
    ) -> Result<SavedConnection, StudioError> {
        if let Some(reason) = draft.leak() {
            return Err(StudioError::Refused {
                reason: reason.to_string(),
            });
        }
        self.ensure_loaded()?;
        let _slot = self.slot().ok_or_else(|| StudioError::Refused {
            reason: "Another save is still running. Try again in a moment.".to_string(),
        })?;
        let now = crate::models::format::now_epoch();
        let typed = creds.password.as_deref().filter(|s| !s.is_empty());
        let mut entry = apply(
            &mut self.saved.borrow().clone(),
            &draft,
            replacing.as_deref(),
            now,
        )?;
        let key = entry_key(&entry);
        // Nothing typed and the box checked: file what this run remembers.
        let remembered = key
            .as_ref()
            .and_then(|k| self.secrets.borrow().get(k).cloned());
        let secret = typed.map(str::to_string).or(remembered);
        // Typed, else what this run remembers, as for the password.
        let auth_tokens: Vec<(&'static str, Secret)> = [
            (AUTH_OPERATOR_KIND, creds.auth_operator_token),
            (AUTH_SESSION_KIND, creds.auth_session_token),
        ]
        .into_iter()
        .filter_map(|(kind, typed)| {
            let key = auth_secret_key(kind, &entry)?;
            let token = typed
                .filter(|t| !t.is_empty())
                .or_else(|| self.auth_secrets.borrow().get(&key).cloned())?;
            Some((kind, token))
        })
        .collect();
        let mut warning = None;
        if let Some(persist) = &self.persist {
            let save = Save {
                draft,
                replacing: replacing.clone(),
                secret: secret.clone(),
                auth_tokens: auth_tokens.clone(),
                now,
            };
            let (vault, dir) = (persist.vault.clone(), persist.dir()?.to_owned());
            // The list changes only once everything is stored.
            let written = blocking(move || commit(&vault, &dir, &save)).await??;
            entry = written.entry.clone();
            warning = written.warning.clone();
            self.adopt(
                written.list,
                replacing.as_deref().map(|o| (o, entry.name.as_str())),
            );
            entry = self.find(&entry.name).unwrap_or(entry);
        } else {
            entry = apply(
                &mut self.saved.borrow_mut(),
                &draft,
                replacing.as_deref(),
                now,
            )?;
        }
        if let (Some(secret), Some(key)) = (secret, key) {
            let mut secrets = self.secrets.borrow_mut();
            if self.persist.is_some() && entry.keychain {
                // The keychain holds it. A run-only copy would outlive an edit there.
                secrets.remove(&key);
            } else if typed.is_some() {
                secrets.insert(key, secret);
            }
        }
        for (kind, token) in auth_tokens {
            let Some(key) = auth_secret_key(kind, &entry) else {
                continue;
            };
            let mut run_only = self.auth_secrets.borrow_mut();
            if self.persist.is_some() && entry.keychain {
                run_only.remove(&key);
            } else {
                run_only.insert(key, token);
            }
        }
        match warning {
            Some(reason) => Err(StudioError::Refused { reason }),
            None => Ok(entry),
        }
    }

    fn find(&self, name: &str) -> Option<SavedConnection> {
        self.saved.borrow().iter().find(|c| c.name == name).cloned()
    }

    /// Make the list what the file holds, keeping the run-only status of
    /// each entry. `renamed` is an edit's old and new name.
    fn adopt(&self, mut list: Vec<SavedConnection>, renamed: Option<(&str, &str)>) {
        let mut saved = self.saved.borrow_mut();
        for c in &mut list {
            let was = match renamed {
                Some((old, new)) if c.name == new => old,
                _ => &c.name,
            };
            c.status = saved
                .iter()
                .find(|s| s.name == was)
                .map_or(ConnStatus::NotConnected, |s| s.status);
        }
        *saved = list;
    }

    /// The secret to connect with: typed, else this run's memory, else the
    /// keychain when the entry's box is checked. `None` when there is none.
    pub(super) async fn secret_for(
        &self,
        entry: &SavedConnection,
        creds: &Credentials,
    ) -> Result<Option<String>, StudioError> {
        let key = secret_key(
            entry.auth,
            &creds.username,
            &entry.target,
            entry.tls.required,
        );
        self.secret_at(key, entry.keychain, creds.password.as_deref())
            .await
    }

    /// `secret_for`, by the account `key` names. A secret is read only under
    /// the key it was filed for: host, port, user, auth and TLS.
    pub(super) async fn secret_at(
        &self,
        key: Option<String>,
        keychain: bool,
        typed: Option<&str>,
    ) -> Result<Option<String>, StudioError> {
        if let Some(typed) = typed.filter(|s| !s.is_empty()) {
            return Ok(Some(typed.to_string()));
        }
        let Some(key) = key else {
            return Ok(None);
        };
        let remembered = self.secrets.borrow().get(&key).cloned();
        if remembered.is_some() {
            return Ok(remembered);
        }
        let Some(persist) = self.persist.as_ref().filter(|_| keychain) else {
            return Ok(None);
        };
        let vault = persist.vault.clone();
        blocking(move || vault.get(&key)).await?.map_err(|e| {
            keychain_refused(
                "",
                &e,
                "Unlock the keychain and connect again, or edit the connection and enter the password.",
            )
        })
    }

    /// Read an optional `nodedb-auth` token: typed, else this run's memory,
    /// else OS keychain when `keychain` is checked.
    pub(super) async fn auth_secret_for(
        &self,
        entry: &SavedConnection,
        kind: &str,
        typed: Option<&Secret>,
    ) -> Result<Option<Secret>, StudioError> {
        if let Some(t) = typed.filter(|s| !s.is_empty()) {
            return Ok(Some(t.clone()));
        }
        let Some(key) = auth_secret_key(kind, entry) else {
            return Ok(None);
        };
        if let Some(remembered) = self.auth_secrets.borrow().get(&key).cloned() {
            return Ok(Some(remembered));
        }
        let Some(persist) = self.persist.as_ref().filter(|_| entry.keychain) else {
            return Ok(None);
        };
        let vault = persist.vault.clone();
        let raw = blocking(move || vault.get(&key)).await?.map_err(|e| {
            keychain_refused(
                "",
                &e,
                "Unlock the keychain and connect again, or re-enter the auth token.",
            )
        })?;
        Ok(raw.map(Secret::new))
    }

    /// Write what a connect saw of `name`. An error is logged: the
    /// connection is open whatever the disk says.
    pub(super) async fn persist_list(&self, name: &str) {
        let Some(persist) = &self.persist else {
            return;
        };
        if !self.loaded.get() {
            return;
        }
        let Some(_slot) = self.slot() else {
            tracing::warn!("nodedb-studio: a save is running: the last connect is not written");
            return;
        };
        let Some(seen) = self.find(name).map(|c| (c.last_used, c.observation)) else {
            return;
        };
        let written = async {
            let dir = persist.dir()?.to_owned();
            let name = name.to_string();
            blocking(move || commit_seen(&dir, &name, seen)).await?
        }
        .await;
        match written {
            Ok(list) => self.adopt(list, None),
            Err(e) => tracing::warn!("nodedb-studio: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::models::connections::TlsConfig;
    use crate::models::workbench::saved_query::SaveQuery;
    use crate::services::connection_service::ConnectionService;
    use crate::services::workbench_data::WorkbenchData;

    fn draft(name: &str, host: &str, user: &str, keychain: bool) -> ConnectionDraft {
        ConnectionDraft {
            name: name.into(),
            target: ConnectionTarget::Origin {
                host: host.into(),
                port: 6433,
            },
            database: String::new(),
            auth: AuthMethod::UserPassword,
            username: user.into(),
            keychain,
            tls: TlsConfig::default(),
            auth_url: None,
            auth_metrics_url: None,
        }
    }

    fn typed(secret: &str) -> Credentials {
        Credentials {
            username: String::new(),
            password: Some(secret.into()),
            ..Credentials::default()
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("nodedb-studio-saved-{}", std::process::id()))
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn service(name: &str) -> (NodeDbConnectionService, Arc<Fake>, PathBuf) {
        let dir = scratch(name);
        let fake = Arc::new(Fake::default());
        let svc = NodeDbConnectionService::persistent_in(dir.clone(), Vault::Fake(fake.clone()));
        (svc, fake, dir)
    }

    /// A new service on the same folder and keychain: a restart.
    fn restart(dir: &Path, fake: &Arc<Fake>) -> NodeDbConnectionService {
        NodeDbConnectionService::persistent_in(dir.to_path_buf(), Vault::Fake(fake.clone()))
    }

    fn key(host: &str, user: &str) -> String {
        secret_key(
            AuthMethod::UserPassword,
            user,
            &ConnectionTarget::Origin {
                host: host.into(),
                port: 6433,
            },
            false,
        )
        .expect("a key")
    }

    fn items(fake: &Fake) -> Vec<String> {
        let mut keys: Vec<_> = fake.items.lock().expect("lock").keys().cloned().collect();
        keys.sort();
        keys
    }

    #[test]
    fn the_key_is_what_the_secret_opens() {
        let a = key("db.example", "alice");
        assert_eq!(a, key("DB.example ", " alice"));
        assert_ne!(a, key("other.example", "alice"));
        assert_ne!(a, key("db.example", "bob"));
        let target = ConnectionTarget::Origin {
            host: "db.example".into(),
            port: 6433,
        };
        let token = |user| secret_key(AuthMethod::Token, user, &target, false);
        assert_eq!(token("alice"), token("bob"));
        assert_ne!(token("alice"), Some(a));
        assert_eq!(
            secret_key(AuthMethod::SystemCredentials, "a", &target, false),
            None
        );
        let tls = |on| secret_key(AuthMethod::UserPassword, "alice", &target, on);
        assert_ne!(tls(true), tls(false));
        // Parts that hold the separator cannot swap places.
        assert_ne!(key("a", "b@c"), key("b@c", "a"));
    }

    #[tokio::test]
    async fn the_file_holds_no_secret() {
        let (svc, fake, dir) = service("no-secret");
        svc.save(
            draft("p", "db.example", "alice", true),
            typed("pw-S3CRET"),
            None,
        )
        .await
        .expect("saves");
        let mut token = draft("t", "db.example", "", true);
        token.auth = AuthMethod::Token;
        svc.save(token, typed("tok-S3CRET"), None)
            .await
            .expect("saves");
        let text = std::fs::read_to_string(dir.join("connections.json")).expect("the file");
        assert!(text.contains("db.example"));
        assert!(!text.contains("S3CRET"), "a secret reached the file");
        assert_eq!(items(&fake).len(), 2);
    }

    #[tokio::test]
    async fn a_restart_finds_the_list_not_connected() {
        let (svc, fake, dir) = service("restart");
        svc.save(draft("a", "db.example", "alice", true), typed("pw"), None)
            .await
            .expect("saves");
        svc.update("a", |c| c.status = ConnStatus::Available);
        svc.persist_list("a").await;
        let list = restart(&dir, &fake)
            .list_connections()
            .await
            .expect("lists");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "a");
        assert_eq!(list[0].status, ConnStatus::NotConnected);
    }

    #[tokio::test]
    async fn a_connect_is_written_to_disk() {
        let (svc, fake, dir) = service("last-used");
        svc.save(
            draft("a", "db.example", "alice", false),
            Credentials::default(),
            None,
        )
        .await
        .expect("saves");
        svc.update("a", |c| c.last_used = 42);
        svc.persist_list("a").await;
        let list = restart(&dir, &fake)
            .list_connections()
            .await
            .expect("lists");
        assert_eq!(list[0].last_used, 42);
    }

    #[tokio::test]
    async fn the_box_decides_where_the_secret_goes() {
        let (svc, fake, _dir) = service("box");
        let a = svc
            .save(draft("a", "db.example", "alice", false), typed("pw"), None)
            .await
            .expect("saves");
        assert!(items(&fake).is_empty());
        let creds = Credentials {
            username: "alice".into(),
            password: None,
            ..Credentials::default()
        };
        assert_eq!(
            svc.secret_for(&a, &creds).await.expect("reads").as_deref(),
            Some("pw")
        );
        // Check the box and type again: the keychain gets it, the run copy goes.
        let a = svc
            .save(
                draft("a", "db.example", "alice", true),
                typed("pw2"),
                Some("a".into()),
            )
            .await
            .expect("saves");
        assert_eq!(items(&fake), [key("db.example", "alice")]);
        assert!(svc.secrets.borrow().is_empty());
        assert_eq!(
            svc.secret_for(&a, &creds).await.expect("reads").as_deref(),
            Some("pw2")
        );
        // An empty field keeps what is stored.
        svc.save(
            draft("a", "db.example", "alice", true),
            Credentials::default(),
            Some("a".into()),
        )
        .await
        .expect("saves");
        assert_eq!(items(&fake), [key("db.example", "alice")]);
        // Uncheck: the keychain item goes.
        svc.save(
            draft("a", "db.example", "alice", false),
            Credentials::default(),
            Some("a".into()),
        )
        .await
        .expect("saves");
        assert!(items(&fake).is_empty());
    }

    #[tokio::test]
    async fn unchecking_keeps_a_secret_another_checked_entry_uses() {
        let (svc, fake, _dir) = service("shared");
        svc.save(draft("a", "db.example", "alice", true), typed("pw"), None)
            .await
            .expect("saves");
        svc.save(
            draft("b", "db.example", "alice", true),
            Credentials::default(),
            None,
        )
        .await
        .expect("saves");
        svc.save(
            draft("a", "db.example", "alice", false),
            Credentials::default(),
            Some("a".into()),
        )
        .await
        .expect("saves");
        assert_eq!(items(&fake), [key("db.example", "alice")]);
    }

    #[tokio::test]
    async fn a_rename_moves_nothing_and_a_new_host_does_not_inherit() {
        let (svc, fake, _dir) = service("move");
        svc.save(draft("a", "db.example", "alice", true), typed("pw"), None)
            .await
            .expect("saves");
        let renamed = svc
            .save(
                draft("b", "db.example", "alice", true),
                Credentials::default(),
                Some("a".into()),
            )
            .await
            .expect("saves");
        let creds = Credentials {
            username: "alice".into(),
            password: None,
            ..Credentials::default()
        };
        assert_eq!(
            svc.secret_for(&renamed, &creds)
                .await
                .expect("reads")
                .as_deref(),
            Some("pw")
        );
        let moved = svc
            .save(
                draft("b", "evil.example", "alice", true),
                Credentials::default(),
                Some("b".into()),
            )
            .await
            .expect("saves");
        assert_eq!(svc.secret_for(&moved, &creds).await.expect("reads"), None);
        // The old item is the entry's own: it goes with the move.
        assert!(items(&fake).is_empty());
        // Another user name finds nothing under the first user's key.
        let bob = Credentials {
            username: "bob".into(),
            password: None,
            ..Credentials::default()
        };
        assert_eq!(svc.secret_for(&renamed, &bob).await.expect("reads"), None);
    }

    #[tokio::test]
    async fn a_password_filed_for_tls_never_goes_out_without_it() {
        let (svc, _fake, _dir) = service("tls");
        let mut d = draft("a", "db.example", "alice", true);
        d.tls.required = true;
        let tls = svc.save(d, typed("pw"), None).await.expect("saves");
        let creds = Credentials {
            username: "alice".into(),
            password: None,
            ..Credentials::default()
        };
        assert_eq!(
            svc.secret_for(&tls, &creds)
                .await
                .expect("reads")
                .as_deref(),
            Some("pw")
        );
        let plain = svc
            .save(
                draft("a", "db.example", "alice", true),
                Credentials::default(),
                Some("a".into()),
            )
            .await
            .expect("saves");
        assert_eq!(svc.secret_for(&plain, &creds).await.expect("reads"), None);
    }

    /// Test connection looks the secret up like Connect does, by the draft's
    /// own key, so "Unchanged" in the password field still signs in.
    #[tokio::test]
    async fn a_draft_reads_the_secret_filed_for_exactly_its_key() {
        let (svc, _fake, _dir) = service("draft-key");
        svc.save(draft("a", "db.example", "alice", true), typed("pw"), None)
            .await
            .expect("saves");
        let at = |d: &ConnectionDraft| secret_key(d.auth, &d.username, &d.target, d.tls.required);
        let same = draft("a", "db.example", "alice", true);
        assert_eq!(
            svc.secret_at(at(&same), true, None)
                .await
                .expect("reads")
                .as_deref(),
            Some("pw")
        );
        let other = [
            draft("a", "evil.example", "alice", true),
            draft("a", "db.example", "bob", true),
        ];
        let mut port = draft("a", "db.example", "alice", true);
        port.target = ConnectionTarget::Origin {
            host: "db.example".into(),
            port: 1,
        };
        let mut tls = draft("a", "db.example", "alice", true);
        tls.tls.required = true;
        let mut token = draft("a", "db.example", "alice", true);
        token.auth = AuthMethod::Token;
        for d in [&other[0], &other[1], &port, &tls, &token] {
            assert_eq!(svc.secret_at(at(d), true, None).await.expect("reads"), None);
        }
    }

    #[tokio::test]
    async fn a_refusing_keychain_saves_nothing() {
        let (svc, fake, dir) = service("refuse");
        fake.refuse.store(true, Ordering::SeqCst);
        let err = svc
            .save(draft("a", "db.example", "alice", true), typed("pw"), None)
            .await
            .expect_err("refused");
        let text = err.to_string();
        assert!(text.contains("keychain") && text.contains("Uncheck \"Save in keychain\""));
        assert!(!text.contains("pw\""));
        assert!(svc.list_connections().await.expect("lists").is_empty());
        assert!(!dir.join("connections.json").exists());
        // Without the box the same save needs no keychain.
        svc.save(draft("a", "db.example", "alice", false), typed("pw"), None)
            .await
            .expect("saves");
    }

    #[tokio::test]
    async fn a_computer_with_no_keychain_service_gets_the_way_out() {
        let (svc, fake, _dir) = service("no-service");
        fake.missing.store(true, Ordering::SeqCst);
        let err = svc
            .save(draft("a", "db.example", "alice", true), typed("pw"), None)
            .await
            .expect_err("no keychain");
        let text = err.to_string();
        assert!(text.contains("The connection was not saved."), "{text}");
        assert!(
            text.contains("restart Studio, or uncheck Save in keychain"),
            "{text}"
        );
    }

    #[test]
    fn a_plan_prints_no_secret() {
        let p = Plan {
            set: Some(("k".into(), Secret::new("hunter2"))),
            ..Plan::default()
        };
        assert!(!format!("{p:?}").contains("hunter2"));
    }

    /// The save stands and the user learns the old password is still there.
    #[tokio::test]
    async fn a_refused_release_says_so_and_the_save_stands() {
        let (svc, fake, dir) = service("refuse-release");
        svc.save(draft("a", "db.example", "alice", true), typed("pw"), None)
            .await
            .expect("saves");
        fake.refuse.store(true, Ordering::SeqCst);
        let err = svc
            .save(
                draft("a", "db.example", "alice", false),
                Credentials::default(),
                Some("a".into()),
            )
            .await
            .expect_err("the old secret cannot be removed");
        assert!(
            err.to_string().starts_with(
                "The connection was saved, but the keychain still holds the old password: "
            ),
            "{err}"
        );
        assert!(!svc.list_connections().await.expect("lists")[0].keychain);
        let text = std::fs::read_to_string(dir.join("connections.json")).expect("the file");
        assert!(text.contains("\"keychain\": false"));
    }

    #[tokio::test]
    async fn a_failed_file_write_says_the_keychain_holds_the_new_password() {
        let (svc, fake, dir) = service("no-write");
        // A folder that reads but takes no new file.
        std::fs::create_dir_all(&dir).expect("dir");
        let mut mode = std::fs::metadata(&dir).expect("meta").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut mode, 0o555);
        std::fs::set_permissions(&dir, mode).expect("read only");
        svc.list_connections().await.expect("lists");
        let err = svc
            .save(draft("a", "db.example", "alice", true), typed("pw"), None)
            .await
            .expect_err("no write");
        let text = err.to_string();
        assert!(text.starts_with("The connection was not saved: "), "{text}");
        assert!(text.contains("The keychain already holds the new password."));
        assert!(svc.saved.borrow().is_empty());
        assert_eq!(items(&fake).len(), 1);
        // Without a secret to store the text does not claim one.
        let err = svc
            .save(
                draft("b", "db.example", "alice", false),
                Credentials::default(),
                None,
            )
            .await
            .expect_err("no write");
        assert!(!err.to_string().contains("already holds"));
        let mut mode = std::fs::metadata(&dir).expect("meta").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut mode, 0o755);
        std::fs::set_permissions(&dir, mode).expect("writable");
    }

    /// A computer with no keychain: connect says edit, the save with the box
    /// checked says uncheck it, and that save then works and connects.
    #[tokio::test]
    async fn no_keychain_is_not_a_dead_end() {
        let (svc, fake, _dir) = service("dead-end");
        fake.missing.store(true, Ordering::SeqCst);
        let err = svc
            .save(draft("a", "db.example", "alice", true), typed("pw"), None)
            .await
            .expect_err("no keychain");
        assert!(err.to_string().contains("uncheck Save in keychain"));
        let a = svc
            .save(draft("a", "db.example", "alice", false), typed("pw"), None)
            .await
            .expect("saves without the keychain");
        let creds = Credentials {
            username: "alice".into(),
            password: None,
            ..Credentials::default()
        };
        assert_eq!(
            svc.secret_for(&a, &creds).await.expect("reads").as_deref(),
            Some("pw")
        );
    }

    /// Checking the box on an edit with nothing typed files the secret this
    /// run remembers.
    #[tokio::test]
    async fn checking_the_box_files_the_remembered_secret() {
        let (svc, fake, _dir) = service("check-later");
        svc.save(draft("a", "db.example", "alice", false), typed("pw"), None)
            .await
            .expect("saves");
        assert!(items(&fake).is_empty());
        svc.save(
            draft("a", "db.example", "alice", true),
            Credentials::default(),
            Some("a".into()),
        )
        .await
        .expect("saves");
        assert_eq!(items(&fake), [key("db.example", "alice")]);
        assert!(svc.secrets.borrow().is_empty());
        let held = fake.items.lock().expect("lock").values().next().cloned();
        assert_eq!(held.as_deref(), Some("pw"));
    }

    #[tokio::test]
    async fn a_broken_file_is_never_overwritten() {
        let (svc, _fake, dir) = service("broken");
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("connections.json");
        std::fs::write(&path, "{not json").expect("write");
        let err = svc.list_connections().await.expect_err("unreadable");
        assert!(err.to_string().contains("connections.json"));
        svc.save(
            draft("a", "db.example", "alice", false),
            Credentials::default(),
            None,
        )
        .await
        .expect_err("refused");
        svc.persist_list("a").await;
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "{not json");
        // Fixed by the user: it loads again.
        std::fs::write(&path, r#"{"connections":[]}"#).expect("write");
        assert!(svc.list_connections().await.expect("lists").is_empty());
        svc.save(
            draft("a", "db.example", "alice", false),
            Credentials::default(),
            None,
        )
        .await
        .expect("saves");
    }

    /// Two windows on one file: a save in one keeps what the other added,
    /// and a connect writes only its own entry.
    #[tokio::test]
    async fn the_file_is_the_truth_for_two_windows() {
        let (one, fake, dir) = service("two-windows");
        let two = restart(&dir, &fake);
        one.save(
            draft("a", "db.example", "alice", false),
            Credentials::default(),
            None,
        )
        .await
        .expect("saves");
        two.list_connections().await.expect("lists");
        two.save(
            draft("b", "db.example", "bob", false),
            Credentials::default(),
            None,
        )
        .await
        .expect("saves");
        // Window one knows only `a`. A connect there keeps `b` on disk.
        one.update("a", |c| c.last_used = 7);
        one.persist_list("a").await;
        let names = |l: Vec<SavedConnection>| l.into_iter().map(|c| c.name).collect::<Vec<_>>();
        assert_eq!(
            names(
                restart(&dir, &fake)
                    .list_connections()
                    .await
                    .expect("lists")
            ),
            ["a", "b"]
        );
        // The list in window one is what was written.
        assert_eq!(
            names(one.list_connections().await.expect("lists")),
            ["a", "b"]
        );
        // A name window two took meanwhile is taken.
        assert!(matches!(
            one.save(
                draft("b", "x", "alice", false),
                Credentials::default(),
                None
            )
            .await,
            Err(StudioError::NameTaken(_))
        ));
        // An entry window two renamed is unknown to an edit in window one.
        two.save(
            draft("c", "db.example", "alice", false),
            Credentials::default(),
            Some("a".into()),
        )
        .await
        .expect("renames");
        assert!(matches!(
            one.save(
                draft("a", "db.example", "alice", false),
                Credentials::default(),
                Some("a".into())
            )
            .await,
            Err(StudioError::UnknownConnection(_))
        ));
        // A connect of the renamed entry is skipped and writes nothing.
        one.persist_list("a").await;
        assert_eq!(
            names(
                restart(&dir, &fake)
                    .list_connections()
                    .await
                    .expect("lists")
            ),
            ["c", "b"]
        );
    }

    #[tokio::test]
    async fn the_unreadable_texts_never_say_delete() {
        let (svc, _fake, dir) = service("texts");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("connections.json"), r#"{"connections":[{"x":1}]}"#)
            .expect("write");
        let text = svc
            .list_connections()
            .await
            .expect_err("unreadable")
            .to_string();
        assert!(
            text.contains("cannot be read by this version of Studio, or is damaged"),
            "{text}"
        );
        assert!(
            !text.contains("Delete") && !text.contains("delete"),
            "{text}"
        );
        let none = unreadable(CONNECTIONS_FILE, PersistError::NoConfigDir).to_string();
        assert!(!none.contains("Fix the file"), "{none}");
    }

    #[tokio::test]
    async fn a_secret_in_another_field_is_refused() {
        let (svc, _fake, dir) = service("fields");
        let mut cases = Vec::new();
        for f in 0..4 {
            let mut d = draft("a", "db.example", "alice", false);
            match f {
                0 => d.name = "https://u:pw@h".into(),
                1 => d.database = "postgres://u:pw@h/db".into(),
                2 => d.username = "alice://pw".into(),
                _ => {
                    d.tls.required = true;
                    d.tls.server_name = "u:pw@h".into();
                }
            }
            cases.push(d);
        }
        for d in cases {
            svc.save(d, Credentials::default(), None)
                .await
                .expect_err("refused");
        }
        assert!(!dir.join("connections.json").exists());
    }

    #[tokio::test]
    async fn two_connections_of_one_second_are_told_apart() {
        let (svc, _fake, dir) = service("twins");
        let none = Credentials::default;
        for name in ["a", "b"] {
            svc.save(draft(name, "h", "u", false), none(), None)
                .await
                .expect("saves");
        }
        let mut list = read_list(&dir).expect("reads");
        assert_ne!(list[0].created, list[1].created);
        // As an older Studio wrote them.
        list[1].created = list[0].created;
        write_list(&dir, list).expect("writes");
        let list = read_list(&dir).expect("reads");
        assert_eq!(list[1].created, list[0].created + 1);
    }

    #[tokio::test]
    async fn a_missing_file_is_an_empty_list() {
        let (svc, _fake, dir) = service("missing");
        assert!(svc.list_connections().await.expect("lists").is_empty());
        assert!(!dir.exists());
    }

    /// Duplicate needs no session. The copy survives a restart, and opens
    /// with the password the original filed.
    #[tokio::test]
    async fn a_copy_is_saved_and_shares_the_password() {
        let (svc, fake, dir) = service("copy");
        svc.save_connection(draft("a", "h", "u", true), typed("pw"), None)
            .await
            .expect("saves");
        let copy = svc.duplicate_connection("a").await.expect("copies");
        assert_eq!(copy.name, "a copy");
        assert_eq!(items(&fake).len(), 1, "one item for both");

        let again = restart(&dir, &fake);
        let list = again.list_connections().await.expect("reads");
        assert_eq!(list.len(), 2);
        let creds = Credentials {
            username: "u".into(),
            password: None,
            ..Credentials::default()
        };
        let secret = again.secret_for(&copy, &creds).await.expect("reads");
        assert_eq!(secret.as_deref(), Some("pw"));
    }

    #[tokio::test]
    async fn the_secret_is_typed_then_memory_then_keychain() {
        let (svc, fake, _dir) = service("order");
        let a = svc
            .save(
                draft("a", "db.example", "alice", true),
                typed("stored"),
                None,
            )
            .await
            .expect("saves");
        let creds = |p: Option<&str>| Credentials {
            username: "alice".into(),
            password: p.map(Into::into),
            ..Credentials::default()
        };
        assert_eq!(
            svc.secret_for(&a, &creds(Some("now")))
                .await
                .expect("reads")
                .as_deref(),
            Some("now")
        );
        assert_eq!(
            svc.secret_for(&a, &creds(None))
                .await
                .expect("reads")
                .as_deref(),
            Some("stored")
        );
        svc.secrets
            .borrow_mut()
            .insert(key("db.example", "alice"), "memory".into());
        assert_eq!(
            svc.secret_for(&a, &creds(None))
                .await
                .expect("reads")
                .as_deref(),
            Some("memory")
        );
        svc.secrets.borrow_mut().clear();
        fake.refuse.store(true, Ordering::SeqCst);
        let err = svc.secret_for(&a, &creds(None)).await.expect_err("refused");
        assert!(err.to_string().contains("keychain refused"));
        // A box that is not checked never asks the keychain.
        let mut b = a.clone();
        b.keychain = false;
        assert_eq!(svc.secret_for(&b, &creds(None)).await.expect("reads"), None);
        // A missing item is no secret.
        fake.refuse.store(false, Ordering::SeqCst);
        fake.items.lock().expect("lock").clear();
        assert_eq!(svc.secret_for(&a, &creds(None)).await.expect("reads"), None);
    }

    #[tokio::test]
    async fn a_host_that_carries_a_login_is_refused() {
        let (svc, _fake, dir) = service("leak");
        for host in ["alice:pw@db.example", "db.example/x"] {
            let err = svc
                .save(
                    draft("a", host, "alice", false),
                    Credentials::default(),
                    None,
                )
                .await
                .expect_err("refused");
            assert!(err.to_string().contains("host"));
        }
        let mut d = draft("a", "db.example", "alice", false);
        d.tls.client_key = "-----BEGIN PRIVATE KEY-----\nabc".into();
        svc.save(d, Credentials::default(), None)
            .await
            .expect_err("refused");
        assert!(!dir.join("connections.json").exists());
    }

    #[test]
    fn plan_names_the_keychain_work() {
        let list = |keychain, host: &str| {
            let mut v = Vec::new();
            apply(&mut v, &draft("x", host, "alice", keychain), None, 0).expect("applies");
            v.remove(0)
        };
        let k = key("db.example", "alice");
        let old = list(true, "db.example");
        let new = list(true, "db.example");
        assert_eq!(
            plan(Some(&old), &new, &[], Some("s")).set,
            Some((k.clone(), Secret::new("s")))
        );
        assert_eq!(plan(Some(&old), &new, &[], None), Plan::default());
        let off = list(false, "db.example");
        assert_eq!(plan(Some(&old), &off, &[], None).release, Some(k.clone()));
        assert_eq!(plan(None, &off, &[], Some("s")), Plan::default());
        let moved = list(true, "other.example");
        assert_eq!(plan(Some(&old), &moved, &[], None).release, Some(k));
    }

    /// The real keychain, under a throwaway service name. Run it once, by hand.
    #[test]
    #[ignore = "uses the real OS keychain and can wait for a system dialog"]
    fn keychain_round_trip() {
        const TEST: &str = "nodedb-studio-test";
        let account = format!("round-trip-{}", std::process::id());
        struct Cleanup<'a>(&'a str, &'a str);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = os_delete(self.0, self.1);
            }
        }
        let _cleanup = Cleanup(TEST, &account);
        os_set(TEST, &account, "throwaway").expect("stores");
        assert_eq!(
            os_get(TEST, &account).expect("reads").as_deref(),
            Some("throwaway")
        );
        os_delete(TEST, &account).expect("deletes");
        assert_eq!(os_get(TEST, &account).expect("reads"), None);
    }

    /// Save with the fake keychain, restart, and connect with no typed
    /// password. Needs the probe server (`NODEDB_PROBE_*`).
    #[tokio::test]
    #[ignore = "needs a NodeDB server: NODEDB_PROBE_ADDR, _USER, _PASSWORD"]
    async fn live_saved_connection_survives_a_restart() {
        let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("set {n}"));
        let addr = var("NODEDB_PROBE_ADDR");
        let (host, port) = addr.rsplit_once(':').expect("host:port");
        let (user, password) = (var("NODEDB_PROBE_USER"), var("NODEDB_PROBE_PASSWORD"));
        let (svc, fake, dir) = service("live");
        let mut d = draft("probe", host, &user, true);
        d.target = ConnectionTarget::Origin {
            host: host.into(),
            port: port.parse().expect("a port"),
        };
        svc.save(d.clone(), typed(&password), None)
            .await
            .expect("saves");
        drop(svc);
        let again = restart(&dir, &fake);
        let list = again.list_connections().await.expect("lists");
        assert_eq!(list.len(), 1);
        let creds = Credentials {
            username: user.clone(),
            password: None,
            ..Credentials::default()
        };
        again
            .connect("probe", &creds)
            .await
            .expect("connects with the stored password");
        // What the user saved there is found again by the next run.
        let query = SaveQuery {
            id: None,
            name: "Kept".into(),
            folder: None,
            database: String::new(),
            sql: "SELECT 1".into(),
            params: Vec::new(),
            tags: Vec::new(),
        };
        let kept = again.save_query(&query).await.expect("saves");
        let named = |name: &str| ConnectionDraft {
            name: name.into(),
            ..d.clone()
        };
        let none = Credentials::default;
        again
            .save(named("renamed"), none(), Some("probe".into()))
            .await
            .expect("renames");
        let next = restart(&dir, &fake);
        next.connect("renamed", &creds).await.expect("connects");
        let library = next.query_library().await.expect("reads");
        assert_eq!(library.queries, [kept]);
        next.save(named("probe"), none(), Some("renamed".into()))
            .await
            .expect("renames back");
        // The connect is on disk too.
        let on_disk = restart(&dir, &fake)
            .list_connections()
            .await
            .expect("lists");
        assert!(on_disk[0].observation.is_some());
        // An entry with no secret anywhere gets the way out, not a bare server error.
        fake.items.lock().expect("lock").clear();
        let bare = restart(&dir, &fake);
        let err = bare
            .connect("probe", &creds)
            .await
            .expect_err("no password");
        let text = err.to_string();
        println!("no password: {text}");
        assert!(text.contains("edit the connection to enter it"), "{text}");
        assert!(!text.contains(&password));
        // A stored password the server refuses is named as the one used.
        let (svc, fake, dir) = service("live-wrong");
        let mut d = draft("probe", host, &user, true);
        d.target = ConnectionTarget::Origin {
            host: host.into(),
            port: port.parse().expect("a port"),
        };
        svc.save(d, typed("not-the-password"), None)
            .await
            .expect("saves");
        let err = restart(&dir, &fake)
            .connect("probe", &creds)
            .await
            .expect_err("refused");
        println!("stored: {err}");
        assert!(
            err.to_string().contains("Studio used the stored password."),
            "{err}"
        );
    }
}
