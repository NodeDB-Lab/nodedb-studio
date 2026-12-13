//! Lifecycle writes. Each runs under `spawn_forever` and touches root state
//! only.

use std::rc::Rc;

use dioxus::prelude::*;

use crate::services::backend::Backend;
use crate::state::timeseries::{LifeSheet, LifeUi, Notice};

/// Open the review of the pending changes and read it. The review is bound
/// to the catalog revision it reads and to the changes it read.
pub async fn open_review(mut life: Signal<LifeUi>, backend: Rc<dyn Backend>, collection: String) {
    let changes = life.peek().pending.clone();
    life.write().sheet = Some(LifeSheet::Review {
        changes: changes.clone(),
        review: None,
        busy: true,
        error: None,
    });
    let result = backend.review_lifecycle(&collection, &changes).await;
    let mut w = life.write();
    // The sheet may have been closed while the review loaded.
    if !matches!(w.sheet, Some(LifeSheet::Review { .. })) {
        return;
    }
    w.sheet = Some(match result {
        Ok(review) => LifeSheet::Review {
            changes,
            review: Some(review),
            busy: false,
            error: None,
        },
        Err(e) => LifeSheet::Review {
            changes,
            review: None,
            busy: false,
            error: Some(e.to_string()),
        },
    });
}

/// Apply the changes the open review read, under the revision it read. On
/// any error the lifecycle and the review are read again: a refusal means
/// the catalog moved, and a failure part way leaves some changes applied.
pub async fn apply(
    mut life: Signal<LifeUi>,
    backend: Rc<dyn Backend>,
    collection: String,
    reviewed: u64,
) {
    let changes = match life.write().sheet.as_mut() {
        Some(LifeSheet::Review {
            changes,
            busy,
            error,
            ..
        }) => {
            *busy = true;
            *error = None;
            changes.clone()
        }
        _ => return,
    };
    let result = backend
        .apply_lifecycle(&collection, &changes, reviewed)
        .await;
    match result {
        Ok(receipt) => {
            let mut w = life.write();
            w.pending.retain(|c| !changes.contains(c));
            w.sheet = None;
            w.epoch += 1;
            let plural = if receipt.applied == 1 { "" } else { "s" };
            w.notice = Some(Notice::ok(match receipt.operation {
                Some(op) => format!("Applied {} change{plural} as {op}.", receipt.applied),
                None => format!(
                    "Applied {} change{plural}. The server read each one back.",
                    receipt.applied
                ),
            }));
        }
        Err(e) => {
            life.write().epoch += 1;
            open_review(life, backend, collection).await;
            if let Some(LifeSheet::Review { error, .. }) = life.write().sheet.as_mut() {
                *error = Some(format!("{e} The review below is read again."));
            }
        }
    }
}

/// Refresh one rollup. A receipt that names an operation was queued, and
/// its progress is not reported. One that names none ran to its end.
pub async fn refresh_now(
    mut life: Signal<LifeUi>,
    backend: Rc<dyn Backend>,
    collection: String,
    rollup: String,
) {
    if std::mem::replace(&mut life.write().refreshing, true) {
        return;
    }
    let result = backend.refresh_rollup(&collection, &rollup).await;
    let mut w = life.write();
    w.refreshing = false;
    match result {
        Ok(receipt) => {
            w.epoch += 1;
            w.notice = Some(Notice::ok(match receipt.operation {
                Some(op) => {
                    format!("Queued a refresh of {rollup} as {op}. Its progress is not reported.")
                }
                None => format!("Refreshed {rollup}. The server answered once the fold finished."),
            }));
        }
        Err(e) => {
            // What the server holds now, not what the list showed.
            w.epoch += 1;
            w.notice = Some(Notice::err(e.to_string()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::timeseries::lifecycle::LifecycleChange;
    use crate::services::MockConnectionService;

    /// Run a task to its end inside the Dioxus scope. The mock answers at
    /// once.
    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("a runtime")
            .block_on(fut)
    }

    /// A click while a refresh runs sends nothing. The flag clears when
    /// the server answers.
    #[test]
    fn a_refresh_runs_once_at_a_time() {
        let mut dom = VirtualDom::new(|| rsx! {});
        dom.rebuild_in_place();
        dom.in_scope(ScopeId::ROOT, || {
            let backend: Rc<dyn Backend> = Rc::new(MockConnectionService::ready());
            let mut life = Signal::new(LifeUi::default());
            let run =
                move || refresh_now(life, backend.clone(), "sales".into(), "sales_hourly".into());
            life.write().refreshing = true;
            block_on(run());
            assert_eq!((life.peek().epoch, life.peek().notice.is_none()), (0, true));
            life.write().refreshing = false;
            block_on(run());
            assert_eq!((life.peek().epoch, life.peek().refreshing), (1, false));
        });
    }

    /// A change queued while the review sheet is open was never reviewed:
    /// Apply leaves it pending and sends only what the review read.
    #[test]
    fn apply_sends_only_the_changes_the_review_read() {
        let mut dom = VirtualDom::new(|| rsx! {});
        dom.rebuild_in_place();
        dom.in_scope(ScopeId::ROOT, || {
            let backend: Rc<dyn Backend> = Rc::new(MockConnectionService::ready());
            let reviewed = LifecycleChange::DropRollup("sales_daily".into());
            let later = LifecycleChange::DropRetention("sales_retention".into());
            let mut life = Signal::new(LifeUi::default());
            life.write().pending = vec![reviewed];
            block_on(open_review(life, backend.clone(), "sales".into()));
            let revision = match &life.peek().sheet {
                Some(LifeSheet::Review {
                    review: Some(r), ..
                }) => r.revision,
                other => panic!("no review: {other:?}"),
            };
            life.write().pending.push(later.clone());
            block_on(apply(life, backend.clone(), "sales".into(), revision));
            let after = block_on(backend.lifecycle("sales")).expect("lifecycle");
            assert!(
                after.rollup("sales_daily").is_none(),
                "the reviewed change ran"
            );
            assert_eq!(after.policy.as_deref(), Some("sales_retention"));
            assert_eq!(life.peek().pending, [later], "the other stays pending");
        });
    }
}
