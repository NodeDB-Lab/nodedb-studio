//! The rollup being defined: its draft, and the checks that decide whether it
//! can become a definition.
//!
//! Every column is checked here against the collection's described fields,
//! so the form names the field at fault before anything is sent. NodeDB
//! 0.7.0 refuses a missing or a text column too, and still accepts a zero
//! bucket (`BUCKET '0h'`, checked live).

use crate::models::timeseries::lifecycle::Lifecycle;
use crate::models::timeseries::rollup::{REFRESH_EVERY, RefreshPolicy, RollupFn, RollupOutput};
use crate::models::timeseries::{Bucket, ddl, is_identifier};

/// A rollup the user is defining. It reads the raw collection: NodeDB 0.7.0
/// builds no rollup from another rollup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollupDraft {
    pub name: String,
    pub input: String,
    pub bucket: Bucket,
    pub outputs: Vec<RollupOutput>,
    pub group_by: Vec<String>,
    pub refresh: RefreshPolicy,
    /// The user accepts a coarser grouping than the collection has.
    pub allow_lossy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftField {
    Name,
    Input,
    Bucket,
    Outputs,
    Group,
    Refresh,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftIssue {
    pub field: DraftField,
    pub message: String,
}

fn bad(field: DraftField, message: impl Into<String>) -> DraftIssue {
    DraftIssue {
        field,
        message: message.into(),
    }
}

impl RollupDraft {
    /// A draft over the collection, ready to edit.
    pub fn blank(l: &Lifecycle) -> Self {
        Self {
            name: String::new(),
            input: l.collection.clone(),
            bucket: Bucket::Hour1,
            outputs: Vec::new(),
            group_by: l.group_fields.clone(),
            refresh: RefreshPolicy::Interval("1m".to_string()),
            allow_lossy: false,
        }
    }

    /// The `CREATE CONTINUOUS AGGREGATE` statement.
    pub fn sql(&self) -> String {
        ddl::create_rollup(
            self.name.trim(),
            &self.input,
            self.bucket.label(),
            &self.outputs,
            &self.group_by,
            &self.refresh,
        )
    }

    /// What stops this draft from becoming a definition.
    pub fn issues(&self, l: &Lifecycle) -> Vec<DraftIssue> {
        let mut out = Vec::new();
        let name = self.name.trim();
        if !is_identifier(name) {
            out.push(bad(
                DraftField::Name,
                "Name the rollup with lowercase letters, digits, and underscores.",
            ));
        } else if name.starts_with("_policy_") {
            out.push(bad(
                DraftField::Name,
                "Names that start with `_policy_` belong to retention policy tiers.",
            ));
        } else if l.inputs().iter().any(|n| n == name) {
            out.push(bad(
                DraftField::Name,
                format!("`{name}` already exists in this database."),
            ));
        }
        if self.input != l.collection {
            out.push(bad(
                DraftField::Input,
                format!(
                    "A rollup reads {} itself. NodeDB builds no rollup from another rollup.",
                    l.collection
                ),
            ));
        }
        if self.outputs.is_empty() {
            out.push(bad(DraftField::Outputs, "Store at least one output."));
        }
        for o in &self.outputs {
            match (&o.column, o.func) {
                (None, RollupFn::Count) => {}
                (None, f) => out.push(bad(
                    DraftField::Outputs,
                    format!("{} needs a column.", f.label()),
                )),
                // A stored count(col) counts NULL rows too on NodeDB 0.7.0.
                (Some(c), RollupFn::Count) => out.push(bad(
                    DraftField::Outputs,
                    format!("COUNT({c}) would count rows where {c} is NULL. Store COUNT(*)."),
                )),
                (Some(c), _) if !l.numeric_fields.contains(c) => out.push(bad(
                    DraftField::Outputs,
                    format!("`{c}` is not a numeric column of {}.", l.collection),
                )),
                (Some(_), _) => {}
            }
            if !is_identifier(&o.alias) {
                out.push(bad(
                    DraftField::Outputs,
                    format!(
                        "`{}` is not a valid output name: use lowercase letters, digits, and underscores.",
                        o.alias
                    ),
                ));
            } else if o.alias == "bucket" || self.group_by.contains(&o.alias) {
                out.push(bad(
                    DraftField::Outputs,
                    format!("`{}` is already a column of the rollup.", o.alias),
                ));
            }
        }
        let mut aliases: Vec<&str> = self.outputs.iter().map(|o| o.alias.as_str()).collect();
        aliases.sort_unstable();
        if aliases.windows(2).any(|w| w[0] == w[1]) {
            out.push(bad(DraftField::Outputs, "Two outputs share a name."));
        }
        if let Some(g) = self.group_by.iter().find(|g| !l.group_fields.contains(g)) {
            out.push(bad(
                DraftField::Group,
                format!("`{g}` is not a text column of {}.", l.collection),
            ));
        }
        let dropped: Vec<&str> = l
            .group_fields
            .iter()
            .filter(|a| !self.group_by.contains(a))
            .map(String::as_str)
            .collect();
        if !dropped.is_empty() && !self.allow_lossy {
            out.push(bad(
                DraftField::Group,
                format!(
                    "Dropping {} merges series that differ in it. Allow dropping dimensions to continue.",
                    dropped.join(", ")
                ),
            ));
        }
        if let RefreshPolicy::Interval(i) = &self.refresh
            && !REFRESH_EVERY.contains(&i.as_str())
        {
            out.push(bad(
                DraftField::Refresh,
                format!("Refresh every {}.", REFRESH_EVERY.join(", ")),
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::timeseries::lifecycle::tests::lifecycle;

    fn out(func: RollupFn, column: Option<&str>, alias: &str) -> RollupOutput {
        RollupOutput {
            func,
            column: column.map(str::to_string),
            alias: alias.into(),
        }
    }

    fn draft() -> RollupDraft {
        RollupDraft {
            name: "sales_daily".into(),
            input: "sales".into(),
            bucket: Bucket::Day1,
            outputs: vec![
                out(RollupFn::Sum, Some("revenue"), "revenue"),
                out(RollupFn::Count, None, "sale_count"),
            ],
            group_by: vec!["store_id".into(), "product_id".into(), "currency".into()],
            refresh: RefreshPolicy::OnSeal,
            allow_lossy: false,
        }
    }

    fn fields(d: &RollupDraft) -> Vec<DraftField> {
        d.issues(&lifecycle()).iter().map(|i| i.field).collect()
    }

    #[test]
    fn a_valid_draft_has_no_issues() {
        assert!(draft().issues(&lifecycle()).is_empty());
    }

    /// Studio writes only lowercase names into a statement, so a draft
    /// refuses any other name before the review shows a statement.
    #[test]
    fn an_uppercase_name_is_refused_before_the_review() {
        let mut d = draft();
        d.name = "Sales_Daily".into();
        assert_eq!(fields(&d), [DraftField::Name]);
        let mut d = draft();
        d.outputs[0].alias = "Revenue".into();
        assert_eq!(fields(&d), [DraftField::Outputs]);
        let mut p = crate::models::timeseries::lifecycle::RetentionDraft::new(&lifecycle());
        p.name = "Sales_Retention".into();
        assert!(p.issue().is_some());
    }

    /// Studio takes a rollup named `_policy_<p>_tier<n>` for a retention
    /// policy's tier, so a user's rollup cannot take such a name.
    #[test]
    fn a_policy_tier_name_is_refused() {
        let mut d = draft();
        d.name = "_policy_x_tier1".into();
        assert_eq!(fields(&d), [DraftField::Name]);
        d.name = "_policy_mine".into();
        assert_eq!(fields(&d), [DraftField::Name]);
    }

    #[test]
    fn a_name_in_use_is_refused() {
        let mut d = draft();
        d.name = "sales_hourly".into();
        assert_eq!(fields(&d), [DraftField::Name]);
        d.name = "sales".into();
        assert_eq!(fields(&d), [DraftField::Name]);
    }

    #[test]
    fn a_rollup_of_a_rollup_is_refused() {
        let mut d = draft();
        d.input = "sales_hourly".into();
        assert_eq!(fields(&d), [DraftField::Input]);
    }

    /// The server stores NULLs for a column it does not have.
    #[test]
    fn a_column_the_collection_lacks_or_does_not_sum_is_refused() {
        for col in ["nosuch", "store_id"] {
            let mut d = draft();
            d.outputs.push(out(RollupFn::Sum, Some(col), "x"));
            assert_eq!(fields(&d), [DraftField::Outputs], "{col}");
        }
        let mut d = draft();
        d.group_by.push("nosuch".into());
        assert!(fields(&d).contains(&DraftField::Group));
    }

    #[test]
    fn a_stored_count_of_a_column_is_refused() {
        let mut d = draft();
        d.outputs.push(out(RollupFn::Count, Some("revenue"), "n"));
        let issues = d.issues(&lifecycle());
        assert!(issues[0].message.contains("Store COUNT(*)"), "{issues:?}");
    }

    #[test]
    fn an_output_name_that_is_already_a_column_is_refused() {
        for alias in ["bucket", "store_id"] {
            let mut d = draft();
            d.outputs[0].alias = alias.into();
            assert_eq!(fields(&d), [DraftField::Outputs], "{alias}");
        }
        let mut d = draft();
        d.outputs[1].alias = "revenue".into();
        assert_eq!(fields(&d), [DraftField::Outputs]);
    }

    #[test]
    fn dropping_a_dimension_needs_consent() {
        let mut d = draft();
        d.group_by = vec!["currency".into()];
        assert_eq!(fields(&d), [DraftField::Group]);
        d.allow_lossy = true;
        assert!(d.issues(&lifecycle()).is_empty());
    }

    #[test]
    fn only_the_offered_refresh_intervals_pass() {
        let mut d = draft();
        d.refresh = RefreshPolicy::Interval("5m".into());
        assert!(d.issues(&lifecycle()).is_empty());
        d.refresh = RefreshPolicy::Interval("0s'); DROP".into());
        assert_eq!(fields(&d), [DraftField::Refresh]);
    }

    #[test]
    fn the_statement_names_no_retention() {
        let sql = draft().sql();
        assert!(sql.starts_with("CREATE CONTINUOUS AGGREGATE sales_daily\nON sales\nBUCKET '1d'"));
        assert!(!sql.contains("retention"), "{sql}");
    }
}
