//! The page's writes. Each runs under `spawn_forever` and touches root
//! state only, so it finishes when the user leaves the page mid-run.
//!
//! A tab names its own database, and a database pick keeps the session: a
//! result that lands after a pick is still true for its tab. So the tasks
//! check the session, not the scope. After a session change a statement
//! still says that it ran and how it ended. A counter bump always happens:
//! it only makes readers read again.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::models::workbench::query_plan::ExplainMode;
use crate::models::workbench::saved_query::SaveQuery;
use crate::models::workbench::{QueryMessage, QueryRequest, QueryRun, TxAccess};
use crate::services::backend::Backend;
use crate::services::error::StudioError;
use crate::state::connection::Stamp;
use crate::state::query::{PlanState, QueryTab, QueryWorkspace, ResultsView, RunState, TxEpoch};

/// The root signals every task writes.
#[derive(Clone, Copy)]
pub struct Env {
    pub ws: Signal<QueryWorkspace>,
    pub tx: TxEpoch,
    /// The session of the page that built this.
    pub session: Stamp,
}

impl Env {
    pub fn new(ws: Signal<QueryWorkspace>, tx: TxEpoch) -> Self {
        Self {
            ws,
            tx,
            session: Stamp::session(),
        }
    }

    fn bump_tx(self) {
        let mut epoch = self.tx.0;
        let next = *epoch.peek() + 1;
        epoch.set(next);
    }
}

/// Open `sql` in a new Query tab, where it can be read, edited, and run, and
/// show the Query page. Studio never runs it.
pub async fn open_in_query(
    mut ws: Signal<QueryWorkspace>,
    backend: Rc<dyn Backend>,
    nav: dioxus::router::Navigator,
    database: String,
    title: String,
    sql: String,
) {
    let stamp = Stamp::now();
    // The Query page restores the session's tabs once. Do that first, or the
    // restore would replace the tab opened here.
    let loaded = ws.peek().is_loaded();
    let restored = match loaded {
        true => None,
        false => backend.query_session().await.ok(),
    };
    if !stamp.live() {
        return;
    }
    if let Some(drafts) = restored {
        ws.write().restore(&drafts);
    }
    {
        let mut w = ws.write();
        let id = w.new_tab(&database);
        if let Some(tab) = w.tab_mut(id) {
            tab.title.clone_from(&title);
            tab.baseline.title = title;
            tab.set_sql(sql.clone());
            tab.baseline.sql = sql;
        }
    }
    nav.push(crate::routes::Route::Query {});
}

/// Run `request` in tab `id` and keep its result there.
pub async fn run(env: Env, backend: Rc<dyn Backend>, id: u32, request: QueryRequest) {
    let mut ws = env.ws;
    if let Some(tab) = ws.write().tab_mut(id) {
        tab.run = RunState::Running;
        tab.view = ResultsView::Results;
        tab.page = request.page;
    }
    let out = backend.run_query(&request).await;
    land_run(env, id, &request.database, out);
}

/// Keep the outcome of a run on `database` in tab `id`. When the session
/// ended or the tab moved to another database, keep only how it ended:
/// its rows are not the tab's now.
fn land_run(env: Env, id: u32, database: &str, out: Result<QueryRun, StudioError>) {
    env.bump_tx();
    let live = env.session.live();
    let mut ws = env.ws;
    if let Some(tab) = ws.write().tab_mut(id) {
        let current = live && tab.database == database;
        tab.run = match (out, current) {
            (Ok(run), true) => RunState::Done(Box::new(run)),
            (Err(e), true) => RunState::Failed(e.to_string()),
            (Ok(run), false) => RunState::Ended(ran_before(database, &run.messages)),
            (Err(e), false) => RunState::Failed(failed_before(database, &e)),
        };
    }
}

/// What a statement on `database` did, in a session or binding the tab
/// left.
fn ran_before(database: &str, messages: &[QueryMessage]) -> String {
    let said: Vec<&str> = messages.iter().map(|m| m.text.as_str()).collect();
    let said = match said.is_empty() {
        true => String::new(),
        false => format!(" It reported: {}.", said.join("; ")),
    };
    format!(
        "This statement ran on `{database}`, in a session or database this tab no longer \
         uses.{said} Its rows are not shown. Run runs it again, here."
    )
}

/// The notice for `what`, which answered after its session ended. The
/// user must know it ran, or they do it twice.
fn ended_notice(what: &str, err: Option<StudioError>) -> String {
    match err {
        None => format!("{what} ran on a session that has ended."),
        Some(e) => format!("{what} failed on a session that has ended: {e}"),
    }
}

/// The error of a statement on `database`, in a session or binding the tab
/// left.
fn failed_before(database: &str, e: &StudioError) -> String {
    format!(
        "This statement failed on `{database}`, in a session or database this tab no \
         longer uses: {e}"
    )
}

/// Plan `request` in tab `id`. Analyze runs the statement, so the
/// transaction may change.
pub async fn explain(
    env: Env,
    backend: Rc<dyn Backend>,
    id: u32,
    request: QueryRequest,
    mode: ExplainMode,
) {
    let mut ws = env.ws;
    if let Some(tab) = ws.write().tab_mut(id) {
        tab.plan = PlanState::Running;
        tab.view = ResultsView::Plan;
        tab.selected_op = None;
    }
    let out = backend.explain(&request, mode).await;
    env.bump_tx();
    let live = env.session.live();
    let database = request.database;
    if let Some(tab) = ws.write().tab_mut(id) {
        let current = live && tab.database == database;
        tab.plan = match (out, current) {
            (Ok(plan), true) => PlanState::Ready(Box::new(plan)),
            (Err(e), true) => PlanState::Failed(e.to_string()),
            (Ok(_), false) => PlanState::Ended(format!(
                "{} ran on `{database}`, in a session or database this tab no longer uses. \
                 Its plan is not shown.",
                mode.label()
            )),
            (Err(e), false) => PlanState::Failed(failed_before(&database, &e)),
        };
    }
}

/// What to do with the session's transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxOp {
    Begin(TxAccess),
    Commit,
    Rollback,
}

impl TxOp {
    fn label(self) -> &'static str {
        match self {
            TxOp::Begin(_) => "Begin",
            TxOp::Commit => "Commit",
            TxOp::Rollback => "Rollback",
        }
    }
}

pub async fn transaction(env: Env, backend: Rc<dyn Backend>, op: TxOp) {
    let mut ws = env.ws;
    let out = match op {
        TxOp::Begin(access) => backend.begin_transaction(access).await,
        TxOp::Commit => backend.commit_transaction().await,
        TxOp::Rollback => backend.rollback_transaction().await,
    };
    env.bump_tx();
    ws.write().notice = match env.session.live() {
        true => out.err().map(|e| e.to_string()),
        false => Some(ended_notice(op.label(), out.err())),
    };
}

/// Store tab `id` as a saved query. `save.id` names the query to version,
/// or is `None` for a new one.
pub async fn save(env: Env, backend: Rc<dyn Backend>, id: u32, save: SaveQuery) {
    let mut ws = env.ws;
    let out = backend.save_query(&save).await;
    ws.write().library_epoch += 1;
    // The library belongs to the session: its ids mean nothing on another.
    if !env.session.live() {
        ws.write().notice = Some(ended_notice("Save", out.err()));
        return;
    }
    match out {
        Ok(saved) => {
            let mut w = ws.write();
            if let Some(tab) = w.tab_mut(id) {
                tab.mark_saved(&saved);
            }
            w.library_selected = Some(saved.id);
            w.notice = None;
        }
        Err(e) => ws.write().notice = Some(e.to_string()),
    }
}

pub async fn delete(env: Env, backend: Rc<dyn Backend>, id: String) {
    let mut ws = env.ws;
    let out = backend.delete_saved_query(&id).await;
    ws.write().library_epoch += 1;
    // The library belongs to the session: its ids mean nothing on another.
    if !env.session.live() {
        ws.write().notice = Some(ended_notice("Delete", out.err()));
        return;
    }
    match out {
        Ok(()) => {
            let mut w = ws.write();
            w.unbind(&id);
            w.notice = None;
        }
        Err(e) => ws.write().notice = Some(e.to_string()),
    }
}

pub async fn create_folder(env: Env, backend: Rc<dyn Backend>, name: String) {
    let mut ws = env.ws;
    let out = backend.create_query_folder(&name).await;
    ws.write().library_epoch += 1;
    // The library belongs to the session: its ids mean nothing on another.
    if !env.session.live() {
        ws.write().notice = Some(ended_notice("Create folder", out.err()));
        return;
    }
    ws.write().notice = out.err().map(|e| e.to_string());
}

/// Why the tab cannot run or explain now, if it cannot.
pub fn blocked(tab: &QueryTab, active_db: &str) -> Option<String> {
    if tab.sql.trim().is_empty() {
        return Some("Type a statement first".to_string());
    }
    if tab.database != active_db {
        return Some(format!(
            "This query is bound to `{}` but the session uses `{active_db}`. \
             Switch the active database or bind the query to `{active_db}`.",
            tab.database
        ));
    }
    // A second run is refused, and its refusal replaces the first answer.
    if tab.running() {
        return Some("The statement of this tab is still running".to_string());
    }
    None
}

/// What starting a statement needs from the active tab: its id and request,
/// or the refusal to show.
fn prepare(
    ws: &mut Signal<QueryWorkspace>,
    active_db: &str,
    page: usize,
) -> Option<(u32, QueryRequest)> {
    let (id, request, refusal) = {
        let w = ws.peek();
        let tab = w.active()?;
        // No notice: it would stay on screen after the answer lands.
        if tab.running() {
            return None;
        }
        let refusal =
            blocked(tab, active_db).or_else(|| tab.check_params().err().map(|e| e.to_string()));
        (tab.id, tab.request(page), refusal)
    };
    ws.write().notice = refusal.clone();
    refusal.is_none().then_some((id, request))
}

/// Run the active tab's statement, page `page` of its rows.
pub fn start_run(env: Env, backend: Rc<dyn Backend>, active_db: &str, page: usize) {
    let mut ws = env.ws;
    if let Some((id, request)) = prepare(&mut ws, active_db, page) {
        spawn_forever(async move { run(env, backend, id, request).await });
    }
}

/// Plan the active tab's statement in `mode`, the tab's mode when the
/// server offers it.
pub fn start_explain(env: Env, backend: Rc<dyn Backend>, active_db: &str, mode: ExplainMode) {
    let mut ws = env.ws;
    if let Some((id, request)) = prepare(&mut ws, active_db, 0) {
        spawn_forever(async move { explain(env, backend, id, request, mode).await });
    }
}

/// Begin, commit, or roll back the session's transaction.
pub fn start_transaction(env: Env, backend: Rc<dyn Backend>, op: TxOp) {
    spawn_forever(async move { transaction(env, backend, op).await });
}

#[cfg(test)]
mod tests {
    use dioxus::core::provide_root_context;

    use super::*;
    use crate::models::workbench::{MessageLevel, QueryMessage};
    use crate::services::MockConnectionService;
    use crate::state::connection::{ScopeEpoch, SessionId};

    /// Run a task to its end inside the Dioxus scope. The mock answers at
    /// once.
    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("a runtime")
            .block_on(fut)
    }

    /// A second run would show its refusal in place of the first answer.
    #[test]
    fn a_tab_runs_one_statement_at_a_time() {
        let mut tab = QueryTab::blank(1, "t", "SELECT 1", "db");
        assert_eq!(blocked(&tab, "db"), None);
        tab.run = RunState::Running;
        assert!(blocked(&tab, "db").is_some_and(|why| why.contains("still running")));

        // Ctrl+Enter reaches the same guard, and leaves no notice behind.
        let mut dom = VirtualDom::new(|| rsx! {});
        dom.rebuild_in_place();
        dom.in_scope(ScopeId::ROOT, || {
            let mut ws = Signal::new(QueryWorkspace::default());
            ws.write().new_tab("db");
            if let Some(open) = ws.write().active_mut() {
                *open = tab;
            }
            assert!(ws.peek().active().is_some_and(QueryTab::running));
            assert!(prepare(&mut ws, "db", 0).is_none());
            assert_eq!(ws.peek().notice, None);
        });
    }

    /// A library write and a plan that answer after the session ended say
    /// that they ran, so the user does not do them twice. A plan that
    /// succeeded there is a notice, not a failure.
    #[test]
    fn library_writes_and_plans_on_an_ended_session_say_they_ran() {
        let mut dom = VirtualDom::new(|| rsx! {});
        dom.rebuild_in_place();
        dom.in_scope(ScopeId::ROOT, || {
            let mut session = Signal::new(1u64);
            provide_root_context(SessionId(session));
            let backend: Rc<dyn Backend> = Rc::new(MockConnectionService::ready());
            let mut ws = Signal::new(QueryWorkspace::default());
            let id = ws.write().new_tab("analytics");
            if let Some(tab) = ws.write().tab_mut(id) {
                tab.set_sql("SELECT 1".into());
            }
            let request = ws.peek().active().map(|t| t.request(0)).expect("tab");
            let env = Env::new(ws, TxEpoch(Signal::new(0)));
            *session.write() += 1;

            block_on(create_folder(env, backend.clone(), "sc7_folder".into()));
            assert_eq!(
                ws.peek().notice.as_deref(),
                Some("Create folder ran on a session that has ended.")
            );

            block_on(explain(
                env,
                backend.clone(),
                id,
                request,
                ExplainMode::Explain,
            ));
            let plan = ws.peek().active().map(|t| t.plan.clone());
            assert!(matches!(plan, Some(PlanState::Ended(_))), "{plan:?}");
        });
    }

    /// An UPDATE that changed 3 rows.
    fn updated() -> QueryRun {
        QueryRun {
            result: Default::default(),
            messages: vec![QueryMessage {
                level: MessageLevel::Info,
                text: "UPDATE: 3 rows affected".into(),
            }],
            tx: Default::default(),
        }
    }

    /// A database pick keeps the session, and the tab names its own
    /// database: its result lands. After a session change the tab says the
    /// statement ran and how it ended, without its rows, so no one runs it
    /// twice. Every landing moves the transaction counter.
    #[test]
    fn a_late_run_lands_by_session() {
        let mut dom = VirtualDom::new(|| rsx! {});
        dom.rebuild_in_place();
        dom.in_scope(ScopeId::ROOT, || {
            let mut epoch = Signal::new(0u64);
            let mut session = Signal::new(1u64);
            provide_root_context(ScopeEpoch(epoch));
            provide_root_context(SessionId(session));
            let mut ws = Signal::new(QueryWorkspace::default());
            let tx = TxEpoch(Signal::new(0));
            let id = ws.write().new_tab("analytics");
            let run_state = move || ws.peek().active().map(|t| t.run.clone());
            let tx_now = move || *tx.0.peek();
            let mut new_studio = move |new_session: bool| {
                if new_session {
                    *session.write() += 1;
                }
                *epoch.write() += 1;
                ws.write().enter_scope(*session.peek());
            };

            let env = Env::new(ws, tx);
            new_studio(false);
            land_run(env, id, "analytics", Ok(updated()));
            assert!(matches!(run_state(), Some(RunState::Done(_))));
            assert_eq!(tx_now(), 1);

            let env = Env::new(ws, tx);
            new_studio(true);
            land_run(env, id, "analytics", Ok(updated()));
            assert!(
                matches!(run_state(), Some(RunState::Ended(t)) if t.contains("3 rows affected")),
                "{:?}",
                run_state()
            );
            assert_eq!(tx_now(), 2);

            let env = Env::new(ws, tx);
            new_studio(true);
            land_run(env, id, "analytics", Err(StudioError::NotConnected));
            assert!(
                matches!(run_state(), Some(RunState::Failed(t)) if t.contains("`analytics`")),
                "{:?}",
                run_state()
            );
            assert_eq!(tx_now(), 3);
        });
    }

    /// A run that answers while disconnected lands as Ended: the disconnect
    /// ended its session. The reconnect's studio keeps that, so the user
    /// still sees that the statement ran.
    #[test]
    fn a_run_that_lands_while_disconnected_survives_the_reconnect() {
        let mut dom = VirtualDom::new(|| rsx! {});
        dom.rebuild_in_place();
        dom.in_scope(ScopeId::ROOT, || {
            let mut session = Signal::new(1u64);
            provide_root_context(SessionId(session));
            let mut ws = Signal::new(QueryWorkspace::default());
            ws.write().enter_scope(1);
            let id = ws.write().new_tab("analytics");
            let env = Env::new(ws, TxEpoch(Signal::new(0)));

            *session.write() += 1;
            land_run(env, id, "analytics", Ok(updated()));
            *session.write() += 1;
            ws.write().enter_scope(*session.peek());
            let run = ws.peek().active().map(|t| t.run.clone());
            assert!(matches!(run, Some(RunState::Ended(_))), "{run:?}");
        });
    }

    /// Rows from one database never land as current in a tab rebound to
    /// another while the statement ran: Export would write them out as the
    /// other database's.
    #[test]
    fn a_run_on_a_database_the_tab_left_does_not_land_as_current() {
        let mut dom = VirtualDom::new(|| rsx! {});
        dom.rebuild_in_place();
        dom.in_scope(ScopeId::ROOT, || {
            provide_root_context(SessionId(Signal::new(1)));
            let mut ws = Signal::new(QueryWorkspace::default());
            let tx = TxEpoch(Signal::new(0));
            let id = ws.write().new_tab("analytics");
            let env = Env::new(ws, tx);
            if let Some(tab) = ws.write().tab_mut(id) {
                tab.run = RunState::Running;
                tab.rebind("sales".into());
            }
            land_run(env, id, "analytics", Ok(updated()));
            let run = ws.peek().active().map(|t| t.run.clone());
            assert!(
                matches!(&run, Some(RunState::Ended(t)) if t.contains("`analytics`")),
                "{run:?}"
            );
        });
    }
}
