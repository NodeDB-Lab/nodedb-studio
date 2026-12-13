//! The lifecycle statements Studio sends, and shows before it sends them.
//! One text for the review, the mock, and the server.
//!
//! Every statement here exists on NodeDB 0.7.0. The callers check names
//! (`is_identifier`) and pass only closed values: a bucket from `Bucket`, a
//! refresh from `REFRESH_EVERY` or a fixed policy, a whole number of days.
//! Nothing here quotes free text.

use crate::models::timeseries::lifecycle::Retention;
use crate::models::timeseries::rollup::{RefreshPolicy, RollupOutput};

pub fn create_rollup(
    name: &str,
    input: &str,
    bucket: &str,
    outputs: &[RollupOutput],
    group_by: &[String],
    refresh: &RefreshPolicy,
) -> String {
    let outputs: Vec<String> = outputs
        .iter()
        .map(|o| match &o.column {
            Some(c) => format!("{}({c}) AS {}", o.func.sql(), o.alias),
            None => format!("count(*) AS {}", o.alias),
        })
        .collect();
    let mut sql = format!(
        "CREATE CONTINUOUS AGGREGATE {name}\nON {input}\nBUCKET '{bucket}'\nAGGREGATE {}",
        outputs.join(",\n          ")
    );
    if !group_by.is_empty() {
        sql.push_str(&format!("\nGROUP BY {}", group_by.join(", ")));
    }
    sql.push_str(&format!("\nWITH ({})", refresh.sql()));
    sql
}

pub fn drop_rollup(name: &str) -> String {
    format!("DROP CONTINUOUS AGGREGATE {name}")
}

pub fn refresh_rollup(name: &str) -> String {
    format!("REFRESH CONTINUOUS AGGREGATE {name}")
}

/// A policy with one raw tier. Studio never writes `WITH (retention=...)` on
/// a collection: NodeDB 0.6.2 accepted it and enforced nothing, and whether
/// 0.7.0 enforces it is unconfirmed.
pub fn create_retention(policy: &str, collection: &str, raw_keep: Retention) -> String {
    format!(
        "CREATE RETENTION POLICY {policy} ON {collection} (RAW RETAIN '{}')",
        raw_keep.label()
    )
}

pub fn drop_retention(policy: &str) -> String {
    format!("DROP RETENTION POLICY {policy}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::timeseries::rollup::RollupFn;

    #[test]
    fn a_rollup_states_its_bucket_outputs_grouping_and_refresh() {
        let outputs = [
            RollupOutput {
                func: RollupFn::Sum,
                column: Some("v".into()),
                alias: "v_sum".into(),
            },
            RollupOutput {
                func: RollupFn::Count,
                column: None,
                alias: "row_count".into(),
            },
        ];
        assert_eq!(
            create_rollup(
                "c_hourly",
                "c",
                "1h",
                &outputs,
                &["host".into()],
                &RefreshPolicy::Manual
            ),
            "CREATE CONTINUOUS AGGREGATE c_hourly\nON c\nBUCKET '1h'\nAGGREGATE sum(v) AS v_sum,\n          count(*) AS row_count\nGROUP BY host\nWITH (refresh_policy='manual')"
        );
        let ungrouped = create_rollup(
            "c_hourly",
            "c",
            "1h",
            &outputs[..1],
            &[],
            &RefreshPolicy::OnFlush,
        );
        assert!(!ungrouped.contains("GROUP BY"), "{ungrouped}");
    }

    #[test]
    fn the_other_statements_are_one_line_each() {
        assert_eq!(drop_rollup("r"), "DROP CONTINUOUS AGGREGATE r");
        assert_eq!(refresh_rollup("r"), "REFRESH CONTINUOUS AGGREGATE r");
        assert_eq!(
            create_retention("p", "c", Retention::Days(400)),
            "CREATE RETENTION POLICY p ON c (RAW RETAIN '400d')"
        );
        assert_eq!(drop_retention("p"), "DROP RETENTION POLICY p");
    }
}
