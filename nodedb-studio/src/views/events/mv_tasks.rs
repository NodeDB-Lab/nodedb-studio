//! The materialized views page's writes. Each runs under `spawn_forever` and
//! touches root state only.

use std::rc::Rc;

use dioxus::prelude::*;

use crate::models::matviews::MaterializedView;
use crate::services::backend::Backend;
use crate::state::events::feeds::Notice;
use crate::state::events::matviews::ViewsUi;

/// Start a manual refresh of `view`.
pub async fn refresh(mut ui: Signal<ViewsUi>, backend: Rc<dyn Backend>, view: MaterializedView) {
    {
        let mut w = ui.write();
        w.refreshing = true;
        w.confirm_refresh = false;
    }
    let result = backend.refresh_view(&view.id).await;
    let mut w = ui.write();
    w.refreshing = false;
    match result {
        Ok(run) => {
            w.notice = Some(Notice::ok(format!(
                "Refreshed {}: {}.",
                view.name,
                run.detail.to_lowercase()
            )));
            w.epoch += 1;
        }
        Err(e) => w.notice = Some(Notice::err(format!("Refreshing {} failed: {e}", view.name))),
    }
}
