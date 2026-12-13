//! The page's writes. Each runs under `spawn_forever` and touches root state
//! only, so it finishes when the user leaves the page mid-run.

use std::rc::Rc;

use dioxus::core::spawn_forever;
use dioxus::prelude::*;

use crate::components::clipboard::copy_text;
use crate::models::designer::change::{ChangeKind, PendingChange};
use crate::models::designer::new::NewCollection;
use crate::services::backend::Backend;
use crate::services::error::StudioError;
use crate::state::designer::{ApplyResult, DesignerState, Inspector, Target};

/// Stage `kinds` in order. When one is refused, the ones this call staged
/// are discarded again, so a form stages whole or not at all.
async fn stage_whole(
    backend: &Rc<dyn Backend>,
    kinds: Vec<ChangeKind>,
) -> Result<Vec<PendingChange>, StudioError> {
    let mut staged: Vec<PendingChange> = Vec::new();
    for kind in kinds {
        match backend.stage_change(None, kind).await {
            Ok(change) => staged.push(change),
            Err(e) => {
                // Newest first: what works on the collection goes before it,
                // so no discard waits for the catalog. One that fails stays
                // staged, and the review lists it.
                for change in staged.iter().rev() {
                    let _ = backend.discard_change(&change.id).await;
                }
                return Err(e);
            }
        }
    }
    Ok(staged)
}

/// Stage the Create collection form, then open the review. A refusal stays
/// in the drawer, under the form. The caller claims `busy`.
pub async fn create_collection(
    mut state: Signal<DesignerState>,
    backend: Rc<dyn Backend>,
    form: NewCollection,
) {
    let staged = stage_whole(&backend, form.clone().into_changes()).await;
    let ended = staged.map(|_| ()).map_err(|e| e.to_string());
    state.write().created(&form, ended);
}

/// Stage what the form in Properties makes. With `replace`, it takes the
/// place of that staged change.
pub fn stage(
    mut state: Signal<DesignerState>,
    backend: Rc<dyn Backend>,
    replace: Option<String>,
    kind: ChangeKind,
) {
    state.write().staging = true;
    let form = state.peek().shown();
    spawn_forever(async move {
        let staged = backend.stage_change(replace.as_deref(), kind).await;
        let ended = staged.map(|c| Target::of(&c)).map_err(|e| e.to_string());
        state.write().staged(&form, ended);
    });
}

/// Remove a staged change.
pub async fn discard(mut state: Signal<DesignerState>, backend: Rc<dyn Backend>, id: String) {
    let shown = state.peek().shown();
    let out = backend.discard_change(&id).await;
    let mut s = state.write();
    match out {
        Ok(()) => {
            // What the user opened meanwhile stays.
            if s.shown() == shown {
                s.selected = None;
                s.inspector = Inspector::Selection;
            }
            s.notice = None;
        }
        Err(e) => s.notice = Some(e.to_string()),
    }
    s.bump();
}

/// Remove every staged change and close the review.
pub async fn discard_all(mut state: Signal<DesignerState>, backend: Rc<dyn Backend>) {
    let out = backend.discard_all_changes().await;
    let mut s = state.write();
    match out {
        Ok(()) => {
            s.review = None;
            s.selected = None;
            s.notice = None;
        }
        Err(e) => s.notice = Some(e.to_string()),
    }
    s.bump();
}

/// Apply the staged changes the review of `reviewed` read, and say how it
/// ended. The caller claims `busy`.
pub async fn apply(mut state: Signal<DesignerState>, backend: Rc<dyn Backend>, reviewed: u64) {
    let result = match backend.apply_changes(reviewed).await {
        Ok(report) => match report.failed {
            None => ApplyResult::Applied(report.applied.len()),
            Some((failed, reason)) => ApplyResult::Partial {
                applied: report.applied.len(),
                failed,
                reason,
            },
        },
        Err(StudioError::StaleRevision { .. }) => ApplyResult::Stale(
            "the staged changes or the catalog changed after this review.".to_string(),
        ),
        Err(e) => ApplyResult::Failed(e.to_string()),
    };
    let mut s = state.write();
    // A stale review stays on screen with its error until "Review again".
    if !matches!(result, ApplyResult::Stale(_)) {
        s.bump();
    }
    match result {
        ApplyResult::Applied(n) => {
            s.review = None;
            s.selected = None;
            s.notice = Some(format!(
                "Applied {n} change{}.",
                if n == 1 { "" } else { "s" }
            ));
        }
        other @ (ApplyResult::Partial { .. } | ApplyResult::Failed(_) | ApplyResult::Stale(_)) => {
            // The panel closed meanwhile opens again: an apply that ran
            // never ends in silence.
            let r = s.review.get_or_insert_default();
            r.busy = false;
            r.result = Some(other);
        }
    }
}

/// Copy the staged changes' DDL to the clipboard.
pub async fn export_ddl(mut state: Signal<DesignerState>, backend: Rc<dyn Backend>) {
    let notice = match backend.review_changes().await {
        Ok(review) => {
            let script = review.script();
            let lines = script.lines().count();
            match copy_text(script).await {
                Ok(()) => format!("Copied {lines} lines of DDL."),
                Err(e) => e.to_string(),
            }
        }
        Err(e) => e.to_string(),
    };
    state.write().notice = Some(notice);
}
