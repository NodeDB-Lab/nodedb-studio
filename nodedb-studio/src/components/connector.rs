//! The one place a session opens.
//!
//! The manager, the switcher, the palette, and the connection dialog all
//! open sessions. Each used to carry its own copy of the task that calls the
//! seam and reconciles the result. A copy that forgot to show the error left
//! a Connect button that did nothing. This helper keeps the rules in one
//! spot: the result goes through `apply_connect`, the error goes to the
//! app-wide error bar, and a success closes the manager.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::services::backend::Backend;
use crate::services::error::StudioError;
use crate::state::connection::{
    ActiveConnection, ConnectError, SessionId, Stamp, apply_connect, may_disconnect,
};
use crate::state::connections_registry::Credentials;
use crate::state::ui::ManagerOpen;

/// Handles for opening a session. Cheap to clone into a handler.
#[derive(Clone)]
pub struct Connector {
    backend: Rc<dyn Backend>,
    active: Signal<Option<ActiveConnection>>,
    session: SessionId,
    error: Signal<ConnectError>,
    manager: Signal<ManagerOpen>,
}

pub fn use_connector() -> Connector {
    Connector {
        backend: use_context(),
        active: use_context(),
        session: use_context(),
        error: use_context(),
        manager: use_context(),
    }
}

impl Connector {
    /// Open the session and report whether it opened. A failure leaves the
    /// current session as it was and shows its error in the error bar.
    pub async fn run(&self, name: &str, creds: &Credentials) -> bool {
        let (mut active, mut session, mut error, mut manager) =
            (self.active, self.session.0, self.error, self.manager);
        // A stale error goes the moment a new attempt starts.
        error.set(ConnectError(None));
        let result = self.backend.connect(name, creds).await;
        let failure = apply_connect(&mut active.write(), &mut session.write(), result);
        let opened = failure.is_none();
        error.set(ConnectError(failure));
        if opened {
            manager.set(ManagerOpen(false));
            self.end_impersonation();
        }
        opened
    }

    /// End the impersonation session of the connection the user left. The
    /// task does not hold the new session back. The page that lists the
    /// session can be hidden now, so an error goes to the error bar.
    fn end_impersonation(&self) {
        let (backend, mut error) = (self.backend.clone(), self.error);
        spawn_forever(async move {
            let Ok(Some(grant)) = backend.active_impersonation().await else {
                return;
            };
            if let Err(e) = backend.stop_impersonating().await {
                error.set(ConnectError(Some(StudioError::Refused {
                    reason: format!(
                        "The impersonation of {} is still open: {e}. It ends by itself within {} seconds of its start.",
                        grant.target_label, grant.expires_in_secs
                    ),
                })));
            }
        });
    }

    /// Open the session in a task that outlives the caller. The popover, the
    /// palette, and the manager unmount the moment the attempt starts, and a
    /// scope-bound task would die at its first await.
    pub fn start(&self, name: String, creds: Credentials) {
        let me = self.clone();
        spawn_forever(async move {
            me.run(&name, &creds).await;
        });
    }

    /// Close the session, unless it holds an open transaction. Then it
    /// stays, and the error bar says to commit or roll back first.
    pub fn disconnect(&self) {
        let me = self.clone();
        let stamp = Stamp::of(me.session.0);
        spawn_forever(async move {
            let (mut active, mut error, mut session) = (me.active, me.error, me.session.0);
            let verdict = may_disconnect(me.backend.transaction().await);
            // Another session opened meanwhile: this one is already gone.
            if !stamp.live() {
                return;
            }
            let refused = verdict.is_err();
            error.set(ConnectError(verdict.err()));
            if !refused {
                active.set(None);
                // The session is over: a reply that lands now is from it.
                *session.write() += 1;
                me.end_impersonation();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::scope_tests::{CONNECTION, at_app, connect, mount, settle};
    use crate::models::auth::ImpersonateRequest;

    fn connector(dom: &VirtualDom) -> Connector {
        Connector {
            backend: at_app(dom),
            active: at_app(dom),
            session: at_app(dom),
            error: at_app(dom),
            manager: at_app(dom),
        }
    }

    /// Leaving a connection ends its impersonation, by a switch or by a
    /// disconnect.
    #[tokio::test]
    async fn an_impersonation_ends_with_its_connection() {
        for switch in [true, false] {
            let mut dom = mount();
            connect(&mut dom, CONNECTION, false).await;
            let me = connector(&dom);
            let users = me.backend.search_users(None, None, None).await;
            let user_id = users.expect("the mock lists")[0].id.clone();
            let req = ImpersonateRequest {
                user_id,
                reason: "test".into(),
                ttl_secs: None,
            };
            me.backend.impersonate_user(&req).await.expect("a grant");
            dom.in_scope(ScopeId::APP, || {
                if switch {
                    let creds = Credentials {
                        username: "alice".into(),
                        ..Credentials::default()
                    };
                    me.start(CONNECTION.into(), creds);
                } else {
                    me.disconnect();
                }
            });
            settle(&mut dom).await;
            let open = me.backend.active_impersonation().await.expect("reads");
            let error = dom.in_runtime(|| me.error.peek().0.as_ref().map(|e| e.to_string()));
            assert!(open.is_none(), "switch: {switch}, {error:?}");
        }
    }
}
