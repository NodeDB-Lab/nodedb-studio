//! Materialized views page state.

use crate::models::matviews::RefreshRun;
use crate::services::error::StudioError;
use crate::state::caps::jobs::JobsCaps;
use crate::state::events::feeds::Notice;
use crate::state::events::jobs::Scope;

pub const PAGE_SIZE: usize = 10;

/// A refresh in flight: the scope it was started in and the view's id.
pub type RefreshKey = (Scope, String);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ViewsUi {
    pub selected: Option<String>,
    pub filter: String,
    pub page: usize,
    /// The refresh whose error is open.
    pub open_run: Option<String>,
    /// The refreshes in flight. One view's refresh does not hold another's
    /// rows or button, on this or another connection and database.
    pub refreshing: Vec<RefreshKey>,
    /// The refresh warning is open: on a server whose refresh empties the
    /// view first, Refresh asks before it starts.
    pub confirm_refresh: bool,
    pub notice: Option<Notice>,
    /// Bumps after a refresh, so reads run again.
    pub epoch: u32,
    /// The scope the state above belongs to.
    pub scope: Option<Scope>,
}

impl ViewsUi {
    /// Enter `scope`. A change of connection or database clears what names
    /// a server object: the selection, the page, the open run, the warning
    /// and the notice. The filter and the refreshes in flight stay: those
    /// are keyed by their own scope.
    pub fn enter(&mut self, scope: &Scope) {
        // The first scope a state sees is its own: nothing was read before.
        if self.scope.is_none() {
            self.scope = Some(scope.clone());
            return;
        }
        if self.scope.as_ref() == Some(scope) {
            return;
        }
        *self = ViewsUi {
            filter: std::mem::take(&mut self.filter),
            refreshing: std::mem::take(&mut self.refreshing),
            epoch: self.epoch,
            scope: Some(scope.clone()),
            ..ViewsUi::default()
        };
    }

    fn key(&self, view: &str) -> RefreshKey {
        (self.scope.clone().unwrap_or_default(), view.to_string())
    }

    /// Whether the view `view` of this scope is refreshing.
    pub fn is_refreshing(&self, view: &str) -> bool {
        self.refreshing.contains(&self.key(view))
    }

    /// Record that a refresh of `view` starts, and return its key.
    pub fn start_refresh(&mut self, view: &str) -> RefreshKey {
        let key = self.key(view);
        self.refreshing.push(key.clone());
        self.confirm_refresh = false;
        key
    }

    /// Record how the refresh `key` of `name` ended. Either way the rows are
    /// read again: a refresh that failed can leave the view empty, part
    /// filled or still filling, so the rows read before it are not the
    /// view. A refresh from another scope says where it ran.
    pub fn refreshed(
        &mut self,
        key: &RefreshKey,
        name: &str,
        result: Result<RefreshRun, StudioError>,
    ) {
        self.refreshing.retain(|k| k != key);
        let prefix = match self.scope.as_ref() != Some(&key.0) {
            true => key
                .0
                .database
                .as_ref()
                .map(|db| format!("On database {db}: "))
                .unwrap_or_default(),
            false => String::new(),
        };
        self.notice = Some(match result {
            Ok(run) => Notice::ok(format!(
                "{prefix}Refreshed {name}: {}.",
                run.detail.to_lowercase()
            )),
            Err(e) => Notice::err(format!("{prefix}Refreshing {name} failed: {e}")),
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
        let key = ui.start_refresh("default/v");
        ui.refreshed(&key, "v", Err(lost()));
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
        assert!(!running.shows_rows("default/v", &JobsCaps::nodedb_0_6()));
        assert!(running.shows_rows("default/v", &JobsCaps::all()));
        assert!(ViewsUi::default().shows_rows("default/v", &JobsCaps::nodedb_0_6()));
    }

    fn scope(db: &str) -> Scope {
        Scope {
            connection: Some("probe".into()),
            database: Some(db.into()),
        }
    }

    /// One view's refresh holds that view only: another view keeps its rows
    /// and its button, and the same name on another database is another
    /// view.
    #[test]
    fn a_refresh_holds_only_its_own_view() {
        let mut ui = ViewsUi::default();
        ui.enter(&scope("default"));
        let key = ui.start_refresh("default/a");
        let n = JobsCaps::nodedb_0_6();
        assert!(ui.is_refreshing("default/a"));
        assert!(!ui.is_refreshing("default/b"));
        assert!(ui.shows_rows("default/b", &n));
        ui.enter(&scope("sales"));
        assert!(!ui.is_refreshing("default/a"), "another scope");
        ui.refreshed(&key, "a", Err(lost()));
        assert!(ui.refreshing.is_empty());
        let text = ui
            .notice
            .as_ref()
            .map(|n| n.text.clone())
            .unwrap_or_default();
        assert!(text.starts_with("On database default: "), "{text}");
    }

    #[test]
    fn a_database_switch_clears_what_names_its_views() {
        let mut ui = ViewsUi::default();
        ui.enter(&scope("default"));
        ui.selected = Some("default/a".into());
        ui.page = 3;
        ui.confirm_refresh = true;
        ui.filter = "sales".into();
        ui.enter(&scope("sales"));
        assert_eq!(
            (&ui.selected, ui.page, ui.confirm_refresh),
            (&None, 0, false)
        );
        assert_eq!(ui.filter, "sales");
    }
}
