//! Lifecycle drafts: the rules for building a rollup and queueing changes
//! for review. Plain functions, so each rule is tested without a renderer.

use crate::models::timeseries::lifecycle::{
    Lifecycle, LifecycleChange, RollupDraft, RollupFn, RollupOutput,
};
use crate::state::timeseries::LifeUi;

/// The name a stored output gets when the person ticks it.
pub fn default_alias(func: RollupFn, column: Option<&str>) -> String {
    match (func, column) {
        (RollupFn::Count, _) | (_, None) => "row_count".to_string(),
        (RollupFn::Sum, Some(c)) => c.to_string(),
        (RollupFn::Min, Some(c)) => format!("min_{c}"),
        (RollupFn::Max, Some(c)) => format!("max_{c}"),
    }
}

/// The outputs a rollup of the collection can store: a row count, and a
/// sum, minimum, and maximum of each numeric column.
pub fn candidate_outputs(l: &Lifecycle) -> Vec<RollupOutput> {
    let mut out = vec![RollupOutput {
        func: RollupFn::Count,
        column: None,
        alias: default_alias(RollupFn::Count, None),
    }];
    for c in &l.numeric_fields {
        for f in RollupFn::ALL {
            if f != RollupFn::Count {
                out.push(RollupOutput {
                    func: f,
                    column: Some(c.clone()),
                    alias: default_alias(f, Some(c)),
                });
            }
        }
    }
    out
}

/// Tick or untick an output.
pub fn toggle_output(d: &mut RollupDraft, o: &RollupOutput) {
    match d
        .outputs
        .iter()
        .position(|x| x.func == o.func && x.column == o.column)
    {
        Some(at) => {
            d.outputs.remove(at);
        }
        None => d.outputs.push(o.clone()),
    }
}

/// Tick or untick a dimension.
pub fn toggle_dimension(d: &mut RollupDraft, dim: &str) {
    match d.group_by.iter().position(|g| g == dim) {
        Some(at) => {
            d.group_by.remove(at);
        }
        None => d.group_by.push(dim.to_string()),
    }
}

/// Queue a change for review. A change of the same kind and target
/// replaces the one already waiting: only the last wish counts.
pub fn queue(ui: &mut LifeUi, change: LifecycleChange) {
    let same = |c: &LifecycleChange| match (c, &change) {
        (LifecycleChange::CreateRetention(_), LifecycleChange::CreateRetention(_))
        | (LifecycleChange::LatePolicy(_), LifecycleChange::LatePolicy(_)) => true,
        (LifecycleChange::DropRetention(a), LifecycleChange::DropRetention(b))
        | (LifecycleChange::DropRollup(a), LifecycleChange::DropRollup(b)) => a == b,
        (LifecycleChange::CreateRollup(a), LifecycleChange::CreateRollup(b)) => {
            a.name.trim() == b.name.trim()
        }
        _ => false,
    };
    ui.pending.retain(|c| !same(c));
    ui.pending.push(change);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::timeseries::lifecycle::{Retention, RetentionDraft};
    use crate::services::MockConnectionService;
    use crate::services::timeseries_data::TimeseriesData;

    async fn lifecycle() -> Lifecycle {
        MockConnectionService::ready()
            .lifecycle("sales")
            .await
            .expect("lifecycle")
    }

    #[tokio::test]
    async fn the_collection_offers_every_aggregate_of_its_numbers_and_a_row_count() {
        let l = lifecycle().await;
        let c = candidate_outputs(&l);
        assert!(c.iter().any(|o| o.logical() == "COUNT(*)"));
        assert!(c.iter().any(|o| o.logical() == "SUM(revenue)"));
        assert!(c.iter().any(|o| o.logical() == "MAX(quantity)"));
        assert!(
            !c.iter()
                .any(|o| o.func == RollupFn::Count && o.column.is_some()),
            "a stored count of a column counts NULL rows"
        );
        let mut aliases: Vec<&str> = c.iter().map(|o| o.alias.as_str()).collect();
        aliases.sort_unstable();
        aliases.dedup();
        assert_eq!(aliases.len(), c.len(), "aliases are unique");
    }

    #[tokio::test]
    async fn every_candidate_passes_the_draft_checks() {
        let l = lifecycle().await;
        let mut d = RollupDraft::blank(&l);
        d.name = "sales_all".into();
        d.outputs = candidate_outputs(&l);
        assert!(d.issues(&l).is_empty(), "{:?}", d.issues(&l));
    }

    #[tokio::test]
    async fn ticking_twice_unticks() {
        let l = lifecycle().await;
        let mut d = RollupDraft::blank(&l);
        let o = candidate_outputs(&l)[1].clone();
        toggle_output(&mut d, &o);
        assert_eq!(d.outputs.len(), 1);
        toggle_output(&mut d, &o);
        assert!(d.outputs.is_empty());
        let before = d.group_by.clone();
        toggle_dimension(&mut d, "store_id");
        assert_eq!(d.group_by.len(), before.len() - 1);
        toggle_dimension(&mut d, "store_id");
        assert_eq!(d.group_by.len(), before.len());
    }

    #[tokio::test]
    async fn a_later_change_of_the_same_kind_replaces_the_earlier_one() {
        let l = lifecycle().await;
        let mut ui = LifeUi::default();
        let mut a = RetentionDraft::new(&l);
        a.raw_keep = Retention::Days(30);
        let mut b = RetentionDraft::new(&l);
        b.raw_keep = Retention::Days(60);
        queue(&mut ui, LifecycleChange::CreateRetention(a));
        queue(&mut ui, LifecycleChange::DropRetention("p".into()));
        queue(&mut ui, LifecycleChange::CreateRetention(b.clone()));
        queue(&mut ui, LifecycleChange::DropRetention("p".into()));
        assert_eq!(ui.pending.len(), 2);
        assert!(ui.pending.contains(&LifecycleChange::CreateRetention(b)));
    }

    #[tokio::test]
    async fn changes_to_different_rollups_all_wait() {
        let l = lifecycle().await;
        let mut ui = LifeUi::default();
        let mut d = RollupDraft::blank(&l);
        d.name = "a".into();
        queue(&mut ui, LifecycleChange::CreateRollup(d.clone()));
        d.name = "b".into();
        queue(&mut ui, LifecycleChange::CreateRollup(d.clone()));
        queue(&mut ui, LifecycleChange::CreateRollup(d));
        queue(&mut ui, LifecycleChange::DropRollup("x".into()));
        queue(&mut ui, LifecycleChange::DropRollup("y".into()));
        assert_eq!(ui.pending.len(), 4);
    }
}
