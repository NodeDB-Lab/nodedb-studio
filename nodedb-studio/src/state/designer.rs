//! The Designer's selection, the open drawers, and the canvas zoom.
//!
//! Provided by `App` above the router, so leaving the page keeps what is
//! open. The staged changes themselves live behind the backend seam: this
//! state only says what the user is looking at.

use std::collections::BTreeSet;

use crate::models::designer::change::{ChangeKind, PendingChange};
use crate::models::designer::form::{IndexForm, ReferenceForm};
use crate::models::designer::new::{ConstraintKind, NewCollection};

/// What the canvas selects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Collection(String),
    Index(String),
    /// A reference, by its id (a staged one by its change id).
    Reference(String),
}

impl Target {
    /// The object a staged change makes.
    pub fn of(change: &PendingChange) -> Self {
        match &change.kind {
            ChangeKind::CreateCollection(c) => Target::Collection(c.name.clone()),
            ChangeKind::CreateIndex(i) => Target::Index(i.name.clone()),
            ChangeKind::AddReference(_) => Target::Reference(change.id.clone()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InspectorTab {
    #[default]
    Definition,
    Ddl,
}

impl InspectorTab {
    pub const ALL: [InspectorTab; 2] = [InspectorTab::Definition, InspectorTab::Ddl];

    pub fn label(self) -> &'static str {
        match self {
            InspectorTab::Definition => "Definition",
            InspectorTab::Ddl => "DDL",
        }
    }
}

/// What Properties shows: the selection, or a form that stages a new object.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Inspector {
    #[default]
    Selection,
    NewIndex(IndexForm),
    NewReference(ReferenceForm),
}

/// The Create collection drawer.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateState {
    pub form: NewCollection,
    /// The constraint group open for editing.
    pub open: Option<ConstraintKind>,
    /// Whether Review DDL has been pressed, so the form shows its issues.
    pub tried: bool,
    pub busy: bool,
    /// The server's reason when staging failed.
    pub error: Option<String>,
}

impl CreateState {
    pub fn new(database: &str) -> Self {
        Self {
            form: NewCollection::blank(database),
            open: None,
            tried: false,
            busy: false,
            error: None,
        }
    }
}

/// A section of the review panel the tab row jumps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewTab {
    #[default]
    Ddl,
    Impact,
    DryRun,
    Permissions,
}

impl ReviewTab {
    pub const ALL: [ReviewTab; 4] = [
        ReviewTab::Ddl,
        ReviewTab::Impact,
        ReviewTab::DryRun,
        ReviewTab::Permissions,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ReviewTab::Ddl => "DDL",
            ReviewTab::Impact => "Impact",
            ReviewTab::DryRun => "Dry run",
            ReviewTab::Permissions => "Permissions",
        }
    }

    /// The element id of the section the tab jumps to.
    pub fn anchor(self) -> &'static str {
        match self {
            ReviewTab::Ddl => "review-ddl",
            ReviewTab::Impact => "review-impact",
            ReviewTab::DryRun => "review-dry-run",
            ReviewTab::Permissions => "review-permissions",
        }
    }
}

/// How the last apply ended, for the review panel to state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyResult {
    /// Every staged change applied.
    Applied(usize),
    /// Some applied, then one did not. The rest stay staged.
    Partial {
        applied: usize,
        failed: String,
        reason: String,
    },
    Failed(String),
    /// The staged set or the catalog changed after the review. Nothing was
    /// applied, and the review is read again on request.
    Stale(String),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReviewState {
    pub tab: ReviewTab,
    /// Staged changes whose row is open.
    pub open: BTreeSet<String>,
    pub busy: bool,
    pub result: Option<ApplyResult>,
}

pub const ZOOM_STEPS: [u16; 9] = [50, 60, 70, 80, 90, 100, 110, 125, 150];

#[derive(Debug, Clone, PartialEq)]
pub struct DesignerState {
    pub selected: Option<Target>,
    pub tab: InspectorTab,
    pub inspector: Inspector,
    /// The canvas scale, in percent.
    pub zoom: u16,
    pub create: Option<CreateState>,
    pub review: Option<ReviewState>,
    /// A Properties form is staging. The button or field that starts it
    /// claims this, and the forms wait.
    pub staging: bool,
    /// Bumped after a write, so the reads that depend on it run again.
    pub epoch: u32,
    /// One line about the last action: a copy, a refusal.
    pub notice: Option<String>,
    /// The error under the Properties form, from the last staging.
    pub form_error: Option<String>,
}

impl Default for DesignerState {
    fn default() -> Self {
        Self {
            selected: None,
            tab: InspectorTab::Definition,
            inspector: Inspector::Selection,
            zoom: 100,
            create: None,
            review: None,
            staging: false,
            epoch: 0,
            notice: None,
            form_error: None,
        }
    }
}

impl DesignerState {
    pub fn zoom_in(&mut self) {
        self.zoom = ZOOM_STEPS
            .iter()
            .copied()
            .find(|z| *z > self.zoom)
            .unwrap_or(self.zoom);
    }

    pub fn zoom_out(&mut self) {
        self.zoom = ZOOM_STEPS
            .iter()
            .rev()
            .copied()
            .find(|z| *z < self.zoom)
            .unwrap_or(self.zoom);
    }

    /// The largest step at which a `world` of this size fits `view`, never
    /// above 100%.
    pub fn fit(&mut self, world: (f64, f64), view: (f64, f64)) {
        let scale = (view.0 / world.0).min(view.1 / world.1) * 100.0;
        self.zoom = ZOOM_STEPS
            .iter()
            .rev()
            .copied()
            .find(|z| f64::from(*z) <= scale.min(100.0))
            .unwrap_or(ZOOM_STEPS[0]);
    }

    pub fn select(&mut self, target: Target) {
        self.selected = Some(target);
        self.inspector = Inspector::Selection;
        self.form_error = None;
    }

    /// What Properties shows. A task notes it before it waits.
    pub fn shown(&self) -> (Inspector, Option<Target>) {
        (self.inspector.clone(), self.selected.clone())
    }

    /// A change the Properties form `form` made ended its staging: Properties
    /// selects its object, or shows the error under the form. Another form
    /// opened meanwhile stays as it is.
    pub fn staged(&mut self, form: &(Inspector, Option<Target>), ended: Result<Target, String>) {
        self.staging = false;
        let mine = self.shown() == *form;
        match ended {
            Ok(target) => {
                if mine {
                    self.select(target);
                }
                // It told of an earlier change.
                self.notice = None;
                self.bump();
            }
            Err(e) if mine => self.form_error = Some(e),
            Err(e) => self.notice = Some(format!("Not staged: {e}")),
        }
    }

    /// The create form `form` ended its staging. Its drawer closes and the
    /// review opens, or the error shows in it. A draft the user opened
    /// meanwhile stays as it is.
    pub fn created(&mut self, form: &NewCollection, ended: Result<(), String>) {
        let mine = (self.create.as_ref()).is_some_and(|c| c.busy && c.form == *form);
        match (ended, &mut self.create) {
            (Err(e), Some(c)) if mine => {
                c.busy = false;
                c.error = Some(e);
            }
            (Err(e), _) => self.notice = Some(format!("{} is not staged: {e}", form.name)),
            (Ok(()), Some(_)) if !mine => self.bump(),
            (Ok(()), _) => {
                self.create = None;
                self.notice = None;
                self.select(Target::Collection(form.name.clone()));
                self.review = Some(ReviewState::default());
                self.bump();
            }
        }
    }

    /// Note that a write happened, so dependent reads run again.
    pub fn bump(&mut self) {
        self.epoch += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::designer::DesignSchema;

    /// A staging that ends late closes only the draft it staged.
    #[test]
    fn a_late_staging_leaves_the_next_draft_open() {
        let draft = |name: &str, busy| {
            let mut c = CreateState::new("default");
            (c.form.name, c.busy) = (name.into(), busy);
            c
        };
        let a = draft("a", true);
        for ended in [Ok(()), Err("taken".to_string())] {
            for next in [draft("b", false), draft("b", true)] {
                let mut s = DesignerState {
                    create: Some(next.clone()),
                    ..DesignerState::default()
                };
                s.created(&a.form, ended.clone());
                assert_eq!((s.create, s.review), (Some(next), None));
                assert_eq!(s.notice.is_some(), ended.is_err());
            }
        }
        let open = || DesignerState {
            create: Some(a.clone()),
            ..DesignerState::default()
        };
        let mut s = open();
        s.created(&a.form, Ok(()));
        assert!(s.create.is_none() && s.review.is_some());
        let mut s = open();
        s.created(&a.form, Err("taken".into()));
        let c = s.create.expect("still open");
        assert!(!c.busy && c.error.as_deref() == Some("taken"));
    }

    /// A late end changes Properties only while it shows the same form.
    #[test]
    fn a_late_staging_leaves_the_next_form_alone() {
        let schema = DesignSchema::default();
        let new = |name: &str| {
            let mut f = IndexForm::new(&schema, None);
            f.name = name.into();
            Inspector::NewIndex(f)
        };
        let index = |name: &str| Target::Index(name.into());
        // What a form stages from: a new one, or a staged index in place.
        for (inspector, selected) in [(new("a"), None), (Inspector::Selection, Some(index("old")))]
        {
            let mut open = DesignerState {
                inspector,
                selected,
                staging: true,
                ..DesignerState::default()
            };
            let form = open.shown();
            let mut s = open.clone();
            s.staged(&form, Ok(index("a")));
            assert_eq!(s.shown(), (Inspector::Selection, Some(index("a"))));
            let mut s = open.clone();
            s.staged(&form, Err("taken".into()));
            assert_eq!(s.form_error.as_deref(), Some("taken"));
            assert!(s.shown() == form && !s.staging);

            for next in [(new("b"), None), (Inspector::Selection, Some(index("b")))] {
                (open.inspector, open.selected) = next.clone();
                let mut s = open.clone();
                s.staged(&form, Ok(index("a")));
                assert_eq!((s.shown(), s.epoch), (next.clone(), open.epoch + 1));
                let mut s = open.clone();
                s.staged(&form, Err("taken".into()));
                assert_eq!((s.shown(), s.form_error), (next, None));
                assert_eq!(s.notice.as_deref(), Some("Not staged: taken"));
            }
        }
    }

    #[test]
    fn zoom_steps_stop_at_the_ends() {
        let mut s = DesignerState::default();
        for _ in 0..20 {
            s.zoom_in();
        }
        assert_eq!(s.zoom, 150);
        for _ in 0..20 {
            s.zoom_out();
        }
        assert_eq!(s.zoom, 50);
    }

    #[test]
    fn fit_never_enlarges_past_actual_size() {
        let mut s = DesignerState::default();
        s.fit((800.0, 600.0), (1600.0, 1200.0));
        assert_eq!(s.zoom, 100);
        s.fit((1000.0, 800.0), (700.0, 640.0));
        assert_eq!(s.zoom, 70);
        s.fit((5000.0, 4000.0), (700.0, 640.0));
        assert_eq!(s.zoom, 50);
    }

    #[test]
    fn selecting_closes_a_form() {
        let mut s = DesignerState {
            inspector: Inspector::NewReference(ReferenceForm {
                from_collection: String::new(),
                from_field: String::new(),
                to_collection: String::new(),
                to_field: String::new(),
            }),
            form_error: Some("x".into()),
            ..DesignerState::default()
        };
        s.select(Target::Collection("users".into()));
        assert_eq!(s.inspector, Inspector::Selection);
        assert!(s.form_error.is_none());
    }
}
