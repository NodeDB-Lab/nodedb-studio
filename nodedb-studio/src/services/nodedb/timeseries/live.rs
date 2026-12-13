//! Live checks against a NodeDB 0.7.0 server: see `service::live`. Each test
//! drops and re-creates its own `studio_probe_t_*` objects, so a second run
//! starts from the same rows.

use nodedb_client::traits::NodeDb;
use nodedb_types::{NdbDateTime, Value};

use crate::models::collection::Profile;
use crate::models::format::epoch;
use crate::models::records::Filter;
use crate::models::timeseries::{
    Aggregate, Bucket, ExploreQuery, GapPolicy, Measure, PointState, TimeSpan, Unsupported,
};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::service::live;
use crate::services::nodedb::timeseries::chart::ChartQuery;
use crate::services::nodedb::timeseries::explore::schema;
use crate::services::timeseries_data::TimeseriesData;

pub(super) const H: i64 = 3_600;
pub(super) const DAY: i64 = epoch(2026, 6, 1, 0, 0, 0);

pub(super) async fn run(svc: &NodeDbConnectionService, sql: &str) {
    svc.client(None)
        .expect("a session")
        .query(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// A fresh timeseries collection `name` with four rows on 2026-06-01:
/// host `a` 10 and 20 at 00:xx, host `b` NULL at 01:10, host `a` 30 at 03:10.
pub(super) async fn seed(svc: &NodeDbConnectionService, name: &str) {
    run(svc, &format!("DROP COLLECTION IF EXISTS {name}")).await;
    run(
        svc,
        &format!(
            "CREATE COLLECTION {name} (ts TIMESTAMP TIME_KEY, host VARCHAR, v FLOAT, n BIGINT) WITH (engine='timeseries')"
        ),
    )
    .await;
    run(
        svc,
        &format!(
            "INSERT INTO {name} (ts, host, v, n) VALUES ('2026-06-01 00:10:00', 'a', 10.0, 1), ('2026-06-01 00:20:00', 'a', 20.0, 2), ('2026-06-01 01:10:00', 'b', NULL, 3), ('2026-06-01 03:10:00', 'a', 30.0, 4)"
        ),
    )
    .await;
}

fn query(collection: &str, measure: Measure, group: Option<&str>) -> ExploreQuery {
    ExploreQuery {
        collection: collection.into(),
        time_field: "ts".into(),
        measure,
        filters: Vec::new(),
        bucket: Bucket::Hour1,
        group_by: group.map(str::to_string),
        gap: GapPolicy::Missing,
        span: TimeSpan::new(DAY, DAY + 24 * H),
    }
}

/// Each bucket's start and value, oldest first, for the one series.
fn points(r: &crate::models::timeseries::ExploreResult) -> Vec<(i64, Option<f64>)> {
    assert_eq!(r.series.len(), 1, "{:?}", r.series);
    r.series[0]
        .points
        .iter()
        .map(|p| (p.start, p.value))
        .collect()
}

const C: &str = "studio_probe_t_chart";

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_timeseries_catalog_reads_the_engine_and_the_time_key() {
    let svc = live().await;
    seed(&svc, C).await;
    run(&svc, "DROP COLLECTION IF EXISTS studio_probe_t_doc").await;
    run(
        &svc,
        "CREATE COLLECTION studio_probe_t_doc (id TEXT PRIMARY KEY, at TIMESTAMP) WITH (engine='document_strict')",
    )
    .await;
    // NodeDB 0.7.0 keeps a quoted name's case.
    run(
        &svc,
        "CREATE COLLECTION IF NOT EXISTS \"Studio_Probe_T_Mixed\" (ts TIMESTAMP TIME_KEY, v FLOAT) WITH (engine='timeseries')",
    )
    .await;
    let catalog = svc.time_sources().await.expect("catalog");
    let mixed = catalog.source("Studio_Probe_T_Mixed").expect("listed");
    assert_eq!(mixed.profile, Profile::Timeseries, "read, not guessed");
    // Studio writes only lowercase names into a statement, and says so.
    assert!(matches!(
        svc.explore(&query("Studio_Probe_T_Mixed", Measure::count_rows(), None))
            .await,
        Err(StudioError::Refused { .. })
    ));
    let ts = catalog.source(C).expect("the seed is listed");
    assert_eq!(ts.profile, Profile::Timeseries);
    assert!(ts.eligible(), "{ts:?}");
    assert_eq!(ts.default_time_field().map(|t| t.name.as_str()), Some("ts"));
    assert!(ts.time_fields[0].time_key);
    let names: Vec<&str> = ts.fields.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(
        names,
        ["ts", "host", "v", "n"],
        "no synthetic id, no setting"
    );
    assert_eq!(
        ts.numeric_fields()
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>(),
        ["v", "n"]
    );
    assert_eq!(ts.group_fields()[0].name, "host");
    let doc = catalog.source("studio_probe_t_doc").expect("listed");
    assert_eq!(doc.unsupported, Some(Unsupported::NotTimeseries));
    // The clock is the server's: a 2026 or later instant.
    assert!(catalog.observed_at > DAY, "{}", catalog.observed_at);
}

/// Every aggregate against the four seeded rows, worked by hand. A column
/// the server silently dropped would fail the read, not show nothing.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_timeseries_chart_reads_each_aggregate_by_name() {
    let svc = live().await;
    seed(&svc, C).await;
    let cases: [(Measure, [Option<f64>; 3]); 6] = [
        (Measure::count_rows(), [Some(2.0), Some(1.0), Some(1.0)]),
        (
            Measure::of(Aggregate::Count, "v"),
            [Some(2.0), Some(0.0), Some(1.0)],
        ),
        (
            Measure::of(Aggregate::Sum, "v"),
            [Some(30.0), None, Some(30.0)],
        ),
        (
            Measure::of(Aggregate::Avg, "v"),
            [Some(15.0), None, Some(30.0)],
        ),
        (
            Measure::of(Aggregate::Min, "v"),
            [Some(10.0), None, Some(30.0)],
        ),
        (
            Measure::of(Aggregate::Max, "n"),
            [Some(2.0), Some(3.0), Some(4.0)],
        ),
    ];
    for (m, want) in cases {
        let label = m.label();
        let r = svc.explore(&query(C, m, None)).await.expect(&label);
        assert_eq!(
            points(&r),
            [(DAY, want[0]), (DAY + H, want[1]), (DAY + 3 * H, want[2])],
            "{label}: 02:00 has no row and stays a gap"
        );
        assert_eq!(r.rows_matched, 4, "{label}");
        assert_eq!(r.rows_scanned, Some(4), "{label}: no filter");
    }
    let avg = svc
        .explore(&query(C, Measure::of(Aggregate::Avg, "v"), None))
        .await
        .expect("avg");
    assert_eq!(avg.series[0].points[1].state, PointState::NullOnly);
    assert_eq!(avg.buckets.len(), 24);
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_timeseries_chart_groups_and_filters_by_bound_values() {
    let svc = live().await;
    seed(&svc, C).await;
    let mut q = query(C, Measure::of(Aggregate::Sum, "v"), Some("host"));
    let r = svc.explore(&q).await.expect("grouped");
    let keys: Vec<&str> = r.series.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, ["a", "b"], "heaviest first");
    q.filters = vec![Filter {
        field: "host".into(),
        value: "a".into(),
    }];
    let r = svc.explore(&q).await.expect("filtered");
    assert_eq!(r.rows_matched, 3);
    assert_eq!(r.rows_scanned, None, "not reported under a filter");
    // A quote in a value is a value, never SQL.
    q.filters[0].value = "a' OR 'x'='x".into();
    let r = svc.explore(&q).await.expect("bound");
    assert!(r.is_empty());
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_timeseries_an_empty_range_is_empty_and_a_wide_one_is_refused() {
    let svc = live().await;
    seed(&svc, C).await;
    let mut q = query(C, Measure::count_rows(), None);
    q.span = TimeSpan::new(epoch(2030, 1, 1, 0, 0, 0), epoch(2030, 1, 2, 0, 0, 0));
    // The decoder takes no answer without its columns.
    let r = svc
        .explore(&q)
        .await
        .expect("an empty range keeps its columns");
    assert!(r.is_empty());
    assert_eq!(r.rows_matched, 0);
    q.bucket = Bucket::Minute1;
    q.span = TimeSpan::new(DAY, DAY + 3 * 24 * H);
    assert!(matches!(
        svc.explore(&q).await,
        Err(StudioError::Refused { .. })
    ));
    q.span = TimeSpan::new(DAY, DAY);
    assert!(matches!(
        svc.explore(&q).await,
        Err(StudioError::Refused { .. })
    ));
}

/// Shapes near the safe one, read by the decoder of the safe one: NodeDB
/// 0.7.0 refuses some and answers others wrong, and none reads as data.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_timeseries_the_silently_wrong_shapes_fail_the_decoder() {
    let svc = live().await;
    seed(&svc, C).await;
    let client = svc.client(None).expect("a session");
    let schema = schema(&client, C).await.expect("schema");
    let chart = ChartQuery::new(&schema, &query(C, Measure::of(Aggregate::Avg, "v"), None))
        .expect("closed");
    let range = [
        Value::NaiveDateTime(NdbDateTime::from_micros(DAY * 1_000_000)),
        Value::NaiveDateTime(NdbDateTime::from_micros((DAY + 24 * H) * 1_000_000)),
    ];
    let wrong = [
        // 0.6.2 dropped its column. 0.7.0: "function first(...) does not exist".
        format!(
            "SELECT time_bucket('1h', ts) AS bucket, first(v, ts), count(*) FROM {C} WHERE ts >= $1 AND ts < $2 GROUP BY bucket"
        ),
        // 0.6.2 gave one NULL bucket. 0.7.0: "invalid positive interval".
        format!(
            "SELECT time_bucket('PT1H', ts) AS bucket, avg(v), count(*) FROM {C} WHERE ts >= $1 AND ts < $2 GROUP BY bucket"
        ),
        // Still on 0.7.0: one bucket at 1970 that holds every row.
        format!(
            "SELECT time_bucket(INTERVAL '1 hour', ts) AS bucket, avg(v), count(*) FROM {C} WHERE ts >= $1 AND ts < $2 GROUP BY bucket"
        ),
        // A column Studio did not ask for.
        format!(
            "SELECT time_bucket('1h', ts) AS bucket, avg(v), count(*), stddev(v) FROM {C} WHERE ts >= $1 AND ts < $2 GROUP BY bucket"
        ),
    ];
    for sql in wrong {
        let answer = client.execute_sql(&sql, &range).await;
        match answer {
            Ok(r) => assert!(chart.decode(&r).is_err(), "{sql}: {:?}", r.columns),
            Err(e) => println!("{sql}: the server refused it now: {e}"),
        }
    }
    // The safe shape itself reads.
    let r = client
        .execute_sql(&chart.sql(), &chart.params())
        .await
        .expect("runs");
    assert_eq!(chart.decode(&r).expect("decodes").len(), 3);
}
