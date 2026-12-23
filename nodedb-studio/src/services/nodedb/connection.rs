//! Connections, notifications, and session reads and writes.

use std::rc::Rc;
use std::time::Instant;

use async_trait::async_trait;
use nodedb_client::native::pool::PoolConfig;

use crate::models::connections::{
    AuthMethod, ConnStatus, ConnectionDraft, ConnectionEvent, ConnectionTest, Observation,
    TlsStatus,
};
use crate::models::format::now_epoch;
use crate::models::notification::Notification;
use crate::models::shell::{NavBadges, RecentItem, SessionInfo};
use crate::services::connection_service::ConnectionService;
use crate::services::decode::decode_rows;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::auth::tokens::{AUTH_OPERATOR_KIND, AUTH_SESSION_KIND};
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::saved::secret_key;
use crate::services::nodedb::service::{Session, client_for, pool_config, to_table};
use crate::state::connection::{ActiveConnection, Capabilities};
use crate::state::connections_registry::{Credentials, SavedConnection, free_copy_name};

/// The database a session opens when the saved connection names none.
const DEFAULT_DATABASE: &str = "default";

/// What one round trip to a server saw.
struct Probe {
    client: Rc<NativeClient>,
    ping_ms: u32,
    version: String,
    who: Identity,
    databases: Vec<String>,
}

/// Who the server says the session is.
pub(super) struct Identity {
    user: String,
    /// The tenant the user belongs to. Two tenants can each have a user of
    /// the same name.
    tenant_id: String,
    /// The role line: `superuser`, or the roles the user holds.
    pub(super) role: String,
    /// A superuser or a tenant admin. Only they may list databases.
    admin: bool,
}

/// Reach the server `config` names, authenticate, and list its databases.
async fn probe(config: &PoolConfig, database: &str) -> Result<Probe, StudioError> {
    let client = client_for(config, database);
    let start = Instant::now();
    client.ping().await?;
    let ping_ms = u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX);
    let who = identity_of(&client).await?;
    let databases = databases_of(&client, database, who.admin).await?;
    Ok(Probe {
        // The handshake reports `NodeDB/0.7.0`. The chrome shows the number.
        version: client
            .server_version()
            .trim_start_matches("NodeDB/")
            .to_string(),
        client,
        ping_ms,
        who,
        databases,
    })
}

/// The databases the session can list. The server refuses `SHOW DATABASES`
/// to a user who is not an admin: that user sees `current`, the one
/// database the session is on.
async fn databases_of(
    client: &NativeClient,
    current: &str,
    admin: bool,
) -> Result<Vec<String>, StudioError> {
    if !admin {
        return Ok(vec![database_name(current)]);
    }
    let table = to_table(&client.query("SHOW DATABASES").await?);
    decode_rows(&table, &["name"], |r| Ok(r.field("name")?.to_string()))
}

/// The name of the database a saved connection opens: its own, or the
/// server default when it names none.
fn database_name(saved: &str) -> String {
    match saved.trim() {
        "" => DEFAULT_DATABASE.to_string(),
        name => name.to_string(),
    }
}

pub(super) async fn identity_of(client: &NativeClient) -> Result<Identity, StudioError> {
    let table = to_table(&client.query("SHOW SESSION").await?);
    let rows = decode_rows(
        &table,
        &["username", "tenant_id", "roles", "is_superuser"],
        |r| {
            Ok(identity(
                r.field("username")?,
                r.field("tenant_id")?,
                r.field("roles")?,
                r.field("is_superuser")?,
            ))
        },
    )?;
    rows.into_iter()
        .next()
        .ok_or_else(|| StudioError::MalformedRows {
            reason: "SHOW SESSION returned no row".to_string(),
        })
}

/// One `SHOW SESSION` row as an identity. The native result prints a
/// boolean as `t` or `f`.
fn identity(username: &str, tenant_id: &str, roles: &str, is_superuser: &str) -> Identity {
    let superuser = matches!(is_superuser, "t" | "true");
    let tenant_admin = roles
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|r| r == "tenant_admin");
    Identity {
        user: username.to_string(),
        tenant_id: tenant_id.to_string(),
        role: if superuser {
            "superuser".to_string()
        } else {
            roles.to_string()
        },
        admin: superuser || tenant_admin,
    }
}

#[async_trait(?Send)]
impl ConnectionService for NodeDbConnectionService {
    async fn list_connections(&self) -> Result<Vec<SavedConnection>, StudioError> {
        self.ensure_loaded()?;
        Ok(self.saved.borrow().clone())
    }

    // The activity log, notifications, recent items, and tab badges are
    // Studio's own records, not server data. Nothing records them yet, so
    // each one is empty.
    async fn connection_activity(&self) -> Result<Vec<ConnectionEvent>, StudioError> {
        Ok(Vec::new())
    }

    async fn notifications(&self) -> Result<Vec<Notification>, StudioError> {
        Ok(Vec::new())
    }

    async fn recent_items(&self) -> Result<Vec<RecentItem>, StudioError> {
        Ok(Vec::new())
    }

    async fn connect(
        &self,
        name: &str,
        creds: &Credentials,
    ) -> Result<ActiveConnection, StudioError> {
        // A new session would drop the open transaction's connection, and
        // the server would roll it back with no word to the user.
        if self.tx_open() {
            return Err(StudioError::TransactionOpen);
        }
        self.idle()?;
        self.ensure_loaded()?;
        let entry = self
            .saved
            .borrow()
            .iter()
            .find(|c| c.name == name)
            .cloned()
            .ok_or(StudioError::NotConnected)?;
        let secret = self.secret_for(&entry, creds).await?;
        let auth_op_token = self
            .auth_secret_for(
                entry.auth_url.as_deref(),
                AUTH_OPERATOR_KIND,
                entry.keychain,
                creds.auth_operator_token.as_ref(),
            )
            .await?;
        let auth_sess_token = self
            .auth_secret_for(
                entry.auth_url.as_deref(),
                AUTH_SESSION_KIND,
                entry.keychain,
                creds.auth_session_token.as_ref(),
            )
            .await?;
        let auth_service = entry
            .auth_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty());
        // The keychain can wait on the user: the checks above run again.
        if self.tx_open() {
            return Err(StudioError::TransactionOpen);
        }
        self.idle()?;
        let config = pool_config(
            &entry.target,
            entry.auth,
            &creds.username,
            secret.as_deref(),
            &entry.tls,
            &entry.database,
        )?;
        let seen = match probe(&config, &entry.database).await {
            Ok(seen) => seen,
            Err(e) => {
                if matches!(e, StudioError::Connection(_)) {
                    self.update(name, |c| c.status = ConnStatus::Offline);
                }
                // Keep the server's words: a refusal can be an unknown
                // database, a missing permission or a TLS policy. Add what
                // Studio sent, so a second click does not look like a new try.
                if matches!(e, StudioError::Auth(_)) && entry.auth != AuthMethod::SystemCredentials
                {
                    let typed = creds.password.as_deref().is_some_and(|s| !s.is_empty());
                    let word = if entry.auth == AuthMethod::Token {
                        "token"
                    } else {
                        "password"
                    };
                    let sent = match (&secret, typed) {
                        (_, true) => String::new(),
                        (Some(_), false) => format!(" Studio used the stored {word}."),
                        (None, false) => format!(
                            " Studio holds no {word} for {} on {}: edit the connection to enter it.",
                            creds.username.trim(),
                            entry.target.summary()
                        ),
                    };
                    return Err(StudioError::Refused {
                        reason: format!("{}.{sent}", e.to_string().trim_end_matches('.')),
                    });
                }
                return Err(e);
            }
        };
        let Identity {
            user,
            tenant_id,
            role,
            ..
        } = seen.who;
        let database = database_name(&entry.database);
        // Every 0.7.0 node answers `SHOW CLUSTER`, a lone node as a one-node
        // cluster. Only a superuser may read it: other logins see no Cluster page.
        let cluster = seen.client.query("SHOW CLUSTER").await.is_ok();
        let push = crate::services::nodedb::push::probe_push(&seen.client).await;

        let now = now_epoch();
        let observation = Observation {
            at: now,
            ping_ms: seen.ping_ms,
            db_count: u32::try_from(seen.databases.len()).unwrap_or(u32::MAX),
            version: seen.version.clone(),
            // The client does not expose the server certificate.
            tls: if entry.tls.required {
                TlsStatus::NotChecked
            } else {
                TlsStatus::NotUsed
            },
        };
        let sub = self
            .update(name, |c| {
                c.status = ConnStatus::Available;
                c.last_used = now;
                c.observation = Some(observation);
                c.summary()
            })
            .unwrap_or_default();
        let mut session = Session::new(config, database.clone(), seen.version, &user);
        // Studio's own records belong to the saved connection and the
        // tenant, so a reconnect finds them.
        session.connection = entry.created;
        session.tenant_id = tenant_id;
        session.auth_url = entry.auth_url.clone();
        session.auth_metrics_url = entry.auth_metrics_url.clone();
        session.auth_operator_token = auth_op_token;
        session.auth_session_token = auth_sess_token;
        // The session belongs to the connection the user leaves. One that does
        // not end stays listed with its own server, so Stop still reaches it.
        if let Err(e) = self.end_impersonation().await {
            tracing::warn!("an impersonation session did not end on a connection switch: {e}");
        }
        // The disk wait comes first: no await may sit between the session
        // swap and the return, or the old screen drives the new server.
        self.persist_list(name).await;
        // A BEGIN, a save or a statement can have started while the server
        // answered.
        if self.tx_open() {
            return Err(StudioError::TransactionOpen);
        }
        self.idle()?;
        *self.session.borrow_mut() = Some(session);
        Ok(ActiveConnection {
            name: name.to_string(),
            sub,
            display_name: user.clone(),
            user,
            role,
            capabilities: Capabilities {
                graph: true,
                vector: true,
                events: true,
                timeseries: true,
                spatial: true,
                search: true,
                // The server has no statement that lists Lite devices.
                sync: false,
                cluster,
                // ponytail: assumes the user can write. Read the session's
                // grants when a read-only login must hide the write actions.
                readonly: false,
                // 0.7.0 cannot do these, so the UI must not offer them.
                // Records carry a content fingerprint, not a revision.
                record_revisions: false,
                read_only_transactions: true,
                // No statement describes an array.
                arrays: false,
                // No source for the Backups, Config and Credentials tabs.
                backups: false,
                config: false,
                credentials: false,
                // A parse error: 0.7.0 has no EXPLAIN ANALYZE.
                explain_analyze: false,
                timeseries_caps: crate::state::caps::timeseries::TimeseriesCaps::nodedb_0_7(),
                // Search and index status, as 0.7.0 serves them.
                vector_caps: crate::state::caps::vector::VectorCaps::nodedb_0_7(),
                // Schedules and materialized views as 0.7.0 serves them.
                jobs: crate::state::caps::jobs::JobsCaps::nodedb_0_7(),
                streams: crate::state::caps::streams::StreamsCaps::nodedb_0_7(),
                // Keyword search and index definitions as 0.7.0 serves them.
                search_caps: crate::state::caps::search::SearchCaps::nodedb_0_7(),
                cluster_caps: crate::state::caps::cluster::ClusterCaps::nodedb_0_7(),
                // Cypher patterns, neighbors and paths as 0.7.0 serves them.
                graph_caps: crate::state::caps::graph::GraphCaps::nodedb_0_7(),
                spatial_caps: crate::state::caps::spatial::SpatialCaps::nodedb_0_7(),
                designer_caps: crate::state::caps::designer::DesignerCaps::nodedb_0_7(),
                auth_service,
                push,
            },
            current_database: database,
        })
    }

    async fn test_connection(
        &self,
        draft: &ConnectionDraft,
        creds: &Credentials,
    ) -> Result<ConnectionTest, StudioError> {
        // An edit with "Unchanged" in the password field tests with the
        // stored secret, as Connect does: the one filed for this very key.
        let key = secret_key(
            draft.auth,
            &draft.username,
            &draft.target,
            draft.tls.required,
        );
        let secret = self
            .secret_at(key, draft.keychain, creds.password.as_deref())
            .await?;
        let config = pool_config(
            &draft.target,
            draft.auth,
            &draft.username,
            secret.as_deref(),
            &draft.tls,
            &draft.database,
        )?;
        let seen = probe(&config, &draft.database).await?;
        Ok(ConnectionTest {
            latency_ms: seen.ping_ms,
            tls_verified: draft.tls.required,
            server_version: seen.version,
            db_count: u32::try_from(seen.databases.len()).unwrap_or(u32::MAX),
        })
    }

    async fn save_connection(
        &self,
        draft: ConnectionDraft,
        creds: Credentials,
        replacing: Option<String>,
    ) -> Result<SavedConnection, StudioError> {
        self.save(draft, creds, replacing).await
    }

    async fn duplicate_connection(&self, name: &str) -> Result<SavedConnection, StudioError> {
        self.ensure_loaded()?;
        let draft = {
            let saved = self.saved.borrow();
            let source = saved
                .iter()
                .find(|c| c.name == name)
                .ok_or_else(|| StudioError::UnknownConnection(name.to_string()))?;
            ConnectionDraft {
                name: free_copy_name(&saved, name),
                target: source.target.clone(),
                database: source.database.clone(),
                auth: source.auth,
                username: source.username.clone(),
                keychain: source.keychain,
                tls: source.tls.clone(),
                auth_url: source.auth_url.clone(),
                auth_metrics_url: source.auth_metrics_url.clone(),
            }
        };
        // The copy opens with the same keychain item: its key is the server
        // and the user, not the name.
        self.save(draft, Credentials::default(), None).await
    }

    async fn mark_all_read(&self) -> Result<(), StudioError> {
        Ok(())
    }

    async fn mark_read(&self, _id: &str) -> Result<(), StudioError> {
        Ok(())
    }

    async fn nav_badges(&self) -> Result<NavBadges, StudioError> {
        Ok(NavBadges { query: 0 })
    }

    async fn session_info(&self) -> Result<SessionInfo, StudioError> {
        let session = self.session.borrow();
        let session = session.as_ref().ok_or(StudioError::NotConnected)?;
        Ok(SessionInfo {
            server_version: session.server_version.clone(),
        })
    }

    async fn databases(&self) -> Result<Vec<String>, StudioError> {
        let client = self.client(None)?;
        let current = self
            .session
            .borrow()
            .as_ref()
            .map(|s| s.database.clone())
            .ok_or(StudioError::NotConnected)?;
        let who = identity_of(&client).await?;
        databases_of(&client, &current, who.admin).await
    }

    async fn select_database(&self, name: &str) -> Result<(), StudioError> {
        self.idle()?;
        if !self.databases().await?.iter().any(|d| d == name) {
            return Err(StudioError::UnknownDatabase(name.to_string()));
        }
        // A save or a statement can have started while the server answered.
        self.idle()?;
        let mut session = self.session.borrow_mut();
        let session = session.as_mut().ok_or(StudioError::NotConnected)?;
        session.database = name.to_string();
        Ok(())
    }
}

impl NodeDbConnectionService {
    /// Refuses a switch while a save, a statement or a plan the session sent
    /// is unanswered. A save could land on the new connection or database,
    /// and a late answer would show under it.
    // ponytail: a statement that hangs blocks a switch until its time limit
    // (`STATEMENT_LIMIT`). A cancel that ends the statement on the server
    // lifts that.
    fn idle(&self) -> Result<(), StudioError> {
        let reason = if self.writes.get() > 0 {
            "A save is still running. Studio did not switch, so the save reaches the \
             database it started on. Switch again when it finishes."
        } else if self.running.get() > 0 {
            "A statement is still running. Studio did not switch, so its answer shows \
             under the connection and database it ran on. Switch again when it finishes."
        } else {
            return Ok(());
        };
        Err(StudioError::Refused {
            reason: reason.to_string(),
        })
    }
}

impl NodeDbConnectionService {
    /// Change the saved entry `name` and return what `f` returns. `None`
    /// when no entry has the name.
    pub(super) fn update<T>(
        &self,
        name: &str,
        f: impl FnOnce(&mut SavedConnection) -> T,
    ) -> Option<T> {
        self.saved
            .borrow_mut()
            .iter_mut()
            .find(|c| c.name == name)
            .map(f)
    }
}
