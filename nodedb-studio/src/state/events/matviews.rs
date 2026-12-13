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
    /// The ids of the views refreshing now. One view's refresh does not
    /// hold another view's rows or button.
    pub refreshing: Vec<String>,
    /// The refresh warning is open: on a server whose refresh empties the
    /// view first, Refresh asks before it starts.
    pub confirm_refresh: bool,
    pub notice: Option<Notice>,
    /// Bumps after a refresh, so reads run again.
    pub epoch: u32,
}

impl ViewsUi {
    /// Whether the view `view` is refreshing.
    pub fn is_refreshing(&self, view: &str) -> bool {
        self.refreshing.iter().any(|v| v == view)
    }

    /// Record that a refresh of `view` starts.
    pub fn start_refresh(&mut self, view: &str) {
        self.refreshing.push(view.to_string());
        self.confirm_refresh = false;
    }

    /// Record how the refresh of `view`, named `name`, ended. Either way the
    /// rows are read again: a refresh that failed can leave the view empty,
    /// part filled or still filling, so the rows read before it are not the
    /// view.
    pub fn refreshed(&mut self, view: &str, name: &str, result: Result<RefreshRun, StudioError>) {
        self.refreshing.retain(|v| v != view);
        self.notice = Some(match result {
            Ok(run) => Notice::ok(format!("Refreshed {name}: {}.", run.detail.to_lowercase())),
            Err(e) => Notice::err(format!("Refreshing {name} failed: {e}")),
        });
        self.epoch += 1;
    }

    /// Whether the result panel may show the rows of `view` it read before
    /// now. A refresh that empties the view first makes them stale until it
    /// ends.
    pub fn shows_rows(&self, view: &str, caps: &JobsCaps) -> bool {
        !self.is_refreshing(view) || caps.atomic_refresh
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
        let mut ui = ViewsUi::default();
        ui.start_refresh("default/v");
        ui.refreshed("default/v", "v", Err(lost()));
        assert_eq!(ui.epoch, 1, "the rows are read again");
        assert!(!ui.is_refreshing("default/v"));
        assert!(ui.notice.as_ref().is_some_and(|n| n.error));
    }

    /// While a refresh that empties the view first runs, the rows read
    /// before it are not the view. An atomic refresh keeps them valid.
    #[test]
    fn rows_hide_while_a_non_atomic_refresh_runs() {
        let mut running = ViewsUi::default();
        running.start_refresh("default/v");
        assert!(!running.shows_rows("default/v", &JobsCaps::nodedb_0_7()));
        assert!(running.shows_rows("default/v", &JobsCaps::all()));
        assert!(ViewsUi::default().shows_rows("default/v", &JobsCaps::nodedb_0_7()));
    }

    /// One view's refresh holds that view only: another view keeps its rows
    /// and its button.
    #[test]
    fn a_refresh_holds_only_its_own_view() {
        let mut ui = ViewsUi::default();
        ui.start_refresh("default/a");
        let n = JobsCaps::nodedb_0_7();
        assert!(ui.is_refreshing("default/a"));
        assert!(!ui.is_refreshing("default/b"));
        assert!(ui.shows_rows("default/b", &n));
        ui.refreshed("default/a", "a", Err(lost()));
        assert!(ui.refreshing.is_empty());
    }
}
