//! The Console's writes. They run under `spawn_forever` and touch root
//! state only, so a command finishes when the user leaves the page.
//!
//! A command always enters the transcript, also after a database pick or
//! a session change: the user must see that it ran, or Enter runs it again.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::models::workbench::console::{ConsoleReply, Protocol};
use crate::services::backend::Backend;
use crate::services::error::StudioError;
use crate::state::connection::Stamp;
use crate::state::console::ConsoleState;
use crate::state::query::TxEpoch;

#[derive(Clone, Copy)]
pub struct Env {
    pub state: Signal<ConsoleState>,
    pub tx: TxEpoch,
}

/// Run `text` in `protocol` against `database`, and record the outcome in
/// the transcript. `clear_prompt` empties the prompt when the command ran.
async fn run(
    env: Env,
    backend: Rc<dyn Backend>,
    protocol: Protocol,
    database: String,
    text: String,
    clear_prompt: bool,
    stamp: Stamp,
) {
    let mut state = env.state;
    state.write().busy = true;
    let out = backend.console_run(protocol, &database, &text).await;
    land(env, protocol, &text, clear_prompt, stamp, out);
}

/// Record the outcome of `text`. `busy` belongs to the studio of `stamp`:
/// a newer studio cleared it, and a command of its own may hold it now.
fn land(
    env: Env,
    protocol: Protocol,
    text: &str,
    clear_prompt: bool,
    stamp: Stamp,
    out: Result<ConsoleReply, StudioError>,
) {
    let mut epoch = env.tx.0;
    let next = *epoch.peek() + 1;
    epoch.set(next);
    let mut state = env.state;
    let mut s = state.write();
    if stamp.live() {
        s.busy = false;
    }
    if clear_prompt && out.is_ok() && s.prompt == text {
        s.edit_prompt(String::new());
    }
    s.push(protocol, text, out.map_err(|e| e.to_string()));
}

/// Run the prompt. An empty prompt does nothing.
pub fn start_prompt(env: Env, backend: Rc<dyn Backend>, session_db: &str) {
    let (protocol, database, text, busy) = {
        let s = env.state.peek();
        (
            s.protocol,
            s.database.clone().unwrap_or_else(|| session_db.to_string()),
            s.prompt.clone(),
            s.busy,
        )
    };
    if busy || text.trim().is_empty() {
        return;
    }
    let stamp = Stamp::now();
    spawn_forever(async move { run(env, backend, protocol, database, text, true, stamp).await });
}

/// Run an earlier command again, in its own protocol.
pub fn start_rerun(
    env: Env,
    backend: Rc<dyn Backend>,
    session_db: &str,
    protocol: Protocol,
    text: String,
) {
    let database = {
        let mut state = env.state;
        let mut s = state.write();
        if s.busy {
            return;
        }
        s.set_protocol(protocol);
        s.database.clone().unwrap_or_else(|| session_db.to_string())
    };
    let stamp = Stamp::now();
    spawn_forever(async move { run(env, backend, protocol, database, text, false, stamp).await });
}

#[cfg(test)]
mod tests {
    use dioxus::core::provide_root_context;

    use super::*;
    use crate::models::workbench::console::{ConsoleOutput, ConsoleReply};
    use crate::services::error::StudioError;
    use crate::state::connection::ScopeEpoch;

    fn deleted() -> Result<ConsoleReply, StudioError> {
        Ok(ConsoleReply {
            output: ConsoleOutput::Text(vec!["DELETE 4".into()]),
            elapsed_ms: 3,
            tx: Default::default(),
            notes: Vec::new(),
        })
    }

    /// A command that answers after the studio mounted again still enters
    /// the transcript and leaves the prompt, so Enter does not run it a
    /// second time. `busy` belongs to the new studio and stays.
    #[test]
    fn a_late_command_still_enters_the_transcript() {
        let mut dom = VirtualDom::new(|| rsx! {});
        dom.rebuild_in_place();
        dom.in_scope(ScopeId::ROOT, || {
            let mut epoch = Signal::new(0u64);
            provide_root_context(ScopeEpoch(epoch));
            let mut state = Signal::new(ConsoleState::default());
            let env = Env {
                state,
                tx: TxEpoch(Signal::new(0)),
            };
            let text = "DELETE FROM sc7_orders".to_string();
            state.write().edit_prompt(text.clone());
            let stamp = Stamp::now();
            *epoch.write() += 1;
            state.write().busy = true;

            land(env, Protocol::default(), &text, true, stamp, deleted());
            let s = state.peek();
            assert_eq!(s.entries.len(), 1);
            assert_eq!(s.prompt, "");
            assert!(s.busy);
            assert_eq!(*env.tx.0.peek(), 1);
        });
    }

    /// A prompt the user changed while the command ran keeps the new text.
    #[test]
    fn a_landing_command_leaves_a_changed_prompt() {
        let mut dom = VirtualDom::new(|| rsx! {});
        dom.rebuild_in_place();
        dom.in_scope(ScopeId::ROOT, || {
            provide_root_context(ScopeEpoch(Signal::new(0)));
            let mut state = Signal::new(ConsoleState::default());
            let env = Env {
                state,
                tx: TxEpoch(Signal::new(0)),
            };
            state.write().edit_prompt("SELECT 2".into());
            land(
                env,
                Protocol::default(),
                "SELECT 1",
                true,
                Stamp::now(),
                deleted(),
            );
            assert_eq!(state.peek().prompt, "SELECT 2");
            assert!(!state.peek().busy);
        });
    }
}
