//! Root component: provides global state and the top-level state machine.
//!
//! Two states, handled by a root conditional rather than by routing, because
//! the Connection Manager is not a route: the Router mounts inside `Studio`.
//!   - Disconnected -> `ConnectionManager` (full screen, no studio chrome)
//!   - Connected    -> `Studio`, with the manager over it on demand
//!
//! Global state is exposed as fine-grained signals via context. The backend
//! seam is a `dyn Backend` behind an `Rc`: the NodeDB client by default, the
//! mock when `NODEDB_STUDIO_BACKEND=mock`.

use std::rc::Rc;

use dioxus::prelude::*;

use crate::components::icon::{Ico, Icon};
use crate::components::typing::KEEP_TYPED;
use crate::modals::ModalHost;
use crate::models::notification::Notification;
use crate::services::MockConnectionService;
use crate::services::async_state::AsyncState;
use crate::services::backend::Backend;
use crate::services::nodedb::NodeDbConnectionService;
use crate::state::auth_admin::MintedScim;
use crate::state::connection::{ActiveConnection, ConnectError, ScopeEpoch, SessionId};
use crate::state::connection_form::ConnectionForm;
use crate::state::connections_registry::SavedConnection;
use crate::state::console::ConsoleState;
use crate::state::explorer::{RecordView, RecordsEpoch, TransferNotice};
use crate::state::persist::{PREFERENCES, PersistMode, Store, WORKSPACE};
use crate::state::preferences::Preferences;
use crate::state::query::{QueryWorkspace, TxEpoch};
use crate::state::record_editor::{DeleteRequest, RecordEditor};
use crate::state::ui::{
    ManagerOpen, ManagerSelection, ModalKind, PaletteQuery, Popover, PrefsPane,
};
use crate::state::workspace::Workspace;
use crate::views::connections::ConnectionManager;
use crate::views::studio_shell::Studio;

// Order matters: later sheets override earlier ones.
const TOKENS: Asset = asset!("/assets/tokens.css");
const BASE: Asset = asset!("/assets/base.css");
const CONTROLS: Asset = asset!("/assets/controls.css");
const SHELL: Asset = asset!("/assets/shell.css");
const PANELS: Asset = asset!("/assets/panels.css");
const CONNECTIONS: Asset = asset!("/assets/connections.css");
const OVERLAYS: Asset = asset!("/assets/overlays.css");
const EXPLORER: Asset = asset!("/assets/explorer.css");
const WORKBENCH: Asset = asset!("/assets/workbench.css");
const DESIGNER: Asset = asset!("/assets/designer.css");
const EVENTS: Asset = asset!("/assets/events.css");
const GRAPH: Asset = asset!("/assets/graph.css");
const VECTOR: Asset = asset!("/assets/vector.css");
const TIMESERIES: Asset = asset!("/assets/timeseries.css");
const SPATIAL: Asset = asset!("/assets/spatial.css");
const SEARCH: Asset = asset!("/assets/search.css");
const CLUSTER: Asset = asset!("/assets/cluster.css");
const SYNC: Asset = asset!("/assets/sync.css");
const ADMIN: Asset = asset!("/assets/admin.css");

/// Quiet period before a changed preference or layout is written to disk.
const SAVE_DELAY: std::time::Duration = std::time::Duration::from_millis(400);

/// Writes `value` to `store` once it has stopped changing for `SAVE_DELAY`.
/// The first run only records the loaded value: nothing changed yet.
fn use_debounced_save<T>(value: Signal<T>, store: Store, mode: PersistMode)
where
    T: serde::Serialize + 'static,
{
    let mut generation = use_signal(|| 0u64);
    use_effect(move || {
        // Reading subscribes the effect to every change of `value`.
        let _changed = value.read();
        let mine = *generation.peek() + 1;
        generation.set(mine);
        if mine == 1 {
            return;
        }
        spawn(async move {
            tokio::time::sleep(SAVE_DELAY).await;
            if *generation.peek() == mine {
                store.save(mode, &*value.peek());
            }
        });
    });
}

/// Turns off autocorrect, autocapitalize and spellcheck on every text field
/// as it takes focus. Studio's fields hold identifiers, hosts and SQL: the
/// system corrects `nodedb` to `Nodded`.
const NO_AUTOCORRECT: &str = r#"document.addEventListener('focusin', (e) => {
  const t = e.target;
  if (t.matches && t.matches('input, textarea')) {
    t.setAttribute('autocorrect', 'off');
    t.setAttribute('autocapitalize', 'off');
    t.spellcheck = false;
  }
}, true);"#;

/// The one place that moves focus. WebKit leaves three gaps. It honors
/// `autofocus` once per page load, and the app is one page. A clicked button
/// takes no focus on macOS, so Esc misses the menu it opened. And when the
/// focused element goes, focus drops to `<body>`, outside the root that
/// handles the app's keys.
///
/// Esc closes the menu on top, before the sheet or dialog under it: it
/// clicks the button beside the menu, the one that says `aria-haspopup` or
/// `aria-expanded` and closes it on a second click.
const FOCUS: &str = r#"document.addEventListener('click', (e) => {
  const button = e.target.closest && e.target.closest('button');
  if (button) button.focus({ preventScroll: true });
}, true);
document.addEventListener('keydown', (e) => {
  if (e.key !== 'Escape' || e.isComposing) return;
  const menu = [...document.querySelectorAll('.popover')].pop();
  const opener = menu && menu.parentElement.querySelector(
    ':scope > button[aria-haspopup], :scope > button[aria-expanded], :scope > .btn-group > button[aria-haspopup]');
  if (!opener) return;
  e.preventDefault();
  e.stopPropagation();
  opener.click();
}, true);
new MutationObserver((changes) => {
  for (const change of changes) {
    for (const n of change.addedNodes) {
      if (!n.querySelector) continue;
      const find = (q) => (n.matches(q) ? n : n.querySelector(q));
      const sheet = find('.sheet');
      if (sheet) sheet.tabIndex = -1;
      const target = find('[autofocus]') || sheet;
      if (target) target.focus();
    }
  }
  if (document.activeElement === document.body) {
    const root = document.querySelector('.studio-root');
    if (root) root.focus();
  }
}).observe(document.documentElement, { childList: true, subtree: true });"#;

/// The environment variable that selects the backend.
const BACKEND_ENV: &str = "NODEDB_STUDIO_BACKEND";

/// Which backend serves the app. A root context of this type wins over the
/// environment: the tests and the screenshot run put `Mock` there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Mock,
    Native,
}

/// The backend `value` of `NODEDB_STUDIO_BACKEND` selects. Unset, empty, and
/// `native` select the NodeDB client. Any other value but `mock` is a mistake:
/// it warns and uses the client.
fn backend_from(value: Option<&str>) -> BackendKind {
    match value.map(str::trim) {
        None | Some("") | Some("native") => BackendKind::Native,
        Some("mock") => BackendKind::Mock,
        Some(other) => {
            tracing::warn!(
                "{BACKEND_ENV}={other:?} is not a backend: use \"native\" or \"mock\". Using native."
            );
            BackendKind::Native
        }
    }
}

// Dioxus components are PascalCase by convention; `App` is the root component.
#[allow(non_snake_case)]
pub fn App() -> Element {
    // The single seam to the outside world, provided as a trait object. Built
    // once: a resource re-runs with the closure from the latest render, so an
    // instance per render answers those re-runs from fresh state (a connection
    // switch undid mark-all-read).
    let service: Rc<dyn Backend> = use_context_provider(|| {
        // `try_consume_context`, not `try_use_context`: this closure runs
        // inside a hook, and a hook called from a hook panics.
        let kind = try_consume_context::<BackendKind>()
            .unwrap_or_else(|| backend_from(std::env::var(BACKEND_ENV).ok().as_deref()));
        match kind {
            BackendKind::Mock => Rc::new(MockConnectionService::ready()) as Rc<dyn Backend>,
            BackendKind::Native => {
                let mode = try_consume_context::<PersistMode>().unwrap_or(PersistMode::DEFAULT);
                Rc::new(NodeDbConnectionService::with_keychain(mode)) as Rc<dyn Backend>
            }
        }
    });
    let active = use_context_provider(|| Signal::new(None::<ActiveConnection>));
    // The active connection's name. Per-connection reads subscribe to this,
    // not to `active`: a database pick or a failed switch also writes
    // `active`, and neither changes what the connection's server answers.
    let conn_name = use_memo(move || active.read().as_ref().map(|c| c.name.clone()));
    use_context_provider(|| conn_name);
    // The backend session, counted by the connector. Readers use the memo, so
    // a failed connect, which also writes the counter, wakes no one.
    let session = use_context_provider(|| SessionId(Signal::new(0)));
    let session_now = use_memo(move || session.0());
    // The studio counts its mounts here. A root context: tasks run at the
    // root and read it there.
    use_hook(|| dioxus::core::provide_root_context(ScopeEpoch(Signal::new(0))));
    let mut registry = use_context_provider(|| Signal::new(Vec::<SavedConnection>::new()));
    // Single source of truth for notifications: the bell badge AND the popover
    // read this one store; user actions (mark-all-read / click) mutate it.
    let mut notifications =
        use_context_provider(|| Signal::new(AsyncState::<Vec<Notification>>::Loading));
    // Personal state from disk: preferences and workspace layout. Each change
    // is written back after a short quiet period, so a panel drag writes once
    // when it settles, not on every pointer move.
    let persist = try_use_context::<PersistMode>().unwrap_or(PersistMode::DEFAULT);
    let prefs = use_context_provider(|| Signal::new(PREFERENCES.load::<Preferences>(persist)));
    let workspace = use_context_provider(|| Signal::new(WORKSPACE.load::<Workspace>(persist)));
    use_debounced_save(prefs, PREFERENCES, persist);
    use_debounced_save(workspace, WORKSPACE, persist);
    // Modal state is provided here (not in Studio) because Preferences is
    // reachable while disconnected and via Cmd+, in either state.
    let mut modal = use_context_provider(|| Signal::new(None::<ModalKind>));
    // The open header popover and the command palette. Studio-only in use, but
    // provided here so the root key handler below can open and close them.
    let mut popover = use_context_provider(|| Signal::new(None::<Popover>));
    let mut palette = use_context_provider(|| Signal::new(false));
    // The palette's search text, above the palette so a scene can type into it.
    // Each opening starts with none.
    let mut palette_query = use_context_provider(|| PaletteQuery(Signal::new(String::new())));
    use_effect(move || {
        if !palette() {
            palette_query.0.set(String::new());
        }
    });
    // The connection dialog's fields. The opener fills them, and the dialog
    // clears them (the secret included) when it closes.
    use_context_provider(|| Signal::new(ConnectionForm::blank()));
    // The record dialogs read what their opener put here. The Explorer's
    // view of its collection and the write counter sit above both the studio
    // and the modal host, which are siblings.
    use_context_provider(|| Signal::new(None::<RecordEditor>));
    use_context_provider(|| Signal::new(None::<DeleteRequest>));
    use_context_provider(|| RecordsEpoch(Signal::new(0)));
    use_context_provider(|| TransferNotice(Signal::new(None)));
    use_context_provider(|| MintedScim(Signal::new(None)));
    use_context_provider(|| Signal::new(RecordView::default()));
    // The Query tabs and the Console transcript outlive their pages, and the
    // sidebar badge counts the tabs. The transaction counter wakes every
    // reader of the session's transaction after a change.
    use_context_provider(|| Signal::new(QueryWorkspace::default()));
    use_context_provider(|| Signal::new(ConsoleState::default()));
    use_context_provider(|| TxEpoch(Signal::new(0)));
    // Whether the manager shows over an open session, and which connection it
    // highlights.
    let mut manager = use_context_provider(|| Signal::new(ManagerOpen::default()));
    use_context_provider(|| Signal::new(ManagerSelection::default()));
    // Connect failures are provided here, not inside the views that start them:
    // the command palette and the switch popover both close on click, so an
    // error they owned would be dropped before it could render.
    let mut connect_error = use_context_provider(|| Signal::new(ConnectError(None)));
    // After the providers above: the connector reads all four from context.
    let connector = crate::components::connector::use_connector();

    // Seed the registry + notification feed asynchronously, at the seam. The
    // mock resolves instantly; the real client awaits the network. The guard
    // rule: clone the Rc before the async block and `.set()` the signals only
    // AFTER the await resolves — never hold a read/write guard across `.await`.
    // The Resource handle is shared via context so a view (the notification
    // popover's Retry) can reload the feed.
    let reload_feed = {
        let svc = service.clone();
        use_resource(move || {
            let svc = svc.clone();
            // The feed belongs to the connection. Reading its name here
            // subscribes the resource, so connecting, switching or
            // disconnecting re-reads it instead of leaving the previous
            // connection's bell up. The session id: a reconnect under the
            // same name can reach another server.
            let _conn = (conn_name(), session_now());
            async move {
                // Reset to Loading at the start of each (re)load so a Retry shows
                // the spinner. `.set()` holds no guard across the awaits below.
                notifications.set(AsyncState::Loading);
                if let Ok(conns) = svc.list_connections().await {
                    registry.set(conns);
                }
                // Map the seam result straight into the store: Ok(empty)->Empty,
                // Ok(data)->Loaded, Err->Error.
                notifications.set(AsyncState::from_value(Some(svc.notifications().await)));
            }
        })
    };
    use_context_provider(|| reload_feed);

    // Every app key, in one handler on the root. A key reaches a handler only
    // from a focused element inside it, and a click focuses the nearest
    // focusable ancestor: this root for a click in a modal, which renders
    // outside the studio's `.app`. Keys split across the two went dead
    // whenever focus sat on the wrong one.
    let on_key = move |e: KeyboardEvent| {
        // A key pressed while an IME composes text belongs to the IME: Esc
        // there cancels the candidate, not the modal around the input.
        if e.is_composing() {
            return;
        }
        let meta = e.modifiers().meta() || e.modifiers().ctrl();
        // Keys that act on a session need one, and need the studio in view.
        let connected = active.peek().is_some() && !manager.peek().0;
        match e.key() {
            Key::Character(c) if meta && c == "k" && connected => {
                e.prevent_default();
                palette.set(true);
            }
            Key::Character(c) if meta && c == "d" && connected => {
                e.prevent_default();
                connector.disconnect();
            }
            // Not over an open modal: replacing it discards what was typed there.
            Key::Character(c) if meta && c == "," && modal.peek().is_none() => {
                e.prevent_default();
                modal.set(Some(ModalKind::Preferences(PrefsPane::Appearance)));
            }
            Key::Escape => {
                palette.set(false);
                popover.set(None);
                modal.set(None);
            }
            _ => {}
        }
    };
    use_effect(move || {
        if conn_name.read().is_none() {
            // A reconnect must not reopen these.
            palette.set(false);
            popover.set(None);
            manager.set(ManagerOpen::default());
        }
    });
    // Rendered through the same component every failed read uses, so the markup
    // and styling live in one place. It is fixed-position and above the modal
    // scrim: `html, body` are `100vh; overflow: hidden`, so a banner in normal
    // flow would push the footer off-screen, and a failed "Save & connect"
    // has to be readable without closing the form that caused it.
    // `retriable` is deliberately false: the way
    // to retry a connect is the Connect button the user just pressed, which is
    // still on screen, and a second affordance here would need the name and
    // credentials of the attempt that failed. The message clears when the next
    // attempt starts (see the call sites) or succeeds.
    let connect_error_msg = connect_error.read().0.as_ref().map(|e| e.to_string());
    let attrs = prefs.read().root_attrs();
    let managing = manager.read().0;
    // The scope: the backend session plus the database. A new scope drops the
    // whole studio and builds it again, so every read runs again and every
    // dialog and selection inside it goes. The name too: the scene runner
    // sets `active` without the connector.
    let scope = active
        .read()
        .as_ref()
        .map(|c| format!("{}/{}/{}", session_now(), c.name, c.current_database));

    // The screenshot scene runner, when that feature is built. It renders
    // first so the scene target it provides exists before the studio mounts.
    #[cfg(all(feature = "screenshots", target_os = "linux"))]
    let scene_driver = rsx! { crate::screenshots::ScreenshotDriver {} };
    #[cfg(not(all(feature = "screenshots", target_os = "linux")))]
    let scene_driver = rsx! {};

    rsx! {
        document::Stylesheet { href: TOKENS }
        document::Stylesheet { href: BASE }
        document::Stylesheet { href: CONTROLS }
        document::Stylesheet { href: SHELL }
        document::Stylesheet { href: PANELS }
        document::Stylesheet { href: CONNECTIONS }
        document::Stylesheet { href: OVERLAYS }
        document::Stylesheet { href: EXPLORER }
        document::Stylesheet { href: WORKBENCH }
        document::Stylesheet { href: DESIGNER }
        document::Stylesheet { href: EVENTS }
        document::Stylesheet { href: GRAPH }
        document::Stylesheet { href: VECTOR }
        document::Stylesheet { href: TIMESERIES }
        document::Stylesheet { href: SPATIAL }
        document::Stylesheet { href: SEARCH }
        document::Stylesheet { href: CLUSTER }
        document::Stylesheet { href: SYNC }
        document::Stylesheet { href: ADMIN }
        document::Script { {NO_AUTOCORRECT} }
        document::Script { {FOCUS} }
        document::Script { {KEEP_TYPED} }
        {scene_driver}
        div {
            class: "studio-root",
            "data-theme": attrs.theme,
            "data-density": attrs.density,
            "data-font-size": attrs.font_size,
            "data-editor-font": attrs.editor_font,
            "data-motion": attrs.motion,
            tabindex: "-1",
            onkeydown: on_key,
        if let Some(msg) = connect_error_msg {
            div { class: "callout err connect-error-bar", role: "alert",
                Ico { icon: Icon::CircleAlert, size: 16 }
                span { class: "notice-text", "{msg}" }
                button {
                    class: "icon-btn sm",
                    title: "Dismiss",
                    "aria-label": "Dismiss message",
                    onclick: move |_| connect_error.set(ConnectError(None)),
                    Ico { icon: Icon::X, size: 16 }
                }
            }
        }
        // The studio stays mounted behind the manager, so a visit to Manage
        // connections keeps its tabs and selections.
        if let Some(scope) = scope {
            div { class: "studio-host", hidden: managing,
                // A list of one: the diff compares keys only between list
                // items, and ignores the key of a lone child.
                for key in [scope] {
                    Studio { key: "{key}" }
                }
            }
        }
        if active.read().is_none() || managing {
            ConnectionManager {}
        }
        // Overlays everything; renders nothing when no modal is open.
        ModalHost {}
        }
    }
}

#[cfg(test)]
mod backend_tests {
    use super::{BackendKind, backend_from};

    #[test]
    fn backend_choice() {
        assert_eq!(backend_from(None), BackendKind::Native);
        assert_eq!(backend_from(Some("")), BackendKind::Native);
        assert_eq!(backend_from(Some("mock")), BackendKind::Mock);
        assert_eq!(backend_from(Some("native")), BackendKind::Native);
        assert_eq!(backend_from(Some(" mock ")), BackendKind::Mock);
        assert_eq!(backend_from(Some("mok")), BackendKind::Native);
    }
}

/// The studio is mounted once per scope. Proven on the mounted `App` with
/// the mock: the old studio's signals are gone after each scope change.
#[cfg(test)]
pub(crate) mod scope_tests {
    use std::rc::Rc;
    use std::time::Duration;

    use dioxus::dioxus_core::NoOpMutations;
    use dioxus::prelude::*;

    use super::{App, BackendKind};
    use crate::services::backend::Backend;
    use crate::services::error::StudioError;
    use crate::state::admin::AdminUi;
    use crate::state::connection::{
        ActiveConnection, SessionId, Stamp, apply_connect, apply_database_switch,
    };
    use crate::state::console::ConsoleState;
    use crate::state::explorer::{RecordView, Selected, TransferNotice};
    use crate::state::persist::PersistMode;
    use crate::state::query::{QueryWorkspace, RunState};
    use crate::state::ui::{ModalKind, PaletteQuery};

    pub(crate) const CONNECTION: &str = "staging-cluster";

    pub(crate) fn mount() -> VirtualDom {
        let mut dom = VirtualDom::new(App)
            .with_root_context(BackendKind::Mock)
            .with_root_context(PersistMode::Off);
        dom.rebuild_in_place();
        dom
    }

    pub(crate) fn at_app<T: Clone + 'static>(dom: &VirtualDom) -> T {
        dom.in_scope(ScopeId::APP, consume_context::<T>)
    }

    /// A context the studio provides, read from any scope inside it.
    pub(crate) fn in_studio<T: Clone + 'static>(dom: &VirtualDom) -> Option<T> {
        (0..10_000).map(ScopeId).find_map(|id| {
            dom.get_scope(id)?;
            dom.in_scope(id, try_consume_context::<T>)
        })
    }

    /// Connect as the connector does: the seam, then `apply_connect`.
    pub(crate) async fn connect(dom: &mut VirtualDom, name: &str, fail: bool) {
        let backend: Rc<dyn Backend> = at_app(dom);
        let saved = backend.list_connections().await.expect("the mock lists");
        let entry = saved.iter().find(|c| c.name == name).expect("saved");
        let result = match fail {
            false => backend.connect(name, &entry.credentials()).await,
            true => Err(StudioError::NotConnected),
        };
        let mut active: Signal<Option<ActiveConnection>> = at_app(dom);
        let mut id = at_app::<SessionId>(dom).0;
        dom.in_runtime(|| apply_connect(&mut active.write(), &mut id.write(), result));
        dom.render_immediate(&mut NoOpMutations);
    }

    /// Draw until nothing is left to do.
    pub(crate) async fn settle(dom: &mut VirtualDom) {
        dom.render_immediate(&mut NoOpMutations);
        while tokio::time::timeout(Duration::from_millis(20), dom.wait_for_work())
            .await
            .is_ok()
        {
            dom.render_immediate(&mut NoOpMutations);
        }
    }

    #[tokio::test]
    async fn the_palette_opens_with_no_search() {
        let mut dom = mount();
        settle(&mut dom).await;
        let mut open: Signal<bool> = at_app(&dom);
        let mut query = at_app::<PaletteQuery>(&dom).0;
        dom.in_runtime(|| {
            open.set(true);
            query.set("admin".to_string());
        });
        settle(&mut dom).await;
        assert_eq!(dom.in_runtime(|| query.peek().clone()), "admin");
        dom.in_runtime(|| open.set(false));
        settle(&mut dom).await;
        assert_eq!(dom.in_runtime(|| query.peek().clone()), "");
    }

    /// State that names the open scope's objects: a Query result bound to a
    /// saved query, a Query notice, an open record dialog, a record search,
    /// an export notice, a running Console command, an Administration
    /// filter. Returns the stamp a task of this scope takes.
    fn dirty(dom: &VirtualDom) -> Stamp {
        let mut query: Signal<QueryWorkspace> = at_app(dom);
        let mut modal: Signal<Option<ModalKind>> = at_app(dom);
        let mut console: Signal<ConsoleState> = at_app(dom);
        let mut transfer = at_app::<TransferNotice>(dom).0;
        let mut view: Signal<RecordView> = at_app(dom);
        let admin: AdminUi = in_studio(dom).expect("studio");
        dom.in_runtime(|| {
            view.write().text = "old".into();
            let mut w = query.write();
            let id = w.new_tab("main");
            if let Some(tab) = w.tab_mut(id) {
                tab.set_sql("SELECT 1".into());
                tab.saved = Some("q-new-1".into());
                tab.run = RunState::Failed("from the old scope".into());
            }
            w.notice = Some("refused in the old scope".into());
            modal.set(Some(ModalKind::RecordEditor));
            transfer.set(Some("export failed in the old scope".into()));
            console.write().busy = true;
            admin.access.clone().write().filter = "old".into();
        });
        dom.in_scope(ScopeId::APP, Stamp::now)
    }

    /// The old studio is gone, and what named the old scope with it. Query
    /// text stays, and its saved-query binding stays only in the same
    /// session. The old scope's stamp is stale. A late write to the old
    /// studio's state does not panic and does not reach the new one.
    fn assert_rebuilt(
        dom: &VirtualDom,
        old: Signal<Option<Selected>>,
        old_admin: AdminUi,
        stamp: Stamp,
        same_session: bool,
    ) {
        assert!(!stamp.live(), "the old scope's stamp is still live");
        assert!(old.try_peek().is_err(), "the old studio is still mounted");
        let new = in_studio::<Signal<Option<Selected>>>(dom).expect("a new studio");
        assert_ne!(new, old);
        dom.in_runtime(|| old_admin.access.clone().write().filter = "late".into());
        let admin: AdminUi = in_studio(dom).expect("studio");
        assert_eq!(admin.access.peek().filter, "");
        let query: Signal<QueryWorkspace> = at_app(dom);
        let tab = query.peek().active().cloned().expect("the tab stays");
        assert_eq!(tab.sql, "SELECT 1");
        assert_eq!(tab.run, RunState::Idle);
        let binding = same_session.then(|| "q-new-1".to_string());
        assert_eq!(tab.saved, binding);
        assert_eq!(query.peek().notice, None);
        assert_eq!(*at_app::<Signal<Option<ModalKind>>>(dom).peek(), None);
        assert_eq!(*at_app::<TransferNotice>(dom).0.peek(), None);
        assert_eq!(
            *at_app::<Signal<RecordView>>(dom).peek(),
            RecordView::default()
        );
        // A command still running keeps the prompt: its reply frees it.
        assert!(at_app::<Signal<ConsoleState>>(dom).peek().busy);
    }

    #[tokio::test]
    async fn a_database_pick_mounts_a_new_studio() {
        let mut dom = mount();
        connect(&mut dom, CONNECTION, false).await;
        let old: Signal<Option<Selected>> = in_studio(&dom).expect("studio");
        let old_admin: AdminUi = in_studio(&dom).expect("studio");
        let stamp = dirty(&dom);

        let backend: Rc<dyn Backend> = at_app(&dom);
        let mut active: Signal<Option<ActiveConnection>> = at_app(&dom);
        let current = active.peek().as_ref().map(|c| c.current_database.clone());
        let dbs = backend.databases().await.expect("the mock lists");
        let other = dbs.into_iter().find(|d| Some(d) != current.as_ref());
        let other = other.expect("a second database");
        let result = backend.select_database(&other).await;
        dom.in_runtime(|| apply_database_switch(&mut active.write(), &other, result));
        dom.render_immediate(&mut NoOpMutations);

        assert_rebuilt(&dom, old, old_admin, stamp, true);
    }

    #[tokio::test]
    async fn a_reconnect_under_the_same_name_mounts_a_new_studio() {
        let mut dom = mount();
        connect(&mut dom, CONNECTION, false).await;
        let old: Signal<Option<Selected>> = in_studio(&dom).expect("studio");
        let old_admin: AdminUi = in_studio(&dom).expect("studio");
        let stamp = dirty(&dom);

        // A failed attempt keeps the session, and so the studio.
        connect(&mut dom, CONNECTION, true).await;
        assert!(
            old.try_peek().is_ok(),
            "a failed connect rebuilt the studio"
        );

        connect(&mut dom, CONNECTION, false).await;
        assert_rebuilt(&dom, old, old_admin, stamp, false);
    }

    /// A task that lands while no studio is mounted finds its stamp stale.
    #[tokio::test]
    async fn a_disconnect_ends_the_scope() {
        let mut dom = mount();
        connect(&mut dom, CONNECTION, false).await;
        let stamp = dom.in_scope(ScopeId::APP, Stamp::now);
        let mut active: Signal<Option<ActiveConnection>> = at_app(&dom);
        dom.in_runtime(|| active.set(None));
        dom.render_immediate(&mut NoOpMutations);

        let studio = in_studio::<Signal<Option<Selected>>>(&dom);
        assert!(studio.is_none(), "the studio is still mounted");
        assert!(!stamp.live(), "a task of the closed studio can still land");
    }
}
