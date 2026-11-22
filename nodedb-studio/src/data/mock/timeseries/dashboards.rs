//! Saved dashboards: the workspace documents the library lists.

use crate::models::format::epoch;
use crate::state::dashboards::Dashboards;
use crate::models::records::Filter;
use crate::models::timeseries::dashboard::{Dashboard, PanelDef, Refresh};
use crate::models::timeseries::{
    Aggregate, Bucket, ChartKind, ExploreQuery, GapPolicy, Measure, TimeSpan,
};

fn week() -> TimeSpan {
    TimeSpan::new(epoch(2026, 6, 7, 0, 0, 0), epoch(2026, 6, 14, 0, 0, 0))
}

fn usd() -> Filter {
    Filter {
        field: "currency".into(),
        value: "USD".into(),
    }
}

/// `source` is the collection and its time field.
fn panel(
    id: &str,
    title: &str,
    source: (&str, &str),
    measure: Measure,
    group: &str,
    kind: ChartKind,
    height: u32,
) -> PanelDef {
    PanelDef {
        id: id.into(),
        title: title.into(),
        query: ExploreQuery {
            collection: source.0.into(),
            time_field: source.1.into(),
            measure,
            filters: Vec::new(),
            bucket: Bucket::Day1,
            group_by: (!group.is_empty()).then(|| group.to_string()),
            gap: GapPolicy::Missing,
            span: week(),
        },
        kind,
        height,
    }
}

fn doc(
    id: &str,
    name: &str,
    revision: u64,
    saved_at: i64,
    filters: Vec<Filter>,
    panels: Vec<PanelDef>,
) -> Dashboard {
    Dashboard {
        id: Some(id.into()),
        name: name.into(),
        revision,
        saved_at: Some(saved_at),
        range: week(),
        refresh: Refresh::Off,
        filters,
        panels,
    }
}

/// The database the fixture documents belong to.
pub const DASH_DATABASE: &str = "analytics";

/// The three documents the design names, saves stamped by `now`.
pub fn seeded(now: fn() -> i64) -> Dashboards {
    let revenue = Measure::of(Aggregate::Sum, "revenue");
    let docs = vec![
                doc(
                    "dash-1",
                    "Sales analysis",
                    4,
                    epoch(2026, 6, 13, 10, 42, 0),
                    vec![usd()],
                    vec![
                        panel(
                            "p1",
                            "Daily revenue",
                            ("sales", "sold_at"),
                            revenue,
                            "store_id",
                            ChartKind::Line,
                            310,
                        ),
                        panel(
                            "p2",
                            "Sales count",
                            ("sales", "sold_at"),
                            Measure::count_rows(),
                            "store_id",
                            ChartKind::Bar,
                            270,
                        ),
                    ],
                ),
                doc(
                    "dash-2",
                    "Order volume",
                    2,
                    epoch(2026, 6, 12, 18, 4, 0),
                    Vec::new(),
                    vec![panel(
                        "p1",
                        "Sales per day",
                        ("sales", "sold_at"),
                        Measure::count_rows(),
                        "",
                        ChartKind::Area,
                        320,
                    )],
                ),
                doc(
                    "dash-3",
                    "Delivery trends",
                    1,
                    epoch(2026, 6, 11, 9, 30, 0),
                    Vec::new(),
                    vec![panel(
                        "p1",
                        "Shipments scheduled",
                        ("shipments", "scheduled_at"),
                        Measure::count_rows(),
                        "status",
                        ChartKind::Bar,
                        320,
                    )],
                ),
        ];
    Dashboards::with(
        docs.into_iter()
            .map(|d| (DASH_DATABASE.to_string(), d))
            .collect(),
        now,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> i64 {
        epoch(2026, 6, 13, 13, 40, 0)
    }

    #[test]
    fn the_library_lists_the_three_documents_the_design_names() {
        let names: Vec<String> = seeded(now).list(DASH_DATABASE).into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["Sales analysis", "Order volume", "Delivery trends"]);
    }

    #[test]
    fn each_document_names_its_collections() {
        let l = seeded(now).list(DASH_DATABASE);
        assert_eq!(l[0].collections, ["sales"]);
        assert_eq!(l[2].collections, ["shipments"]);
        assert_eq!(l[0].panels, 2);
    }

    #[test]
    fn a_new_document_takes_the_next_id() {
        let mut s = seeded(now);
        let d = s.get(DASH_DATABASE, "dash-1").expect("doc");
        let copy = s.save_as(DASH_DATABASE, "Copy", &d).expect("copy");
        assert_eq!(copy.id.as_deref(), Some("dash-4"));
        assert_eq!(copy.saved_at, Some(now()));
    }
}
