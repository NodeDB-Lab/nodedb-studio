//! The catalog the Timeseries pages read and the chart read, over NodeDB
//! 0.7.0. Each read runs on one client from start to end.

use std::collections::BTreeMap;

use nodedb_client::NativeClient;
use nodedb_client::traits::NodeDb;
use nodedb_types::NdbDateTime;

use crate::models::collection::Profile;
use crate::models::timeseries::{
    Aggregate, ExploreQuery, ExploreResult, Point, PointState, Series, TimeCatalog, TimeSource,
    Unsupported,
};
use crate::services::decode::decode_rows;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::explorer::records::table;
use crate::services::nodedb::sql::quoted;
use crate::services::nodedb::timeseries::chart::{Bucketed, ChartQuery, Schema};

/// The series key of rows whose group value is NULL.
// ponytail: a text label, so a group whose value is this very text shares
// its series. Give `Series` a NULL key if that ever matters.
pub(in crate::services::nodedb) const NULL_GROUP: &str = "(null)";

/// `SHOW COLLECTIONS` names an array with this partition strategy. An array
/// is never a timeseries.
const ARRAY_STRATEGY: &str = "array";

/// Why a collection of `schema` has no chart, if it has none.
fn unsupported(schema: &Schema) -> Option<Unsupported> {
    match schema.profile() {
        Profile::KeyValue => Some(Unsupported::KeyValue),
        Profile::Timeseries if schema.time_fields().is_empty() => Some(Unsupported::NoTimestamp),
        Profile::Timeseries => None,
        Profile::Document
        | Profile::DocumentStrict
        | Profile::Columnar
        | Profile::Spatial
        | Profile::Vector
        | Profile::Array => Some(Unsupported::NotTimeseries),
    }
}

/// The points of each group, heaviest first. A bucket the server did not
/// return is absent: the chart shows a gap. A bucket of NULL values is
/// present with no value.
pub(in crate::services::nodedb) fn series_of(
    rows: Vec<Bucketed>,
    q: &ExploreQuery,
    now: i64,
) -> Vec<Series> {
    let size = q.bucket.seconds();
    let mut groups: BTreeMap<String, Vec<Bucketed>> = BTreeMap::new();
    for r in rows {
        let key = match &r.group {
            None => String::new(),
            Some(Some(g)) => g.clone(),
            Some(None) => NULL_GROUP.to_string(),
        };
        groups.entry(key).or_default().push(r);
    }
    let mut series: Vec<Series> = groups
        .into_iter()
        .map(|(key, mut rows)| {
            rows.sort_by_key(|r| r.start);
            let weight = match q.measure.aggregate {
                Aggregate::Count | Aggregate::Sum => rows.iter().filter_map(|r| r.value).sum(),
                Aggregate::Avg | Aggregate::Min | Aggregate::Max => {
                    rows.iter().map(|r| r.rows as f64).sum()
                }
            };
            Series {
                key,
                weight,
                points: rows
                    .iter()
                    .map(|r| Point {
                        start: r.start,
                        value: r.value,
                        state: if r.value.is_some() {
                            PointState::Observed
                        } else {
                            PointState::NullOnly
                        },
                        provisional: r.start + size > now,
                    })
                    .collect(),
            }
        })
        .collect();
    series.sort_by(|a, b| {
        b.weight
            .total_cmp(&a.weight)
            .then_with(|| a.key.cmp(&b.key))
    });
    series
}

/// The columns of `collection`, from its `DESCRIBE`. Quoted, a name the
/// catalog listed reads as written.
pub(in crate::services::nodedb) async fn schema(
    c: &NativeClient,
    collection: &str,
) -> Result<Schema, StudioError> {
    let describe = table(
        c,
        &format!("DESCRIBE {}", quoted(collection, "collection")?),
    )
    .await?;
    Schema::from_describe(collection, &describe)
}

/// The server's clock, epoch seconds.
pub(in crate::services::nodedb) async fn server_now(c: &NativeClient) -> Result<i64, StudioError> {
    let t = table(c, "SELECT now()").await?;
    let text = decode_rows(&t, &["now()"], |r| Ok(r.field("now()")?.to_string()))?
        .into_iter()
        .next()
        .ok_or_else(|| StudioError::MalformedRows {
            reason: "SELECT now() returned no row".to_string(),
        })?;
    NdbDateTime::parse(&text)
        .map(|t| t.unix_secs())
        .ok_or_else(|| StudioError::MalformedRows {
            reason: format!("SELECT now() returned `{text}`, not a time"),
        })
}

impl NodeDbConnectionService {
    pub(in crate::services::nodedb) async fn ts_sources(&self) -> Result<TimeCatalog, StudioError> {
        let c = self.client(None)?;
        let listed = table(&c, "SHOW COLLECTIONS").await?;
        let names = decode_rows(&listed, &["name", "partition_strategy"], |r| {
            Ok((
                r.field("name")?.to_string(),
                r.field("partition_strategy")? == ARRAY_STRATEGY,
            ))
        })?;
        let mut sources = Vec::with_capacity(names.len());
        // ponytail: one DESCRIBE per collection: only DESCRIBE names the
        // engine and the columns. No row count either: `count(*)` would scan
        // every collection, and an empty range already reads as empty.
        for (name, is_array) in names {
            let source = if is_array {
                TimeSource {
                    collection: name,
                    profile: Profile::Array,
                    time_fields: Vec::new(),
                    fields: Vec::new(),
                    money: Vec::new(),
                    unsupported: Some(Unsupported::NotTimeseries),
                }
            } else {
                let schema = schema(&c, &name).await?;
                TimeSource {
                    collection: name,
                    profile: schema.profile(),
                    time_fields: schema.time_fields(),
                    fields: schema.fields(),
                    // The server declares no money field.
                    money: Vec::new(),
                    unsupported: unsupported(&schema),
                }
            };
            sources.push(source);
        }
        Ok(TimeCatalog {
            observed_at: server_now(&c).await?,
            sources,
        })
    }

    pub(in crate::services::nodedb) async fn ts_explore(
        &self,
        q: &ExploreQuery,
    ) -> Result<ExploreResult, StudioError> {
        let c = self.client(None)?;
        let chart = ChartQuery::new(&schema(&c, &q.collection).await?, q)?;
        let now = server_now(&c).await?;
        let result = c.execute_sql(&chart.sql(), &chart.params()).await?;
        let rows = chart.decode(&result)?;
        let matched: u64 = rows.iter().map(|r| r.rows).sum();
        Ok(ExploreResult {
            query: q.clone(),
            observed_at: now,
            series: series_of(rows, q, now),
            buckets: q.span.bucket_starts(q.bucket),
            // Before filters the server counts nothing for us. With no filter
            // the two are the same rows.
            rows_scanned: q.filters.is_empty().then_some(matched),
            rows_matched: matched,
            unit: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::format::epoch;
    use crate::models::timeseries::{Bucket, GapPolicy, Measure, TimeSpan};

    const H: i64 = 3_600;
    const DAY: i64 = epoch(2026, 6, 1, 0, 0, 0);

    fn q(aggregate: Aggregate) -> ExploreQuery {
        ExploreQuery {
            collection: "c".into(),
            time_field: "ts".into(),
            measure: Measure::of(aggregate, "v"),
            filters: Vec::new(),
            bucket: Bucket::Hour1,
            group_by: Some("host".into()),
            gap: GapPolicy::Missing,
            span: TimeSpan::new(DAY, DAY + 24 * H),
        }
    }

    fn row(start: i64, group: Option<&str>, value: Option<f64>, rows: u64) -> Bucketed {
        Bucketed {
            start,
            group: Some(group.map(str::to_string)),
            value,
            rows,
        }
    }

    #[test]
    fn an_absent_bucket_stays_a_gap_and_a_null_bucket_has_no_value() {
        let s = series_of(
            vec![
                row(DAY + 3 * H, Some("a"), Some(30.0), 1),
                row(DAY, Some("a"), Some(15.0), 2),
                row(DAY + H, Some("b"), None, 1),
            ],
            &q(Aggregate::Avg),
            DAY + 24 * H,
        );
        let a = s.iter().find(|s| s.key == "a").expect("a");
        let starts: Vec<i64> = a.points.iter().map(|p| p.start).collect();
        assert_eq!(starts, [DAY, DAY + 3 * H], "no point invented between them");
        let b = s.iter().find(|s| s.key == "b").expect("b");
        assert_eq!(b.points[0].value, None);
        assert_eq!(b.points[0].state, PointState::NullOnly);
        assert!(
            s.iter()
                .flat_map(|s| &s.points)
                .all(|p| p.state != PointState::Observed || p.value.is_some())
        );
    }

    #[test]
    fn series_rank_by_their_sum_or_their_rows() {
        let rows = || {
            vec![
                row(DAY, Some("a"), Some(1.0), 5),
                row(DAY, Some("b"), Some(9.0), 1),
            ]
        };
        let by_sum = series_of(rows(), &q(Aggregate::Sum), DAY);
        assert_eq!(by_sum[0].key, "b");
        let by_rows = series_of(rows(), &q(Aggregate::Max), DAY);
        assert_eq!(by_rows[0].key, "a");
    }

    #[test]
    fn a_null_group_is_its_own_series_and_the_current_bucket_is_provisional() {
        let s = series_of(
            vec![
                row(DAY, None, Some(1.0), 1),
                row(DAY + H, Some("a"), Some(1.0), 1),
            ],
            &q(Aggregate::Sum),
            DAY + H + 60,
        );
        assert!(s.iter().any(|s| s.key == NULL_GROUP));
        let a = s.iter().find(|s| s.key == "a").expect("a");
        assert!(a.points[0].provisional);
        let n = s.iter().find(|s| s.key == NULL_GROUP).expect("null");
        assert!(!n.points[0].provisional);
    }
}
