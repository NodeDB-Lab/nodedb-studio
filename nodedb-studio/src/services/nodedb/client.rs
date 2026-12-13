//! The pooled client every domain uses.
//!
//! `nodedb_client::NativeClient` sends a statement a second time, on a new
//! connection, when the first answer is lost. The server can have run the
//! first one: an insert without an id then adds two records, and a create
//! reports "already exists" for what it made. This client has the same
//! calls and sends a statement once. A dead pooled connection is no reason
//! to send twice: the pool pings a connection before it hands it out.

use nodedb_client::native::pool::{Pool, PoolConfig};
use nodedb_client::{NodeDbError, NodeDbResult, QueryResult};
use nodedb_types::Value;
use nodedb_types::error::ErrorDetails;

/// Opens the message of an answer that was lost after the statement went out.
const LOST: &str = "the connection closed before the server answered";

pub struct NativeClient {
    pool: Pool,
}

impl NativeClient {
    pub fn new(config: PoolConfig) -> Self {
        Self {
            pool: Pool::new(config),
        }
    }

    pub async fn ping(&self) -> NodeDbResult<()> {
        self.pool.acquire().await?.ping().await
    }

    /// The version the server gave in the first handshake. Blank before it.
    pub fn server_version(&self) -> String {
        self.pool
            .negotiated_meta()
            .map(|m| m.server_version)
            .unwrap_or_default()
    }

    pub async fn query(&self, sql: &str) -> NodeDbResult<QueryResult> {
        let mut conn = self.pool.acquire().await?;
        conn.execute_sql(sql).await.map_err(after_send)
    }

    /// `sql` with `params` bound to `$1`, `$2`, ...
    pub async fn execute_sql(&self, sql: &str, params: &[Value]) -> NodeDbResult<QueryResult> {
        let mut conn = self.pool.acquire().await?;
        conn.execute_sql_with_params(sql, params)
            .await
            .map_err(after_send)
    }
}

/// Marks a connection error that came after the statement went out. One
/// from `acquire` is not marked: that statement was never sent.
fn after_send(e: NodeDbError) -> NodeDbError {
    if matches!(e.details(), ErrorDetails::SyncConnectionFailed) {
        NodeDbError::sync_connection_failed(format!("{LOST}: {}", e.message()))
    } else {
        e
    }
}

/// Whether the statement went out and its answer was lost: it can have run.
pub(super) fn answer_lost(e: &NodeDbError) -> bool {
    matches!(e.details(), ErrorDetails::SyncConnectionFailed) && e.message().contains(LOST)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use nodedb_types::protocol::AuthMethod;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;
    use crate::services::error::StudioError;
    use crate::services::nodedb::NodeDbConnectionService;
    use crate::services::nodedb::service::Session;

    /// A proxy to `server` that counts the requests holding `marker` and
    /// closes the connection where the answer to one was due.
    async fn proxy(server: String, marker: &'static [u8]) -> (String, Arc<AtomicU32>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let addr = listener.local_addr().expect("an address").to_string();
        let seen = Arc::new(AtomicU32::new(0));
        let count = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut near, _)) = listener.accept().await {
                let mut far = TcpStream::connect(&server).await.expect("the server");
                let count = count.clone();
                tokio::spawn(async move {
                    let (mut up, mut down) = ([0; 16384], [0; 16384]);
                    let mut cut = false;
                    loop {
                        tokio::select! {
                            n = near.read(&mut up) => {
                                let Ok(n @ 1..) = n else { return };
                                if up[..n].windows(marker.len()).any(|w| w == marker) {
                                    count.fetch_add(1, Ordering::SeqCst);
                                    cut = true;
                                }
                                far.write_all(&up[..n]).await.expect("forwards");
                            }
                            n = far.read(&mut down) => {
                                let Ok(n @ 1..) = n else { return };
                                if cut {
                                    return;
                                }
                                near.write_all(&down[..n]).await.expect("answers");
                            }
                        }
                    }
                });
            }
        });
        (addr, seen)
    }

    #[tokio::test]
    #[ignore = "needs a NodeDB server: NODEDB_PROBE_ADDR, _USER, _PASSWORD"]
    async fn live_client_sends_a_write_once_when_its_answer_is_lost() {
        let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("set {n}"));
        let server = var("NODEDB_PROBE_ADDR");
        let to = |addr: &str| {
            PoolConfig::new(
                addr,
                AuthMethod::Password {
                    username: var("NODEDB_PROBE_USER"),
                    password: var("NODEDB_PROBE_PASSWORD"),
                },
            )
        };
        let direct = NativeClient::new(to(&server));
        for sql in [
            "DROP COLLECTION IF EXISTS studio_probe_once",
            "CREATE COLLECTION studio_probe_once",
        ] {
            direct.query(sql).await.expect(sql);
        }

        let (addr, sent) = proxy(server.clone(), b"INSERT INTO").await;
        let svc = NodeDbConnectionService::default();
        *svc.session.borrow_mut() = Some(Session::new(
            to(&addr),
            "default".into(),
            "0.7.0".into(),
            "nodedb",
        ));
        let client = svc.client(None).expect("a client");
        client.query("SHOW SESSION").await.expect("reads");
        let write = svc
            .limited(async {
                let sql = "INSERT INTO studio_probe_once { v: 1 }";
                Ok(client.query(sql).await?)
            })
            .await;

        let rows = direct.query("SELECT * FROM studio_probe_once").await;
        let rows = rows.expect("reads").rows.len();
        let _ = direct.query("DROP COLLECTION studio_probe_once").await;
        let e = write.expect_err("the answer was lost");
        assert!(matches!(e, StudioError::Connection(_)), "{e}");
        assert!(e.to_string().contains("It can have run"), "{e}");
        assert!(!e.is_retriable(), "a Retry would insert again: {e}");
        assert_eq!((sent.load(Ordering::SeqCst), rows), (1, 1));
        // The pool replaces the closed connection.
        client.query("SHOW SESSION").await.expect("reads again");
    }

    #[tokio::test]
    async fn a_statement_that_was_never_sent_is_not_a_lost_answer() {
        let client = NativeClient::new(PoolConfig::new(
            "127.0.0.1:1",
            AuthMethod::Trust {
                username: "alice".into(),
            },
        ));
        let e = client.query("SELECT 1").await.expect_err("nothing listens");
        assert!(!answer_lost(&e), "{e}");
        assert!(answer_lost(&after_send(e)));
    }
}
