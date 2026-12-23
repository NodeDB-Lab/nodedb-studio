//! The connected state: the studio shell.
//!
//! `App` mounts one `Studio` per scope: the backend session plus the database.
//! A database pick, a connection switch, or a reconnect drops it and mounts a
//! new one. So what lives here starts empty in each scope. The open popover
//! and the palette flag live in `App`, whose root handles every key. `App`
//! mounts this only while connected, so the router never coexists with the
//! Connection Manager.

use dioxus::core::{Runtime, with_owner};
use dioxus::prelude::*;

use crate::routes::Route;
use crate::state::admin::AdminUi;
use crate::state::cluster::ClusterUi;
use crate::state::connection::{ScopeEpoch, SessionId};
use crate::state::designer::DesignerState;
use crate::state::events::EventsUi;
use crate::state::explorer::{RecordView, Selected, TransferNotice};
use crate::state::graph::GraphUi;
use crate::state::panel_registry::DynamicPanels;
use crate::state::query::QueryWorkspace;
use crate::state::search::SearchUi;
use crate::state::spatial::SpatialUi;
use crate::state::sync::SyncUi;
use crate::state::timeseries::TimeseriesUi;
use crate::state::ui::ModalKind;
use crate::state::vector::VectorUi;

#[component]
pub fn Studio() -> Element {
    // Root state that names the last scope's objects. It stays at the root
    // because the record dialogs render outside the studio, and Query text is
    // the user's work. A new studio means a new scope: clear it before any
    // page reads it. The epoch moves first: a task from the last scope that
    // lands later finds its stamp stale and drops its write.
    let mut epoch = use_context::<ScopeEpoch>().0;
    let session = use_context::<SessionId>().0;
    let mut modal = use_context::<Signal<Option<ModalKind>>>();
    let mut view = use_context::<Signal<RecordView>>();
    let mut notice = use_context::<TransferNotice>().0;
    let mut query = use_context::<Signal<QueryWorkspace>>();
    use_hook(move || {
        *epoch.write() += 1;
        let names_objects = match *modal.peek() {
            Some(ModalKind::RecordEditor | ModalKind::ConfirmDelete) => true,
            Some(ModalKind::NewConnection | ModalKind::Preferences(_)) | None => false,
        };
        if names_objects {
            modal.set(None);
        }
        view.set(RecordView::default());
        notice.set(None);
        query.write().enter_scope(*session.peek());
    });
    // No studio, no scope: a task that lands while disconnected is stale.
    use_drop(move || *epoch.write() += 1);

    // The Explorer's selected collection, shared with the header breadcrumb.
    // Provided above the router so views inside it can consume it.
    use_context_provider(|| Signal::new(None::<Selected>));

    // Each page's selections, drafts, results, and open reviews outlive the
    // page, and belong to this scope. The root owns the signals: a task that
    // ends after the scope does writes into its old copy, which nothing
    // reads, instead of into a dropped signal, which panics.
    // ponytail: the old copies live until the app exits. Drop them per scope
    // if a long session's switches grow the memory.
    let root = Runtime::current().scope_owner::<UnsyncStorage>(ScopeId::ROOT);
    with_owner(root, || {
        // Staged Designer changes live behind the seam.
        use_context_provider(|| Signal::new(DesignerState::default()));
        EventsUi::provide();
        GraphUi::provide();
        VectorUi::provide();
        TimeseriesUi::provide();
        SpatialUi::provide();
        SearchUi::provide();
        ClusterUi::provide();
        SyncUi::provide();
        AdminUi::provide();
        // The panels a page creates at run time, for the View menu.
        use_context_provider(|| DynamicPanels(Signal::new(Vec::new())));
    });
    // The old copy stays in memory: the client secret must not.
    let mut orgs = use_context::<AdminUi>().auth_orgs;
    use_drop(move || orgs.write().oidc = Default::default());
    // The tail's consumer group is server state of this scope.
    crate::views::events::feed_tasks::use_tail_cleanup();

    rsx! {
        Router::<Route> {}
    }
}
