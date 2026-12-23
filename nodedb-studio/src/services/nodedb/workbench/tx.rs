//! The session's statements and its transaction.
//!
//! Every statement the user types runs on the statement connection of its
//! database (see `workbench::conn`). BEGIN opens the transaction on that same
//! connection, so the settings the user made before BEGIN hold inside it,
//! and one connection carries all of the user's server state. A COMMIT or
//! ROLLBACK the server carries out leaves the connection open for the next
//! statement.
//!
//! Every call has a time limit. A call that runs past it, or a connection
//! that dies, closes the connection: the server rolls back an open
//! transaction, and the next statement opens a new connection.

use nodedb_client::{NodeDbError, QueryResult};
use nodedb_types::Value;

use crate::models::workbench::{TxAccess, TxState};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::service::next_id;
use crate::services::nodedb::workbench::conn::{
    CONTROL_LIMIT, Gone, SETTINGS_RESET, STATEMENT_LIMIT, bounded, ended, lost, no_answer, probe,
    status_of,
};
use crate::services::nodedb::workbench::secret::{check_secrets, withheld};
use crate::services::nodedb::workbench::sql::{Control, control_of, statements};

/// Shown with a COMMIT that found the transaction failed.
pub(in crate::services::nodedb) const ROLLED_BACK: &str = "The transaction had failed, so the server rolled it back instead of committing. Nothing was committed.";

/// The open transaction. It runs on its database's statement connection.
pub(in crate::services::nodedb) struct Tx {
    /// Tells this transaction from every other one.
    id: u64,
    /// The database it runs on.
    database: String,
    /// Statements that succeeded since BEGIN and that no ROLLBACK TO undid.
    statements: u32,
    /// Each open savepoint, oldest first, with the statement count right
    /// after it.
    savepoints: Vec<(String, u32)>,
    /// A statement failed the transaction on the server.
    failed: bool,
    /// The server refuses writes in it.
    read_only: bool,
}

impl Tx {
    pub(in crate::services::nodedb) fn id(&self) -> u64 {
        self.id
    }

    pub(in crate::services::nodedb) fn database(&self) -> &str {
        &self.database
    }

    pub(in crate::services::nodedb) fn state(&self) -> TxState {
        if self.failed {
            TxState::Failed
        } else {
            TxState::Active {
                access: if self.read_only {
                    TxAccess::ReadOnly
                } else {
                    TxAccess::ReadWrite
                },
                statements: self.statements,
            }
        }
    }

    /// Count a statement that succeeded. Savepoints follow the server: a
    /// RELEASE drops the savepoint and every later one, and a ROLLBACK TO
    /// keeps the savepoint and undoes every statement after it.
    fn ran(&mut self, control: Option<&Control>) {
        let at = |tx: &Self, name: &str| tx.savepoints.iter().rposition(|(n, _)| n == name);
        match control {
            Some(Control::Savepoint(name)) => {
                self.statements += 1;
                self.savepoints.push((name.clone(), self.statements));
            }
            Some(Control::Release(name)) => {
                if let Some(i) = at(self, name) {
                    self.savepoints.truncate(i);
                }
                self.statements += 1;
            }
            Some(Control::RollbackTo(name)) => {
                if let Some(i) = at(self, name) {
                    self.statements = self.savepoints[i].1;
                    self.savepoints.truncate(i + 1);
                }
                self.statements += 1;
            }
            Some(Control::Begin | Control::Commit | Control::Rollback | Control::Chain) | None => {
                self.statements += 1;
            }
        }
    }
}

/// A statement's result and the transaction state after it.
pub(in crate::services::nodedb) struct Ran {
    pub result: QueryResult,
    pub tx: TxState,
    /// What the user must read with the result.
    pub warnings: Vec<&'static str>,
}

impl Ran {
    /// `reset`: the statement ran on a connection that replaces one that
    /// closed.
    fn new(result: QueryResult, tx: TxState, reset: bool) -> Self {
        Self {
            result,
            tx,
            warnings: reset.then_some(SETTINGS_RESET).into_iter().collect(),
        }
    }
}

/// A BEGIN while an Explorer write runs. The write runs on the pool, so
/// it would never be part of the transaction the user sees open.
fn explorer_writing() -> StudioError {
    StudioError::Refused {
        reason: "A save is still running, and it would not be part of this transaction. \
                 Studio did not open the transaction. Begin again when the save finishes."
            .to_string(),
    }
}

/// Whether a statement can run against `database` while `tx` is open.
fn may_run(control: Option<&Control>, database: &str, tx: Option<&Tx>) -> Result<(), StudioError> {
    let Some(tx) = tx else {
        return Ok(());
    };
    // Run elsewhere, the statement would land outside the transaction the
    // user sees open.
    if tx.database != database {
        return Err(StudioError::TransactionOpen);
    }
    // The server runs ROLLBACK TO in a failed block: it rewinds to the
    // savepoint and clears the failure.
    if tx.failed && !matches!(control, Some(Control::RollbackTo(_))) {
        return Err(StudioError::Refused {
            reason: "The transaction failed. Roll it back, or back to a savepoint, before running more statements."
                .to_string(),
        });
    }
    Ok(())
}

impl NodeDbConnectionService {
    /// Whether the session holds an open transaction. No server call: a
    /// transaction the server already closed reads open until a statement,
    /// a COMMIT or a ROLLBACK finds the loss.
    pub(in crate::services::nodedb) fn tx_open(&self) -> bool {
        self.session
            .borrow()
            .as_ref()
            .is_some_and(|s| s.tx.is_some())
    }

    /// The session's transaction.
    pub(in crate::services::nodedb) fn tx_state(&self) -> Result<TxState, StudioError> {
        let session = self.session.borrow();
        let session = session.as_ref().ok_or(StudioError::NotConnected)?;
        Ok(session.tx.as_ref().map_or(TxState::Idle, Tx::state))
    }

    /// Run one statement on `database` and return the transaction state
    /// after it. Transaction control moves the session's transaction.
    pub(in crate::services::nodedb) async fn execute(
        &self,
        database: &str,
        sql: &str,
        values: &[Value],
    ) -> Result<Ran, StudioError> {
        // 0.7.0 reads a closing `;` into the value of SET, SHOW and RESET:
        // `SET x = 'a';` stores `a';`.
        let _running = self.running_statement();
        let sql = sql.trim_end().trim_end_matches(';').trim_end();
        check_secrets(sql)?;
        // The server runs each statement of the text in turn. Studio moves its
        // transaction only for a statement of its own.
        let parts = statements(sql);
        if parts.len() > 1 && parts.iter().any(|s| control_of(s).is_some()) {
            return Err(StudioError::Refused {
                reason: "This text holds several statements, and one of them begins, ends or changes a transaction. Run that statement on its own.".to_string(),
            });
        }
        let control = control_of(sql);
        match control {
            Some(Control::Begin) => return self.begin_tx(database, sql).await,
            Some(Control::Commit) => return self.end_tx(true).await,
            Some(Control::Rollback) => return self.end_tx(false).await,
            Some(Control::Chain) => {
                return Err(StudioError::Refused {
                    reason: "Studio does not run AND CHAIN: the server would open a transaction Studio does not track. Run COMMIT or ROLLBACK, then BEGIN.".to_string(),
                });
            }
            Some(Control::Savepoint(_) | Control::Release(_) | Control::RollbackTo(_)) | None => {}
        }
        let mut lease = self
            .take(database, |database, tx| {
                may_run(control.as_ref(), database, tx)
            })
            .await?;
        let reset = lease.reset;
        let answer = match bounded(
            STATEMENT_LIMIT,
            lease.conn()?.execute_sql_with_params(sql, values),
        )
        .await
        {
            Err(Gone(detail)) => {
                let in_tx = lease.tx.is_some();
                lease.end();
                return Err(if in_tx {
                    lost(detail)
                } else {
                    no_answer(detail)
                });
            }
            // A server error can repeat a secret of the statement.
            Ok(answer) => answer.map_err(|e| withheld(sql, e)),
        };
        let Some(id) = lease.tx else {
            let tx = lease.put_back(|_| Ok(()))?;
            return Ok(Ran::new(answer?, tx, reset));
        };
        // A COMMIT the classifier missed still ends the transaction.
        if let Ok(result) = &answer
            && status_of(result) == Some("COMMIT")
        {
            let tx = lease.put_back(|tx| {
                *tx = None;
                Ok(())
            })?;
            return Ok(Ran::new(answer?, tx, reset));
        }
        // An error can fail the transaction, ROLLBACK TO clears a failure,
        // and SET TRANSACTION changes its access: ask the server which holds.
        let read_only = match probe(lease.conn()?).await {
            Ok(read_only) => read_only,
            Err(Gone(detail)) => {
                lease.end();
                return Err(lost(detail));
            }
        };
        let succeeded = answer.is_ok();
        let tx = lease.put_back(|tx| match tx.as_mut().filter(|tx| tx.id == id) {
            Some(tx) => {
                if succeeded {
                    tx.ran(control.as_ref());
                }
                tx.failed = read_only.is_none();
                tx.read_only = read_only.unwrap_or(tx.read_only);
                Ok(())
            }
            None => Err(lost("the session changed while the statement ran")),
        })?;
        Ok(Ran::new(answer?, tx, reset))
    }

    /// Open a transaction on `database` by running `sql`, a BEGIN, on its
    /// statement connection.
    pub(in crate::services::nodedb) async fn begin_tx(
        &self,
        database: &str,
        sql: &str,
    ) -> Result<Ran, StudioError> {
        let _running = self.running_statement();
        let mut lease = self
            .take(database, |_, tx| match tx {
                Some(_) => Err(StudioError::TransactionOpen),
                None if self.writes.get() > 0 => Err(explorer_writing()),
                None => Ok(()),
            })
            .await?;
        let reset = lease.reset;
        let result = match bounded(CONTROL_LIMIT, lease.conn()?.execute_sql(sql)).await {
            Ok(Ok(result)) => result,
            // The server refused BEGIN before it opened a block.
            Ok(Err(e)) => {
                lease.put_back(|_| Ok(()))?;
                return Err(e.into());
            }
            Err(Gone(detail)) => {
                lease.end();
                return Err(StudioError::Connection(
                    NodeDbError::sync_connection_failed(detail),
                ));
            }
        };
        // Anything but the BEGIN tag means Studio cannot tell whether the
        // server opened a block: closing the connection ends any it did.
        if status_of(&result) != Some("BEGIN") {
            lease.end();
            return Err(StudioError::Unsupported {
                what: format!(
                    "`{sql}` as a transaction start: the server answered without the BEGIN tag, so Studio closed the connection to end any transaction it opened. Run BEGIN instead."
                ),
            });
        }
        // The session default can make a plain BEGIN read-only.
        let read_only = match probe(lease.conn()?).await {
            Ok(read_only) => read_only,
            Err(Gone(detail)) => {
                lease.end();
                return Err(lost(detail));
            }
        };
        let database = lease.database().to_string();
        // The check and the new transaction share one synchronous step: no
        // Explorer write can start between them (`WriteGuard`). A refusal
        // here closes the connection, which ends the block the server began.
        let tx = lease.put_back(|tx| match tx {
            // A BEGIN on another database finished first.
            Some(_) => Err(StudioError::TransactionOpen),
            None if self.writes.get() > 0 => Err(explorer_writing()),
            None => {
                *tx = Some(Tx {
                    id: next_id(),
                    database,
                    statements: 0,
                    savepoints: Vec::new(),
                    failed: read_only.is_none(),
                    read_only: read_only.unwrap_or(false),
                });
                Ok(())
            }
        })?;
        Ok(Ran::new(result, tx, reset))
    }

    /// Commit the open transaction, or roll it back. The server answers
    /// COMMIT in a failed block with ROLLBACK and commits nothing: Studio
    /// shows a warning with it.
    pub(in crate::services::nodedb) async fn end_tx(
        &self,
        commit: bool,
    ) -> Result<Ran, StudioError> {
        let _running = self.running_statement();
        let (database, id) = {
            let session = self.session.borrow();
            let s = session.as_ref().ok_or(StudioError::NotConnected)?;
            let tx = s.tx.as_ref().ok_or(StudioError::NoTransaction)?;
            (tx.database.clone(), tx.id)
        };
        // `take` asks the server first when the connection sat idle. A
        // server that closed it meanwhile rolled back: nothing to commit.
        let mut lease = self
            .take(&database, |_, tx| match tx {
                Some(tx) if tx.id == id => Ok(()),
                Some(_) | None => Err(StudioError::NoTransaction),
            })
            .await?;
        let sql = if commit { "COMMIT" } else { "ROLLBACK" };
        let answer = bounded(CONTROL_LIMIT, lease.conn()?.execute_sql(sql)).await;
        let tx = if matches!(answer, Ok(Ok(_))) {
            lease.put_back(|tx| {
                *tx = None;
                Ok(())
            })?
        } else {
            // A refused or unanswered end: closing the connection rolls
            // back whatever the server still holds.
            lease.end();
            TxState::Idle
        };
        let result = ended(commit, answer)?;
        let rolled_back = commit && status_of(&result) == Some("ROLLBACK");
        Ok(Ran {
            result,
            tx,
            warnings: rolled_back.then_some(ROLLED_BACK).into_iter().collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use nodedb_client::native::pool::PoolConfig;
    use nodedb_types::protocol::AuthMethod as WireAuth;

    use super::*;
    use crate::services::connection_service::ConnectionService;
    use crate::services::nodedb::service::Session;
    use crate::services::nodedb::workbench::conn::{IDLE_PROBE_AFTER, StmtConn};
    use crate::services::workbench_data::WorkbenchData;
    use crate::state::connections_registry::Credentials;

    fn tx() -> Tx {
        Tx {
            id: next_id(),
            database: "default".into(),
            statements: 0,
            savepoints: Vec::new(),
            failed: false,
            read_only: false,
        }
    }

    #[test]
    fn rollback_to_a_savepoint_undoes_the_count_after_it() {
        let mut tx = tx();
        let sp = |n: &str| Control::Savepoint(n.into());
        let to = |n: &str| Control::RollbackTo(n.into());
        tx.ran(None);
        tx.ran(Some(&sp("a")));
        tx.ran(None);
        tx.ran(Some(&sp("b")));
        tx.ran(None);
        tx.ran(Some(&to("b")));
        assert_eq!(tx.statements, 5, "four up to b, and the ROLLBACK TO");
        assert_eq!(tx.savepoints.len(), 2, "b stays");
        tx.ran(Some(&to("a")));
        assert_eq!(tx.statements, 3);
        assert_eq!(tx.savepoints, [("a".to_string(), 2)], "b is gone");
        tx.ran(Some(&Control::Release("a".into())));
        assert_eq!(tx.statements, 4);
        assert!(tx.savepoints.is_empty());
        // A name Studio does not hold changes only the count.
        tx.ran(Some(&to("x")));
        assert_eq!(tx.statements, 5);
    }

    #[test]
    fn a_reused_savepoint_name_means_the_latest() {
        let mut tx = tx();
        tx.ran(Some(&Control::Savepoint("a".into())));
        tx.ran(None);
        tx.ran(Some(&Control::Savepoint("a".into())));
        tx.ran(None);
        tx.ran(Some(&Control::RollbackTo("a".into())));
        assert_eq!(tx.statements, 4);
        assert_eq!(tx.savepoints.len(), 2);
    }

    /// A service that never reached a server, whose `default` database has
    /// a statement connection last used at `used` with a statement running
    /// on it, and `tx` open there.
    fn holding(tx: Option<Tx>, used: Instant) -> NodeDbConnectionService {
        let config = PoolConfig::new(
            "127.0.0.1:1",
            WireAuth::Trust {
                username: "alice".into(),
            },
        );
        let svc = NodeDbConnectionService::default();
        let mut session = Session::new(config, "default".into(), "0.7.0".into(), "alice");
        session.conns.insert(
            "default".into(),
            StmtConn {
                id: next_id(),
                conn: None,
                used,
            },
        );
        session.tx = tx;
        *svc.session.borrow_mut() = Some(session);
        svc
    }

    fn long_ago() -> Instant {
        Instant::now()
            .checked_sub(IDLE_PROBE_AFTER * 2)
            .expect("the clock runs long enough")
    }

    /// One statement at a time on a database's connection, in a
    /// transaction or out of one. Nothing reaches the network.
    #[tokio::test]
    async fn a_second_statement_while_one_runs_is_refused() {
        for tx in [None, Some(tx())] {
            let svc = holding(tx, Instant::now());
            let refused = svc.execute("", "SELECT 1", &[]).await;
            assert!(
                matches!(&refused, Err(StudioError::Refused { reason }) if reason.contains("still running")),
                "{:?}",
                refused.map(|r| r.result)
            );
        }
    }

    /// A connect would drop the transaction's connection, and the server
    /// would roll it back unseen. It is refused before anything is looked
    /// up, and the session stays as it was.
    #[tokio::test]
    async fn connect_is_refused_while_a_transaction_is_open() {
        let svc = holding(Some(tx()), Instant::now());
        let creds = Credentials {
            username: "alice".into(),
            password: None,
            ..Credentials::default()
        };
        assert!(matches!(
            svc.connect("anything", &creds).await,
            Err(StudioError::TransactionOpen)
        ));
        assert!(svc.tx_open());
        assert!(matches!(
            svc.transaction().await,
            Ok(TxState::Active { .. })
        ));
    }

    /// While an Explorer write runs, BEGIN is refused before anything
    /// reaches the network, and once a transaction is open a write is.
    #[tokio::test]
    async fn a_begin_and_an_explorer_write_exclude_each_other() {
        let config = PoolConfig::new(
            "127.0.0.1:1",
            WireAuth::Trust {
                username: "alice".into(),
            },
        );
        let svc = NodeDbConnectionService::default();
        *svc.session.borrow_mut() = Some(Session::new(
            config,
            "default".into(),
            "0.7.0".into(),
            "alice",
        ));
        let write = svc.outside_tx().expect("no transaction is open");
        let refused = svc.begin_transaction(TxAccess::ReadWrite).await;
        assert!(
            matches!(&refused, Err(StudioError::Refused { reason }) if reason.contains("save is still running")),
            "{refused:?}"
        );
        drop(write);
        assert_eq!(svc.writes.get(), 0, "the guard counts itself out");
        let svc = holding(Some(tx()), Instant::now());
        assert!(matches!(
            svc.outside_tx(),
            Err(StudioError::TransactionOpen)
        ));
    }

    /// While a save runs, a connect and a database switch are refused
    /// before anything is looked up. Once it ends, both go ahead.
    #[tokio::test]
    async fn a_switch_waits_for_a_running_save() {
        let svc = holding(None, Instant::now());
        let creds = Credentials {
            username: "alice".into(),
            password: None,
            ..Credentials::default()
        };
        let saving = |r: &Result<(), StudioError>| matches!(r, Err(StudioError::Refused { reason }) if reason.contains("save is still running"));
        let write = svc.writing();
        let connect = svc.connect("anything", &creds).await.map(|_| ());
        let select = svc.select_database("other").await;
        assert!(
            saving(&connect) && saving(&select),
            "{connect:?} {select:?}"
        );
        drop(write);
        let connect = svc.connect("anything", &creds).await.map(|_| ());
        assert!(
            matches!(connect, Err(StudioError::NotConnected)),
            "{connect:?}"
        );
        let select = svc.select_database("other").await;
        assert!(select.is_err() && !saving(&select), "{select:?}");
    }

    /// While a statement or a plan the session sent is unanswered, a connect
    /// and a database switch are refused. Once it ends, a connect goes ahead.
    #[tokio::test]
    async fn a_switch_waits_for_a_running_statement() {
        use std::pin::Pin;
        use std::task::Poll;

        use crate::models::workbench::QueryRequest;
        use crate::models::workbench::console::Protocol;
        use crate::models::workbench::query_plan::ExplainMode;
        let (_server, svc) = crate::services::nodedb::service::silent();
        let creds = Credentials {
            username: "alice".into(),
            password: None,
            ..Credentials::default()
        };
        let running = |r: &Result<(), StudioError>| matches!(r, Err(StudioError::Refused { reason }) if reason.contains("statement is still running"));
        let query = QueryRequest {
            sql: "SELECT 1".into(),
            params: Vec::new(),
            database: String::new(),
            page: 0,
            page_size: 10,
        };
        let calls: [Pin<Box<dyn Future<Output = ()> + '_>>; 3] = [
            Box::pin(async {
                let _ = svc.run_query(&query).await;
            }),
            Box::pin(async {
                let _ = svc.console_run(Protocol::Sql, "", "SELECT 1").await;
            }),
            Box::pin(async {
                let _ = svc.explain(&query, ExplainMode::Explain).await;
            }),
        ];
        for mut call in calls {
            let first = std::future::poll_fn(|cx| Poll::Ready(call.as_mut().poll(cx))).await;
            assert!(first.is_pending());
            let connect = svc.connect("anything", &creds).await.map(|_| ());
            let select = svc.select_database("other").await;
            assert!(
                running(&connect) && running(&select),
                "{connect:?} {select:?}"
            );
            drop(call);
            let connect = svc.connect("anything", &creds).await.map(|_| ());
            assert!(
                matches!(connect, Err(StudioError::NotConnected)),
                "{connect:?}"
            );
        }
        // A plan with no answer ends at its limit and lets go of its guard.
        let plan = svc.explain(&query, ExplainMode::Explain).await;
        assert!(
            matches!(&plan, Err(e) if e.to_string().contains("no plan within")),
            "{plan:?}"
        );
        assert_eq!(svc.running.get(), 0);
        // Once the guard drops, a database switch goes ahead.
        let svc = holding(None, Instant::now());
        let held = svc.running_statement();
        let select = svc.select_database("other").await;
        assert!(running(&select), "{select:?}");
        drop(held);
        let select = svc.select_database("other").await;
        assert!(select.is_err() && !running(&select), "{select:?}");
    }

    /// A closed connection takes its transaction with it, and the next
    /// statement on its database says the settings are gone.
    #[test]
    fn closing_a_connection_ends_its_transaction_and_marks_the_reset() {
        let svc = holding(Some(tx()), Instant::now());
        let mut session = svc.session.borrow_mut();
        let s = session.as_mut().expect("a session");
        let id = s.conns["default"].id;
        s.close("other", id);
        s.close("default", id + 1);
        assert!(s.tx.is_some() && s.reset.is_empty(), "not that connection");
        s.close("default", id);
        assert!(s.tx.is_none() && s.conns.is_empty());
        assert!(s.reset.contains("default"));
    }

    mod live {
        use crate::models::workbench::console::{
            ConsoleOutput, HistoryQuery, HistoryWindow, Protocol,
        };
        use crate::models::workbench::saved_query::SaveQuery;
        use crate::models::workbench::{MessageLevel, QueryRequest, TxAccess, TxState};
        use crate::services::connection_service::ConnectionService;
        use crate::services::error::StudioError;
        use crate::services::nodedb::NodeDbConnectionService;
        use crate::services::nodedb::service::{live, to_table};
        use crate::services::nodedb::workbench::conn::{SETTINGS_RESET, kill_conn};
        use crate::services::workbench_data::WorkbenchData;
        use crate::state::connections_registry::Credentials;

        /// Kill the open transaction's connection. `idle` makes it look
        /// unused past the probe threshold.
        async fn kill_pinned(svc: &NodeDbConnectionService, idle: bool) {
            let database = svc
                .session
                .borrow()
                .as_ref()
                .and_then(|s| s.tx.as_ref())
                .map(|tx| tx.database.clone())
                .expect("a transaction");
            kill_conn(svc, &database, idle).await;
        }

        fn unknown_outcome(e: &StudioError) -> bool {
            matches!(e, StudioError::Connection(_))
                && !e.is_retriable()
                && e.to_string().contains("can have committed")
        }

        fn q(sql: &str) -> QueryRequest {
            QueryRequest {
                sql: sql.into(),
                params: Vec::new(),
                database: String::new(),
                page: 0,
                page_size: 50,
            }
        }

        fn active(statements: u32) -> TxState {
            TxState::Active {
                access: TxAccess::ReadWrite,
                statements,
            }
        }

        /// An empty `table`. It is never dropped, so a concurrent catalog
        /// read never meets a collection that vanished under it.
        async fn seed(svc: &NodeDbConnectionService, table: &str) {
            let c = svc.client(None).expect("a client");
            for sql in [
                format!("CREATE COLLECTION IF NOT EXISTS {table}"),
                format!("DELETE FROM {table}"),
            ] {
                c.query(&sql).await.expect("seed runs");
            }
        }

        /// The ids of `table` as the pool reads them: outside any
        /// transaction.
        async fn outside(svc: &NodeDbConnectionService, table: &str) -> Vec<String> {
            let c = svc.client(None).expect("a client");
            let result = c
                .query(&format!("SELECT id FROM {table}"))
                .await
                .expect("reads");
            let mut ids: Vec<String> = to_table(&result)
                .rows
                .into_iter()
                .filter_map(|r| r.into_iter().next())
                .collect();
            ids.sort();
            ids
        }

        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_uncommitted_writes_stay_inside_until_rollback() {
            let svc = live().await;
            let t = "studio_probe_w_tx_rb";
            seed(&svc, t).await;
            assert_eq!(svc.transaction().await.expect("state"), TxState::Idle);
            let begun = svc
                .begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            assert_eq!(begun, active(0));
            let insert = format!("INSERT INTO {t} (id, n) VALUES ('a', 1)");
            let run = svc.run_query(&q(&insert)).await.expect("inserts");
            assert_eq!(run.tx, active(1));
            let inside = svc
                .run_query(&q(&format!("SELECT id FROM {t}")))
                .await
                .expect("selects");
            assert_eq!(inside.result.total_rows, 1, "the write is visible inside");
            assert_eq!(inside.tx, active(2));
            assert!(outside(&svc, t).await.is_empty(), "and nowhere else");
            assert_eq!(
                svc.rollback_transaction().await.expect("rolls back"),
                TxState::Idle
            );
            assert_eq!(svc.transaction().await.expect("state"), TxState::Idle);
            assert!(outside(&svc, t).await.is_empty(), "rollback discards it");
            assert!(matches!(
                svc.rollback_transaction().await,
                Err(StudioError::NoTransaction)
            ));
        }

        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_commit_persists() {
            let svc = live().await;
            let t = "studio_probe_w_tx_commit";
            seed(&svc, t).await;
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            for id in ["a", "b"] {
                svc.run_query(&q(&format!("INSERT INTO {t} (id, n) VALUES ('{id}', 1)")))
                    .await
                    .expect("inserts");
            }
            assert!(outside(&svc, t).await.is_empty());
            assert_eq!(
                svc.commit_transaction().await.expect("commits"),
                TxState::Idle
            );
            assert_eq!(outside(&svc, t).await, ["a", "b"]);
            assert!(matches!(
                svc.commit_transaction().await,
                Err(StudioError::NoTransaction)
            ));
        }

        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_statement_error_fails_until_rollback() {
            let svc = live().await;
            let t = "studio_probe_w_tx_fail";
            seed(&svc, t).await;
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            svc.run_query(&q(&format!("INSERT INTO {t} (id, n) VALUES ('a', 1)")))
                .await
                .expect("inserts");
            let missing = svc
                .run_query(&q("SELECT * FROM studio_probe_w_missing"))
                .await
                .expect_err("no such collection");
            assert!(matches!(missing, StudioError::NotFound(_)), "{missing:?}");
            assert_eq!(svc.transaction().await.expect("state"), TxState::Failed);
            assert!(matches!(
                svc.run_query(&q("SELECT 1")).await,
                Err(StudioError::Refused { .. })
            ));
            assert!(matches!(
                svc.begin_transaction(TxAccess::ReadWrite).await,
                Err(StudioError::TransactionOpen)
            ));
            // The server answers COMMIT with ROLLBACK and keeps nothing.
            assert_eq!(svc.commit_transaction().await.expect("ends"), TxState::Idle);
            assert!(outside(&svc, t).await.is_empty());
            // A rollback leaves a failed transaction too.
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            assert!(svc.run_query(&q("SELEC 1")).await.is_err());
            assert_eq!(svc.transaction().await.expect("state"), TxState::Failed);
            assert_eq!(
                svc.rollback_transaction().await.expect("rolls back"),
                TxState::Idle
            );
            assert!(svc.run_query(&q("SELECT 1")).await.is_ok());
        }

        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_ddl_error_fails_the_transaction() {
            let svc = live().await;
            let t = "studio_probe_w_tx_ddl";
            seed(&svc, t).await;
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            // 0.7.0 fails the block on a DDL error, as on any other error:
            // Studio reports what the server holds.
            assert!(
                svc.run_query(&q(&format!("CREATE COLLECTION {t}")))
                    .await
                    .is_err()
            );
            assert_eq!(svc.transaction().await.expect("state"), TxState::Failed);
            svc.rollback_transaction().await.expect("rolls back");
            // DDL inside a transaction is buffered until COMMIT.
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            let inner = "studio_probe_w_tx_ddl_inner";
            svc.run_query(&q(&format!("CREATE COLLECTION {inner}")))
                .await
                .expect("creates inside");
            svc.run_query(&q(&format!("INSERT INTO {inner} (id) VALUES ('a')")))
                .await
                .expect("writes inside");
            svc.rollback_transaction().await.expect("rolls back");
            let gone = svc
                .client(None)
                .expect("a client")
                .query(&format!("SELECT id FROM {inner}"))
                .await;
            assert!(gone.is_err(), "the rollback dropped the new collection");
        }

        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_statements_share_one_connection() {
            let svc = live().await;
            let t = "studio_probe_w_tx_one";
            seed(&svc, t).await;
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            // More statements than the pool has connections. Each sees every
            // earlier uncommitted row, which only the same connection can.
            for i in 0..6 {
                let run = svc
                    .run_query(&q(&format!("INSERT INTO {t} (id, n) VALUES ('r{i}', {i})")))
                    .await
                    .expect("inserts");
                assert_eq!(run.tx, active(2 * i + 1));
                let seen = svc
                    .run_query(&q(&format!("SELECT id FROM {t}")))
                    .await
                    .expect("selects");
                assert_eq!(seen.result.total_rows, i as usize + 1);
            }
            assert!(outside(&svc, t).await.is_empty());
            // While a statement holds the connection, a second one is refused
            // and a read outside the transaction still runs.
            let select = q(&format!("SELECT id FROM {t}"));
            let (first, second, dbs) = tokio::join!(
                svc.run_query(&select),
                svc.run_query(&select),
                svc.databases()
            );
            assert!(first.is_ok());
            assert!(
                matches!(second, Err(StudioError::Refused { .. })),
                "{second:?}"
            );
            assert!(dbs.is_ok());
            assert_eq!(svc.transaction().await.expect("state"), active(13));
            svc.rollback_transaction().await.expect("rolls back");
            assert!(outside(&svc, t).await.is_empty());
        }

        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_read_only_refuses_writes() {
            let svc = live().await;
            let t = "studio_probe_w_tx_ro";
            seed(&svc, t).await;
            let read_only = |statements| TxState::Active {
                access: TxAccess::ReadOnly,
                statements,
            };
            let insert = q(&format!("INSERT INTO {t} (id, n) VALUES ('a', 1)"));
            let begun = svc
                .begin_transaction(TxAccess::ReadOnly)
                .await
                .expect("begins");
            assert_eq!(begun, read_only(0));
            let read = svc
                .run_query(&q(&format!("SELECT id FROM {t}")))
                .await
                .expect("reads");
            assert_eq!(read.tx, read_only(1));
            let write = svc.run_query(&insert).await;
            assert!(matches!(write, Err(StudioError::ReadOnly(_))), "{write:?}");
            assert_eq!(svc.transaction().await.expect("state"), TxState::Failed);
            svc.commit_transaction().await.expect("ends");
            // A typed START TRANSACTION, and SET TRANSACTION inside a
            // read-write one: the server tells the access.
            let typed = svc
                .console_run(Protocol::Sql, "", "START TRANSACTION READ ONLY;")
                .await
                .expect("begins");
            assert_eq!(typed.tx, read_only(0));
            svc.rollback_transaction().await.expect("rolls back");
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            let set = svc
                .run_query(&q("SET TRANSACTION READ ONLY"))
                .await
                .expect("sets");
            assert_eq!(set.tx, read_only(1));
            assert!(svc.run_query(&insert).await.is_err());
            svc.rollback_transaction().await.expect("rolls back");
            assert!(outside(&svc, t).await.is_empty(), "nothing was written");
        }

        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_connect_waits_for_the_transaction_to_end() {
            let svc = live().await;
            let t = "studio_probe_w_tx_reconnect";
            seed(&svc, t).await;
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            svc.run_query(&q(&format!("INSERT INTO {t} (id, n) VALUES ('a', 1)")))
                .await
                .expect("inserts");
            // Studio's own records outlive the session.
            let saved = svc
                .save_query(&SaveQuery {
                    id: None,
                    name: "studio_probe_w_saved".into(),
                    folder: None,
                    database: "default".into(),
                    sql: "SELECT 1".into(),
                    params: Vec::new(),
                    tags: Vec::new(),
                })
                .await
                .expect("saves");
            svc.console_run(Protocol::Sql, "", "SELECT 2")
                .await
                .expect("runs");
            let creds = Credentials {
                username: std::env::var("NODEDB_PROBE_USER").expect("set NODEDB_PROBE_USER"),
                password: None,
                ..Credentials::default()
            };
            // A connect would drop the transaction unseen: the user must end
            // it first, and nothing changes meanwhile.
            assert!(matches!(
                svc.connect("probe", &creds).await,
                Err(StudioError::TransactionOpen)
            ));
            // The INSERT and the console's SELECT.
            assert_eq!(svc.transaction().await.expect("state"), active(2));
            let seen = svc
                .run_query(&q(&format!("SELECT id FROM {t}")))
                .await
                .expect("selects");
            assert_eq!(seen.result.total_rows, 1, "the write is still there");
            svc.rollback_transaction().await.expect("rolls back");
            svc.connect("probe", &creds).await.expect("reconnects");
            assert_eq!(svc.transaction().await.expect("state"), TxState::Idle);
            assert!(outside(&svc, t).await.is_empty());
            let library = svc.query_library().await.expect("reads");
            assert_eq!(library.queries, std::slice::from_ref(&saved));
            assert_eq!(saved.owner, creds.username);
            let history = svc
                .console_history(&HistoryQuery {
                    protocol: None,
                    window: HistoryWindow::AllTime,
                })
                .await
                .expect("reads");
            assert!(history.iter().any(|h| h.text == "SELECT 2"));
            assert!(svc.begin_transaction(TxAccess::ReadWrite).await.is_ok());
            svc.rollback_transaction().await.expect("rolls back");
        }

        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_discard_all_fails_the_transaction() {
            let svc = live().await;
            let t = "studio_probe_w_tx_discard";
            seed(&svc, t).await;
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            svc.run_query(&q(&format!("INSERT INTO {t} (id, n) VALUES ('a', 1)")))
                .await
                .expect("inserts");
            // 0.6.2 dropped the transaction, then committed each later
            // statement at once. 0.7.0 refuses DISCARD ALL in a transaction
            // and fails it.
            assert!(
                svc.console_run(Protocol::Sql, "", "discard all;")
                    .await
                    .is_err()
            );
            assert_eq!(svc.transaction().await.expect("state"), TxState::Failed);
            svc.rollback_transaction().await.expect("rolls back");
            assert!(outside(&svc, t).await.is_empty(), "nothing escaped");
            // Outside a transaction it resets the statement connection.
            assert!(svc.run_query(&q("DISCARD ALL")).await.is_ok());
        }

        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_several_statements_never_move_the_transaction_unseen() {
            use crate::models::workbench::query_plan::ExplainMode;
            let svc = live().await;
            let t = "studio_probe_w_tx_multi";
            seed(&svc, t).await;
            let insert = |id: &str| format!("INSERT INTO {t} (id, n) VALUES ('{id}', 1)");
            let refused =
                |r: &Result<_, StudioError>| matches!(r, Err(StudioError::Refused { .. }));
            // 0.7.0 would open a transaction and keep it after the text.
            let opens = svc.run_query(&q(&format!("BEGIN; {}", insert("a")))).await;
            assert!(refused(&opens), "{opens:?}");
            assert_eq!(svc.transaction().await.expect("state"), TxState::Idle);
            // Several plain statements run, as one unit when idle.
            svc.run_query(&q(&format!("{}; {}", insert("a"), insert("b"))))
                .await
                .expect("runs both");
            assert_eq!(outside(&svc, t).await, ["a", "b"]);
            // `EXPLAIN a; b` would run b.
            let explain = svc
                .explain(
                    &q(&format!("SELECT 1; DELETE FROM {t} WHERE id = 'a'")),
                    ExplainMode::Explain,
                )
                .await;
            assert!(
                matches!(explain, Err(StudioError::Refused { .. })),
                "{explain:?}"
            );
            assert_eq!(outside(&svc, t).await, ["a", "b"], "nothing deleted");

            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            for sql in [
                format!("{}; COMMIT", insert("c")),
                "SELECT 1; ROLLBACK".to_string(),
                "COMMIT AND CHAIN".to_string(),
            ] {
                let ran = svc.run_query(&q(&sql)).await;
                assert!(refused(&ran), "{sql}: {ran:?}");
            }
            assert_eq!(svc.transaction().await.expect("state"), active(0));
            let both = svc
                .run_query(&q(&format!("{}; {}", insert("c"), insert("d"))))
                .await
                .expect("runs both");
            assert_eq!(both.tx, active(1));
            svc.rollback_transaction().await.expect("rolls back");
            assert_eq!(outside(&svc, t).await, ["a", "b"]);
        }

        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_rollback_to_a_savepoint_clears_a_failure() {
            let svc = live().await;
            let t = "studio_probe_w_tx_savepoint";
            seed(&svc, t).await;
            let insert = |id: &str| q(&format!("INSERT INTO {t} (id, n) VALUES ('{id}', 1)"));
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            svc.run_query(&insert("a")).await.expect("inserts");
            let sp = svc.run_query(&q("SAVEPOINT s")).await.expect("marks");
            assert_eq!(sp.tx, active(2));
            svc.run_query(&insert("b")).await.expect("inserts");
            assert!(
                svc.run_query(&q("SELECT * FROM studio_probe_w_missing"))
                    .await
                    .is_err()
            );
            assert_eq!(svc.transaction().await.expect("state"), TxState::Failed);
            // The server runs ROLLBACK TO in a failed block and clears it.
            let back = svc
                .run_query(&q("rollback to savepoint s"))
                .await
                .expect("rewinds");
            assert_eq!(
                back.tx,
                active(3),
                "the two statements before s, and this one"
            );
            let seen = svc
                .run_query(&q(&format!("SELECT id FROM {t}")))
                .await
                .expect("selects");
            assert_eq!(seen.result.total_rows, 1, "b is gone, a stays");
            // A quoted name keeps its case, as on the server.
            svc.run_query(&q(r#"SAVEPOINT "Q""#)).await.expect("marks");
            svc.run_query(&insert("c")).await.expect("inserts");
            let back = svc
                .console_run(Protocol::Sql, "", r#"ROLLBACK TO "Q";"#)
                .await
                .expect("rewinds");
            assert_eq!(back.tx, active(6));
            // A savepoint that does not exist fails the statement only.
            assert!(svc.run_query(&q("ROLLBACK TO nope")).await.is_err());
            assert_eq!(svc.transaction().await.expect("state"), active(6));
            svc.run_query(&q("RELEASE SAVEPOINT s"))
                .await
                .expect("releases");
            svc.commit_transaction().await.expect("commits");
            assert_eq!(outside(&svc, t).await, ["a"]);
        }

        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_a_typed_commit_on_a_failed_transaction_warns() {
            let svc = live().await;
            let t = "studio_probe_w_tx_warn";
            seed(&svc, t).await;
            let fail = q("SELECT * FROM studio_probe_w_missing");
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            svc.run_query(&q(&format!("INSERT INTO {t} (id, n) VALUES ('a', 1)")))
                .await
                .expect("inserts");
            assert!(svc.run_query(&fail).await.is_err());
            let run = svc.run_query(&q("commit")).await.expect("ends");
            assert_eq!(run.tx, TxState::Idle);
            assert!(
                run.messages
                    .iter()
                    .any(|m| m.level == MessageLevel::Warning && m.text.contains("rolled it back")),
                "{:?}",
                run.messages
            );
            svc.console_run(Protocol::Sql, "", "BEGIN")
                .await
                .expect("begins");
            svc.run_query(&q(&format!("INSERT INTO {t} (id, n) VALUES ('b', 1)")))
                .await
                .expect("inserts");
            assert!(svc.run_query(&fail).await.is_err());
            let reply = svc
                .console_run(Protocol::Sql, "", "END;")
                .await
                .expect("ends");
            assert_eq!(reply.tx, TxState::Idle);
            assert!(
                reply
                    .notes
                    .iter()
                    .any(|l| l.contains("Nothing was committed")),
                "{reply:?}"
            );
            assert!(outside(&svc, t).await.is_empty());
        }

        /// The view drops the badge read when it leaves the page. The read
        /// asks the server nothing, so the transaction and its connection
        /// stay, and the next statement runs inside it.
        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_a_cancelled_state_read_keeps_the_transaction() {
            use std::future::Future;
            use std::task::Poll;
            let svc = live().await;
            let t = "hd7_tx_cancel";
            seed(&svc, t).await;
            let insert = |id: &str| q(&format!("INSERT INTO {t} (id, n) VALUES ('{id}', 1)"));
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            svc.run_query(&insert("a")).await.expect("inserts");
            if let Some(s) = svc.session.borrow_mut().as_mut() {
                for c in s.conns.values_mut() {
                    c.used = super::long_ago();
                }
            }
            {
                let mut read = std::pin::pin!(svc.transaction());
                // Polled once, then dropped.
                let _ = std::future::poll_fn(|cx| Poll::Ready(read.as_mut().poll(cx))).await;
            }
            let next = svc.run_query(&insert("b")).await.expect("runs inside");
            assert_eq!(next.tx, active(2));
            assert!(next.messages.iter().all(|m| m.text != SETTINGS_RESET));
            assert!(outside(&svc, t).await.is_empty(), "nothing ran outside");
            svc.commit_transaction().await.expect("commits");
            assert_eq!(outside(&svc, t).await, ["a", "b"]);
        }

        /// A save that starts while BEGIN waits on the server refuses the
        /// BEGIN when its answer comes: the save would not be part of it.
        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_a_save_that_starts_during_begin_refuses_the_begin() {
            use std::future::Future;
            use std::task::Poll;
            let svc = live().await;
            {
                let mut begin = std::pin::pin!(svc.begin_transaction(TxAccess::ReadWrite));
                let first = std::future::poll_fn(|cx| Poll::Ready(begin.as_mut().poll(cx))).await;
                assert!(first.is_pending(), "BEGIN waits on the server");
                let write = svc.outside_tx().expect("no transaction is recorded yet");
                let refused = begin.await;
                assert!(
                    matches!(&refused, Err(StudioError::Refused { reason }) if reason.contains("save is still running")),
                    "{refused:?}"
                );
                drop(write);
            }
            assert!(!svc.tx_open());
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins once the save ends");
            svc.rollback_transaction().await.expect("rolls back");
        }

        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_tx_a_lost_connection_ends_the_transaction() {
            let svc = live().await;
            let t = "studio_probe_w_tx_lost";
            seed(&svc, t).await;
            let insert = |id: &str| q(&format!("INSERT INTO {t} (id, n) VALUES ('{id}', 1)"));
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            svc.run_query(&insert("a")).await.expect("inserts");
            kill_pinned(&svc, true).await;
            // The next statement finds the loss, reports it, and does not run.
            let lost = svc
                .run_query(&insert("x"))
                .await
                .expect_err("the loss is reported");
            assert!(matches!(lost, StudioError::Connection(_)), "{lost:?}");
            assert_eq!(svc.transaction().await.expect("state"), TxState::Idle);
            assert!(outside(&svc, t).await.is_empty());
            // The next statement runs on a new connection, and says so.
            let next = svc.run_query(&q("SELECT 1")).await.expect("runs");
            assert!(
                next.messages
                    .iter()
                    .any(|m| m.level == MessageLevel::Warning && m.text == SETTINGS_RESET),
                "{:?}",
                next.messages
            );
            let again = svc.run_query(&q("SELECT 1")).await.expect("runs");
            assert!(again.messages.iter().all(|m| m.text != SETTINGS_RESET));
            // COMMIT on a connection the server closed while it sat idle:
            // Studio asks first, and nothing was committed.
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            svc.run_query(&insert("b")).await.expect("inserts");
            kill_pinned(&svc, true).await;
            let gone = svc.commit_transaction().await.expect_err("lost");
            assert!(
                gone.to_string().contains("uncommitted statements are gone"),
                "{gone}"
            );
            assert!(!gone.to_string().contains("can have committed"), "{gone}");
            assert_eq!(svc.transaction().await.expect("state"), TxState::Idle);
            // COMMIT with no answer: the outcome is unknown, and no Retry.
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            svc.run_query(&insert("c")).await.expect("inserts");
            kill_pinned(&svc, false).await;
            let unknown = svc.commit_transaction().await.expect_err("no answer");
            assert!(unknown_outcome(&unknown), "{unknown:?}");
            assert_eq!(svc.transaction().await.expect("state"), TxState::Idle);
            svc.console_run(Protocol::Sql, "", "BEGIN")
                .await
                .expect("begins");
            kill_pinned(&svc, false).await;
            let unknown = svc
                .console_run(Protocol::Sql, "", "COMMIT;")
                .await
                .expect_err("no answer");
            assert!(unknown_outcome(&unknown), "{unknown:?}");
            // ROLLBACK with no answer: the server rolled back on close.
            svc.begin_transaction(TxAccess::ReadWrite)
                .await
                .expect("begins");
            kill_pinned(&svc, false).await;
            let gone = svc.rollback_transaction().await.expect_err("no answer");
            assert!(gone.to_string().contains("uncommitted statements are gone"));
            assert!(outside(&svc, t).await.is_empty());
        }

        #[tokio::test]
        #[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
        async fn live_console_and_query_share_one_transaction() {
            let svc = live().await;
            let t = "studio_probe_w_tx_console";
            seed(&svc, t).await;
            let begun = svc
                .console_run(Protocol::Sql, "", "begin;")
                .await
                .expect("begins");
            assert_eq!(begun.tx, active(0));
            assert_eq!(svc.transaction().await.expect("state"), begun.tx);
            let run = svc
                .run_query(&q(&format!("INSERT INTO {t} (id, n) VALUES ('a', 1)")))
                .await
                .expect("inserts");
            assert_eq!(run.tx, active(1));
            let seen = svc
                .console_run(Protocol::Sql, "", &format!("SELECT id FROM {t};"))
                .await
                .expect("selects");
            assert_eq!(
                seen.output,
                ConsoleOutput::Table {
                    columns: vec!["id".into()],
                    rows: vec![vec!["a".into()]],
                }
            );
            assert_eq!(seen.tx, active(2));
            // BEGIN typed into the Query page opens nothing new.
            assert!(matches!(
                svc.run_query(&q("BEGIN")).await,
                Err(StudioError::TransactionOpen)
            ));
            let done = svc
                .console_run(Protocol::Sql, "", "ROLLBACK -- undo\n")
                .await
                .expect("rolls back");
            assert_eq!(done.tx, TxState::Idle);
            assert!(outside(&svc, t).await.is_empty());
            assert!(matches!(
                svc.console_run(Protocol::Sql, "", "COMMIT").await,
                Err(StudioError::NoTransaction)
            ));
        }
    }
}
