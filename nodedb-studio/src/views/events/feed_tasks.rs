//! The change feed page's writes. Each runs under `spawn_forever` and touches
//! root state only, so it finishes when the user leaves the page mid-run.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::models::feeds::{DeliveryKind, TailStart};
use crate::models::format::clock_second;
use crate::services::backend::Backend;
use crate::services::error::StudioError;
use crate::state::connection::Stamp;
use crate::state::events::EventsUi;
use crate::state::events::feeds::{EditorMode, FeedsUi, Notice, TailBusy};

/// Seconds since the epoch, UTC.
fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

/// Select feed `id`. The tail belongs to one feed, so selecting another
/// ends it.
pub async fn select(mut ui: Signal<FeedsUi>, backend: Rc<dyn Backend>, id: String) {
    let session = {
        let mut w = ui.write();
        w.selected = Some(id.clone());
        w.selected_event = None;
        w.attempts_for_event = false;
        w.confirm_delete = false;
        w.notice = None;
        if w.tail.is_for(&id) {
            None
        } else {
            w.tail.session.clone()
        }
    };
    if session.is_some() {
        stop_tail(ui, backend).await;
    }
}

/// Mark the tail busy with `what`, unless it already is. Call in the click
/// handler, before the task spawns: two opens, or a close and an open, act
/// on one group name.
pub fn claim(mut ui: Signal<FeedsUi>, what: TailBusy) -> bool {
    let mut w = ui.write();
    let free = w.busy.is_none();
    if free {
        w.busy = Some(what);
    }
    free
}

/// Open a Studio observation session on `feed`, reading from `start`, and
/// start the tail. Ends the claim `claim` marked.
pub async fn start_tail(
    mut ui: Signal<FeedsUi>,
    backend: Rc<dyn Backend>,
    feed: String,
    start: TailStart,
) {
    // Before any await: a stamp taken after the studio closed looks live.
    let stamp = Stamp::now();
    // The previous session, if any, ends first: one tail at a time.
    stop_tail(ui, backend.clone()).await;
    let opened = backend.open_feed_session(&feed, start).await;
    // After the open: the label is never earlier than the position it set.
    let opened_at = clock_second(now_secs(), 0);
    match opened {
        // The studio closed while the tail opened, and its cleanup found no
        // tail: nothing would close this one.
        Ok(session) if !stamp.live() => {
            if let Err(e) = backend.close_feed_session(&session).await {
                tracing::warn!(group = %session.group, "a late tail did not close: {e}");
            }
        }
        Ok(session) => {
            let mut w = ui.write();
            if !session.others.is_empty() {
                w.notice = Some(Notice::ok(format!(
                    "Your tail groups from other Studio windows or runs also sit on this feed: {}. Studio cannot show that their windows have closed, so it leaves them. Drop a leftover one in Query with DROP CONSUMER GROUP.",
                    session.others.join(", ")
                )));
            }
            w.tail.start(&feed, session, start, &opened_at);
        }
        Err(e) => {
            ui.write().notice = Some(Notice::err(format!("Could not start the tail: {e}")));
        }
    }
    ui.write().busy = None;
}

/// Stop the tail for a click that won `claim`, and end the claim
/// once the close is done: the next open makes a group of the same name.
pub async fn stop_claimed(mut ui: Signal<FeedsUi>, backend: Rc<dyn Backend>) {
    stop_tail(ui, backend).await;
    ui.write().busy = None;
}

/// Close Studio's session. The feed keeps delivering.
pub async fn stop_tail(mut ui: Signal<FeedsUi>, backend: Rc<dyn Backend>) {
    let session = ui.peek().tail.session.clone();
    let Some(session) = session else { return };
    ui.write().tail.stop();
    if let Err(e) = backend.close_feed_session(&session).await {
        ui.write().notice = Some(Notice::err(format!(
            "The tail stopped here, but the server did not confirm closing Studio's consumer group: {e}"
        )));
    }
}

/// Create the feed or save the edit the drawer holds.
pub async fn save_editor(mut ui: Signal<FeedsUi>, backend: Rc<dyn Backend>) {
    let Some(editor) = ui.peek().editor.clone() else {
        return;
    };
    if let Some(e) = ui.write().editor.as_mut() {
        e.busy = true;
        e.error = None;
    }
    let result = match &editor.mode {
        EditorMode::Create => backend.create_feed(&editor.draft).await,
        EditorMode::Edit { id, revision } => {
            backend.update_feed(id, *revision, &editor.draft).await
        }
    };
    let mut w = ui.write();
    match result {
        Ok(feed) => {
            w.notice = Some(Notice::ok(match editor.mode {
                EditorMode::Create => {
                    let unseen =
                        editor.draft.delivery == DeliveryKind::Webhook && feed.delivery.is_none();
                    format!(
                        "Created change feed {} ({}).{}",
                        feed.name,
                        feed.id,
                        if unseen {
                            " The server does not report webhooks back, so Studio cannot show or confirm the endpoint."
                        } else {
                            ""
                        }
                    )
                }
                EditorMode::Edit { .. } => match feed.settings.as_ref() {
                    Some(s) => format!("Saved {} at revision {}.", feed.name, s.revision),
                    None => format!("Saved {}.", feed.name),
                },
            }));
            w.selected = Some(feed.id);
            w.selected_event = None;
            w.editor = None;
            w.epoch += 1;
        }
        Err(e) => {
            if let Some(ed) = w.editor.as_mut() {
                ed.busy = false;
                ed.error = Some(e.to_string());
            }
        }
    }
}

/// Pause or resume the server's delivery of one feed.
pub async fn set_paused(
    mut ui: Signal<FeedsUi>,
    backend: Rc<dyn Backend>,
    id: String,
    paused: bool,
) {
    let result = backend.set_feed_paused(&id, paused).await;
    let mut w = ui.write();
    match result {
        Ok(feed) => {
            w.notice = Some(Notice::ok(if paused {
                format!(
                    "Paused delivery of {}. Events accumulate until you resume.",
                    feed.name
                )
            } else {
                format!("Resumed delivery of {}.", feed.name)
            }));
            w.epoch += 1;
        }
        Err(e) => w.notice = Some(Notice::err(e.to_string())),
    }
}

/// Delete one feed with its consumers and checkpoints.
pub async fn delete(mut ui: Signal<FeedsUi>, backend: Rc<dyn Backend>, id: String, name: String) {
    let result = backend.delete_feed(&id).await;
    let tail_session = ui
        .peek()
        .tail
        .is_for(&id)
        .then(|| ui.peek().tail.session.clone())
        .flatten();
    if let (Ok(()), Some(session)) = (&result, tail_session) {
        // The feed is gone, and its Studio group with it. The backend can
        // have forgotten the tail already: that refusal is no error.
        match backend.close_feed_session(&session).await {
            Ok(()) | Err(StudioError::Refused { .. }) => {}
            Err(e) => {
                tracing::warn!(group = %session.group, "a deleted feed's tail did not close: {e}")
            }
        }
    }
    let mut w = ui.write();
    match result {
        Ok(()) => {
            w.notice = Some(Notice::ok(format!("Deleted change feed {name}.")));
            w.confirm_delete = false;
            w.selected = None;
            w.selected_event = None;
            if w.tail.is_for(&id) {
                w.tail = Default::default();
            }
            w.epoch += 1;
        }
        Err(e) => {
            w.confirm_delete = false;
            w.notice = Some(Notice::err(e.to_string()));
        }
    }
}

/// Close this studio's tail when the studio closes: on a database pick, a
/// connect or a disconnect. The backend drops the tail's group on the
/// session and database that opened it. Call once, in `Studio`.
// ponytail: at a quit the close never runs. The group stays on the server
// until a later run on this machine opens a tail on the feed and drops it.
// A synchronous close at exit lifts that.
pub fn use_tail_cleanup() {
    let ui = use_context::<EventsUi>().feeds;
    let backend = use_context::<Rc<dyn Backend>>();
    use_drop(move || {
        let session = ui.try_peek().ok().and_then(|u| u.tail.session.clone());
        if let Some(session) = session {
            spawn_forever(async move {
                if let Err(e) = backend.close_feed_session(&session).await {
                    tracing::warn!(group = %session.group, "a closed studio's tail did not close: {e}");
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use dioxus::dioxus_core::NoOpMutations;

    use super::*;
    use crate::models::feeds::FeedSession;
    use crate::services::MockConnectionService;
    use crate::services::feed_data::FeedData;
    use crate::state::connection::ScopeEpoch;

    #[derive(Props, Clone)]
    struct Root {
        backend: Rc<dyn Backend>,
        session: FeedSession,
    }

    impl PartialEq for Root {
        fn eq(&self, other: &Self) -> bool {
            self.session == other.session
        }
    }

    /// The app root with one studio in it, which `Signal<bool>` unmounts.
    #[allow(non_snake_case)]
    fn App(props: Root) -> Element {
        use_hook(|| dioxus::core::provide_root_context(ScopeEpoch(Signal::new(0))));
        use_context_provider(|| props.backend.clone());
        let events = EventsUi::provide();
        let open = use_context_provider(|| Signal::new(true));
        let session = props.session.clone();
        use_hook(move || events.feeds.clone().write().tail.session = Some(session));
        rsx! {
            if open() {
                Studio {}
            }
        }
    }

    /// A studio's end makes its stamps stale, as `Studio` does.
    #[component]
    fn Studio() -> Element {
        let mut epoch = use_hook(|| consume_context::<ScopeEpoch>().0);
        use_drop(move || *epoch.write() += 1);
        use_tail_cleanup();
        rsx! {}
    }

    /// One open at a time: two opens share one group. A Start waits until
    /// the open before it ends, failed or not.
    #[tokio::test]
    async fn a_start_waits_until_the_open_before_it_ends() {
        let mock = Rc::new(MockConnectionService::ready());
        let old = mock
            .open_feed_session("feed_01", TailStart::Now)
            .await
            .expect("opens");
        let backend: Rc<dyn Backend> = mock.clone();
        let mut dom = VirtualDom::new_with_props(
            App,
            Root {
                backend: backend.clone(),
                session: old,
            },
        );
        dom.rebuild_in_place();
        let ui = dom
            .in_scope(ScopeId::APP, consume_context::<EventsUi>)
            .feeds;
        for feed in ["feed_01", "no_such_feed"] {
            assert!(
                dom.in_runtime(|| claim(ui, TailBusy::Opening)),
                "the first start"
            );
            assert!(
                !dom.in_runtime(|| claim(ui, TailBusy::Opening)),
                "a second start"
            );
            let backend = backend.clone();
            dom.in_runtime(|| {
                spawn_forever(start_tail(ui, backend, feed.into(), TailStart::Now));
            });
            let _ = tokio::time::timeout(Duration::from_millis(50), dom.wait_for_work()).await;
            assert_eq!(ui.peek().busy, None, "{feed}: the open ended");
        }
    }

    /// A Start waits until a Stop's close ends: the close's DROP of the
    /// group could land after the next open's CREATE of the same name.
    #[tokio::test]
    async fn a_start_waits_until_a_stop_ends() {
        let mock = Rc::new(MockConnectionService::delayed(Duration::from_millis(50)));
        let old = mock
            .open_feed_session("feed_01", TailStart::Now)
            .await
            .expect("opens");
        let backend: Rc<dyn Backend> = mock.clone();
        let mut dom = VirtualDom::new_with_props(
            App,
            Root {
                backend: backend.clone(),
                session: old,
            },
        );
        dom.rebuild_in_place();
        let ui = dom
            .in_scope(ScopeId::APP, consume_context::<EventsUi>)
            .feeds;
        assert!(dom.in_runtime(|| claim(ui, TailBusy::Stopping)), "the stop");
        dom.in_runtime(|| {
            spawn_forever(stop_claimed(ui, backend));
        });
        let _ = tokio::time::timeout(Duration::from_millis(10), dom.wait_for_work()).await;
        assert!(ui.peek().tail.session.is_none(), "the tail stopped");
        assert!(
            !dom.in_runtime(|| claim(ui, TailBusy::Opening)),
            "a start meanwhile"
        );
        let _ = tokio::time::timeout(Duration::from_millis(200), async {
            loop {
                dom.wait_for_work().await;
            }
        })
        .await;
        assert!(
            dom.in_runtime(|| claim(ui, TailBusy::Opening)),
            "a start after the close"
        );
    }

    /// The studio closes while a new tail waits for the old one to stop.
    /// The new tail opens after that, and its own task closes it.
    #[tokio::test]
    async fn a_tail_that_opens_after_its_studio_closed_is_closed() {
        let mock = Rc::new(MockConnectionService::delayed(Duration::from_millis(50)));
        let old = mock
            .open_feed_session("feed_01", TailStart::Now)
            .await
            .expect("opens");
        let new_first = mock.read_feed_events(&old, 1).await.expect("reads");
        let backend: Rc<dyn Backend> = mock.clone();
        let mut dom = VirtualDom::new_with_props(
            App,
            Root {
                backend: backend.clone(),
                session: old.clone(),
            },
        );
        dom.rebuild_in_place();
        let ui = dom
            .in_scope(ScopeId::APP, consume_context::<EventsUi>)
            .feeds;
        dom.in_runtime(|| {
            spawn_forever(start_tail(ui, backend, "feed_01".into(), TailStart::Oldest));
        });
        // The task stops the old tail and waits on its close.
        let _ = tokio::time::timeout(Duration::from_millis(10), dom.wait_for_work()).await;
        assert!(ui.peek().tail.session.is_none(), "the old tail stopped");
        let mut open = dom.in_scope(ScopeId::APP, consume_context::<Signal<bool>>);
        dom.in_runtime(|| open.set(false));
        dom.render_immediate(&mut NoOpMutations);
        let _ = tokio::time::timeout(Duration::from_millis(400), async {
            loop {
                dom.wait_for_work().await;
                dom.render_immediate(&mut NoOpMutations);
            }
        })
        .await;

        // A tail open from the oldest change reads a retained event first.
        // After its close, the first event is a new one again.
        let read = mock.read_feed_events(&old, 1).await.expect("reads");
        assert_eq!(read, new_first, "the late tail stayed open");
    }

    /// The mounted app closes the studio's tail when the studio closes.
    #[tokio::test]
    async fn a_closed_studio_closes_its_tail() {
        use crate::app::scope_tests::{CONNECTION, at_app, connect, in_studio, mount};
        use crate::state::connection::ActiveConnection;

        let mut dom = mount();
        connect(&mut dom, CONNECTION, false).await;
        let backend: Rc<dyn Backend> = at_app(&dom);
        let session = backend
            .open_feed_session("feed_01", TailStart::Now)
            .await
            .expect("opens");
        let first = backend.read_feed_events(&session, 1).await.expect("reads");
        backend
            .commit_feed_offsets(&session)
            .await
            .expect("commits");
        assert_ne!(
            backend.read_feed_events(&session, 1).await.ok(),
            Some(first.clone())
        );
        let mut ui = in_studio::<EventsUi>(&dom).expect("a studio").feeds;
        dom.in_runtime(|| ui.write().tail.session = Some(session.clone()));

        let mut active: Signal<Option<ActiveConnection>> = at_app(&dom);
        dom.in_runtime(|| active.set(None));
        dom.render_immediate(&mut NoOpMutations);
        let _ = tokio::time::timeout(Duration::from_millis(200), dom.wait_for_work()).await;

        // The mock's close resets the cursor: the first event reads again.
        let again = backend.read_feed_events(&session, 1).await.expect("reads");
        assert_eq!(again, first, "the studio's close reached the backend");
    }
}
