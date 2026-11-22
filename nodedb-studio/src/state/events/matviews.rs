//! Materialized views page state.

use crate::models::matviews::RefreshRun;
use crate::services::error::StudioError;
use crate::state::caps::jobs::JobsCaps;
use crate::state::events::feeds::Notice;

pub const PAGE_SIZE: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ViewsUi {
    pub selected: Option<String>,
    pub filter: String,
    pub page: usize,
    /// The refresh whose error is open.
    pub open_run: Option<String>,
    pub refreshing: bool,
    /// The refresh warning is open: on a server whose refresh empties the
    /// view first, Refresh asks before it starts.
    pub confirm_refresh: bool,
    pub notice: Option<Notice>,
    /// Bumps after a refresh, so reads run again.
    pub epoch: u32,
}

impl ViewsUi {
    /// Record how the refresh of `name` ended. Either way the rows are read
    /// again: a refresh that failed can leave the view empty, part filled
    /// or still filling, so the rows read before it are not the view.
    pub fn refreshed(&mut self, name: &str, result: Result<RefreshRun, StudioError>) {
        self.refreshing = false;
        self.notice = Some(match result {
            Ok(run) => Notice::ok(format!("Refreshed {name}: {}.", run.detail.to_lowercase())),
            Err(e) => Notice::err(format!("Refreshing {name} failed: {e}")),
        });
        self.epoch += 1;
    }

    /// Whether the result panel may show the rows it read before now. A
    /// refresh that empties the view first makes them stale until it ends.
    pub fn shows_rows(&self, caps: &JobsCaps) -> bool {
        !self.refreshing || caps.atomic_refresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lost() -> StudioError {
        StudioError::Refused {
            reason: "The outcome of refreshing v is unknown".into(),
        }
    }

    /// A failed refresh can leave the view empty, part filled or still
    /// filling: the rows read before it must be read again.
    #[test]
    fn a_failed_refresh_reads_the_rows_again() {
        let mut ui = ViewsUi {
            refreshing: true,
            ..ViewsUi::default()
        };
        ui.refreshed("v", Err(lost()));
        assert_eq!(ui.epoch, 1, "the rows are read again");
        assert!(!ui.refreshing);
        assert!(ui.notice.as_ref().is_some_and(|n| n.error));
    }

    /// While a refresh that empties the view first runs, the rows read
    /// before it are not the view. An atomic refresh keeps them valid.
    #[test]
    fn rows_hide_while_a_non_atomic_refresh_runs() {
        let running = ViewsUi {
            refreshing: true,
            ..ViewsUi::default()
        };
        assert!(!running.shows_rows(&JobsCaps::nodedb_0_6()));
        assert!(running.shows_rows(&JobsCaps::all()));
        assert!(ViewsUi::default().shows_rows(&JobsCaps::nodedb_0_6()));
    }
}
