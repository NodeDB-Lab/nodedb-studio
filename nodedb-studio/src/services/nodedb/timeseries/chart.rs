//! The one chart read NodeDB 0.6.2 answers correctly, as a closed type.
//!
//! Near that shape the server answers wrong with no error: an aggregate it
//! does not know loses its column, a bucket it cannot parse becomes one
//! NULL bucket, an alias is ignored, a document collection takes another
//! path that names the bucket `group_0`. So a `ChartQuery` can only hold
//! what was proven live: a column handle comes only from the collection's
//! `DESCRIBE` (`Schema`), with the kind the aggregate needs; the bucket is a
//! `Bucket`; the aggregate one of five; the range bound and at most
//! `MAX_BUCKETS` long. The answer is read by column name and must carry
//! exactly the columns asked for.

use nodedb_client::QueryResult;
use nodedb_types::columnar::ColumnType;
use nodedb_types::{NdbDateTime, Value};

use crate::models::collection::Profile;
use crate::models::timeseries::{
    Aggregate, Bucket, COUNT_ROWS, ExploreQuery, FieldInfo, GapPolicy, MAX_BUCKETS, TimeField,
    TimeSpan, chart_sql,
};
use crate::services::decode::{Table, decode_rows};
use crate::services::error::StudioError;
use crate::services::nodedb::explorer::profile_of_describe;
use crate::services::nodedb::sql::ident;

/// `name` written bare: a lower-case identifier. NodeDB 0.6.2 folds a
/// quoted name to lower case when it reads it, so a name with a capital or
/// a space cannot be reached at all, and a quoted collection name in a write
/// skips the collection's checks.
pub(in crate::services::nodedb) fn bare<'a>(
    name: &'a str,
    what: &str,
) -> Result<&'a str, StudioError> {
    let name = ident(name, what).map_err(|_| unwritable(name, what))?;
    if name.starts_with(|c: char| c.is_ascii_digit())
        || name.chars().any(|c| c.is_ascii_uppercase())
    {
        return Err(unwritable(name, what));
    }
    Ok(name)
}

fn unwritable(name: &str, what: &str) -> StudioError {
    StudioError::Unsupported {
        what: format!(
            "the {what} `{name}`: Studio writes only lower-case names of letters, digits and underscores, because NodeDB 0.6.2 folds any other name to lower case and cannot find it"
        ),
    }
}

fn refused(reason: impl Into<String>) -> StudioError {
    StudioError::Refused {
        reason: reason.into(),
    }
}

/// What a column holds, as its declared type says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Time,
    Number,
    Text,
    Other,
}

fn kind_of(declared: &str) -> (Kind, String) {
    match ColumnType::from_declared_type(declared) {
        Some(ColumnType::Timestamp | ColumnType::Timestamptz | ColumnType::SystemTimestamp) => {
            (Kind::Time, "timestamp".to_string())
        }
        Some(ColumnType::Int64) => (Kind::Number, "int64".to_string()),
        Some(ColumnType::Float64) => (Kind::Number, "float64".to_string()),
        Some(ColumnType::Decimal(_)) => (Kind::Number, "decimal".to_string()),
        Some(ColumnType::String) => (Kind::Text, "string".to_string()),
        _ => (Kind::Other, declared.to_ascii_lowercase()),
    }
}

#[derive(Debug, Clone)]
struct Column {
    name: String,
    kind: Kind,
    type_label: String,
    time_key: bool,
}

/// A collection's columns as its `DESCRIBE` declares them. The only source
/// of the column handles a `ChartQuery` takes.
#[derive(Debug, Clone)]
pub(in crate::services::nodedb) struct Schema {
    collection: String,
    profile: Profile,
    columns: Vec<Column>,
}

/// A timestamp column of the schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::nodedb) struct TimeCol(String);
/// A numeric column of the schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::nodedb) struct NumberCol(String);
/// A text column of the schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::nodedb) struct TextCol(String);

impl Schema {
    /// The schema `describe` declares for `collection`. Rows named `__*`
    /// are settings, and a timeseries collection's `id` row is made up: a
    /// query cannot read it.
    pub(in crate::services::nodedb) fn from_describe(
        collection: &str,
        describe: &Table,
    ) -> Result<Schema, StudioError> {
        let profile = profile_of_describe(collection, describe)?;
        let rows = decode_rows(describe, &["field", "type"], |r| {
            Ok((r.field("field")?.to_string(), r.field("type")?.to_string()))
        })?;
        let columns = rows
            .into_iter()
            .filter(|(f, _)| !f.starts_with("__"))
            .filter(|(f, _)| !(profile == Profile::Timeseries && f == "id"))
            .map(|(name, declared)| {
                let (kind, type_label) = kind_of(&declared);
                Column {
                    time_key: declared.to_ascii_uppercase().contains("TIME_KEY"),
                    name,
                    kind,
                    type_label,
                }
            })
            .collect();
        Ok(Schema {
            collection: collection.to_string(),
            profile,
            columns,
        })
    }

    pub(in crate::services::nodedb) fn profile(&self) -> Profile {
        self.profile
    }

    /// The timestamp columns, the declared time key marked.
    pub(in crate::services::nodedb) fn time_fields(&self) -> Vec<TimeField> {
        self.columns
            .iter()
            .filter(|c| c.kind == Kind::Time)
            .map(|c| TimeField {
                name: c.name.clone(),
                time_key: c.time_key,
            })
            .collect()
    }

    pub(in crate::services::nodedb) fn fields(&self) -> Vec<FieldInfo> {
        self.columns
            .iter()
            .map(|c| FieldInfo {
                name: c.name.clone(),
                numeric: c.kind == Kind::Number,
                type_label: c.type_label.clone(),
            })
            .collect()
    }

    pub(in crate::services::nodedb) fn names_of(&self, kind_number: bool) -> Vec<String> {
        let want = if kind_number {
            Kind::Number
        } else {
            Kind::Text
        };
        self.columns
            .iter()
            .filter(|c| c.kind == want && bare(&c.name, "column").is_ok())
            .map(|c| c.name.clone())
            .collect()
    }

    fn column(&self, name: &str, want: Kind, role: &str) -> Result<String, StudioError> {
        let c = self
            .columns
            .iter()
            .find(|c| c.name == name)
            .ok_or_else(|| refused(format!("{} has no column `{name}`.", self.collection)))?;
        if c.kind != want {
            return Err(refused(format!(
                "`{name}` is {}, so it cannot be {role}.",
                c.type_label
            )));
        }
        Ok(bare(&c.name, "column")?.to_string())
    }

    pub(in crate::services::nodedb) fn time(&self, name: &str) -> Result<TimeCol, StudioError> {
        self.column(name, Kind::Time, "the time of a chart")
            .map(TimeCol)
    }

    pub(in crate::services::nodedb) fn number(&self, name: &str) -> Result<NumberCol, StudioError> {
        self.column(name, Kind::Number, "summed, averaged or compared")
            .map(NumberCol)
    }

    pub(in crate::services::nodedb) fn text(&self, name: &str) -> Result<TextCol, StudioError> {
        self.column(name, Kind::Text, "a group or a filter")
            .map(TextCol)
    }
}

/// What each bucket shows. A count of a column counts its non-NULL values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::nodedb) enum Measure {
    Rows,
    CountNumber(NumberCol),
    CountText(TextCol),
    Sum(NumberCol),
    Avg(NumberCol),
    Min(NumberCol),
    Max(NumberCol),
}

impl Measure {
    /// The aggregate as written, which is also the server's name for its
    /// column: `avg(v)`.
    fn head(&self) -> String {
        let (f, col) = match self {
            Measure::Rows => return COUNT_ROWS.to_string(),
            Measure::CountNumber(c) => ("count", &c.0),
            Measure::CountText(c) => ("count", &c.0),
            Measure::Sum(c) => ("sum", &c.0),
            Measure::Avg(c) => ("avg", &c.0),
            Measure::Min(c) => ("min", &c.0),
            Measure::Max(c) => ("max", &c.0),
        };
        format!("{f}({col})")
    }
}

/// A bound range and a bucket that together span at most `MAX_BUCKETS`
/// buckets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::nodedb) struct Window {
    span: TimeSpan,
    bucket: Bucket,
}

impl Window {
    pub(in crate::services::nodedb) fn new(
        span: TimeSpan,
        bucket: Bucket,
    ) -> Result<Self, StudioError> {
        if span.end <= span.start {
            return Err(refused("The range must end after it starts."));
        }
        let n = span.bucket_starts(bucket).len();
        if n > MAX_BUCKETS {
            return Err(refused(format!(
                "The range spans more than {MAX_BUCKETS} buckets of {}. Studio reads at most {MAX_BUCKETS}: widen the bucket or shorten the range.",
                bucket.label()
            )));
        }
        Ok(Self { span, bucket })
    }
}

/// One bucket of one group, as the server answered.
#[derive(Debug, Clone, PartialEq)]
pub(in crate::services::nodedb) struct Bucketed {
    pub start: i64,
    /// `None` when the query does not group. `Some(None)` is a NULL group.
    pub group: Option<Option<String>>,
    /// `None`: every value in the bucket was NULL.
    pub value: Option<f64>,
    /// The rows in the bucket, NULL values included.
    pub rows: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub(in crate::services::nodedb) struct ChartQuery {
    collection: String,
    time: TimeCol,
    window: Window,
    measure: Measure,
    group: Option<TextCol>,
    filters: Vec<(TextCol, String)>,
}

impl ChartQuery {
    /// The closed form of `q` over `schema`, or why it has none.
    pub(in crate::services::nodedb) fn new(
        schema: &Schema,
        q: &ExploreQuery,
    ) -> Result<Self, StudioError> {
        if schema.profile != Profile::Timeseries {
            return Err(StudioError::Unsupported {
                what: format!(
                    "a chart of {}: NodeDB 0.6.2 buckets time correctly only in a timeseries collection",
                    schema.collection
                ),
            });
        }
        if q.gap != GapPolicy::Missing {
            return Err(StudioError::Unsupported {
                what: "filling gaps: Studio shows a bucket with no rows as a gap".to_string(),
            });
        }
        let measure = match (q.measure.aggregate, q.measure.field.as_deref()) {
            (Aggregate::Count, None) => Measure::Rows,
            (Aggregate::Count, Some(f)) => match schema.number(f) {
                Ok(c) => Measure::CountNumber(c),
                Err(_) => Measure::CountText(schema.text(f)?),
            },
            (a, None) => return Err(refused(format!("{} needs a column.", a.label()))),
            (Aggregate::Sum, Some(f)) => Measure::Sum(schema.number(f)?),
            (Aggregate::Avg, Some(f)) => Measure::Avg(schema.number(f)?),
            (Aggregate::Min, Some(f)) => Measure::Min(schema.number(f)?),
            (Aggregate::Max, Some(f)) => Measure::Max(schema.number(f)?),
        };
        let group = q.group_by.as_deref().map(|g| schema.text(g)).transpose()?;
        if group.as_ref().is_some_and(|g| g.0 == "bucket") {
            return Err(refused(
                "A column named `bucket` cannot group a chart: the bucket's own column has that name.",
            ));
        }
        let filters = q
            .filters
            .iter()
            .map(|f| Ok((schema.text(&f.field)?, f.value.clone())))
            .collect::<Result<_, StudioError>>()?;
        Ok(Self {
            collection: bare(&schema.collection, "collection")?.to_string(),
            time: schema.time(&q.time_field)?,
            window: Window::new(q.span, q.bucket)?,
            measure,
            group,
            filters,
        })
    }

    pub(in crate::services::nodedb) fn sql(&self) -> String {
        let filters: Vec<&str> = self.filters.iter().map(|(c, _)| c.0.as_str()).collect();
        chart_sql(
            &self.collection,
            &self.time.0,
            self.window.bucket,
            &self.measure.head(),
            self.group.as_ref().map(|g| g.0.as_str()),
            &filters,
        )
    }

    /// `$1` and `$2` are the range as UTC timestamps, then each filter's
    /// value in order.
    pub(in crate::services::nodedb) fn params(&self) -> Vec<Value> {
        let at = |secs: i64| Value::NaiveDateTime(NdbDateTime::from_micros(secs * 1_000_000));
        let mut out = vec![at(self.window.span.start), at(self.window.span.end)];
        out.extend(self.filters.iter().map(|(_, v)| Value::String(v.clone())));
        out
    }

    /// The columns the answer must carry, no more and no fewer.
    fn heads(&self) -> Vec<String> {
        let mut heads = vec!["bucket".to_string(), self.measure.head()];
        if self.measure != Measure::Rows {
            heads.push(COUNT_ROWS.to_string());
        }
        heads.extend(self.group.as_ref().map(|g| g.0.clone()));
        heads
    }

    /// The answer, cell by column name. No column at all is a range with no
    /// rows: that is how NodeDB 0.6.2 answers one.
    pub(in crate::services::nodedb) fn decode(
        &self,
        result: &QueryResult,
    ) -> Result<Vec<Bucketed>, StudioError> {
        if result.columns.is_empty() {
            return if result.rows.is_empty() {
                Ok(Vec::new())
            } else {
                Err(malformed("rows came back with no columns"))
            };
        }
        let heads = self.heads();
        let mut got = result.columns.clone();
        got.sort();
        let mut want = heads.clone();
        want.sort();
        if got != want {
            return Err(StudioError::UnexpectedColumns {
                expected: want.join(", "),
                got: got.join(", "),
            });
        }
        let at = |name: &str| result.columns.iter().position(|c| c == name);
        let (Some(b), Some(m), Some(n)) = (at("bucket"), at(&heads[1]), at(COUNT_ROWS)) else {
            return Err(malformed("a column went missing"));
        };
        let g = self.group.as_ref().and_then(|g| at(&g.0));
        let size = self.window.bucket.seconds();
        let first = self.window.span.start.div_euclid(size) * size;
        let mut out: Vec<Bucketed> = Vec::with_capacity(result.rows.len());
        for row in &result.rows {
            let cell = |i: usize| {
                row.get(i)
                    .ok_or_else(|| malformed("a row is shorter than its header"))
            };
            let start = match cell(b)? {
                Value::NaiveDateTime(t) | Value::DateTime(t) => t.micros.div_euclid(1_000_000),
                Value::Null => {
                    return Err(malformed(
                        "a bucket has no time: the server did not understand the bucket",
                    ));
                }
                other => return Err(malformed(&format!("a bucket is {other:?}, not a time"))),
            };
            if start % size != 0 || start < first || start >= self.window.span.end {
                return Err(malformed(&format!(
                    "the server returned a bucket at {start}, outside the {} buckets of the range",
                    self.window.bucket.label()
                )));
            }
            let value = number(cell(m)?)?;
            let rows = match cell(n)? {
                Value::Integer(k) if *k >= 1 => {
                    u64::try_from(*k).map_err(|_| malformed("a count is negative"))?
                }
                other => return Err(malformed(&format!("a bucket's row count is {other:?}"))),
            };
            let group = match g {
                None => None,
                Some(i) => Some(match cell(i)? {
                    Value::String(s) => Some(s.clone()),
                    Value::Null => None,
                    other => return Err(malformed(&format!("a group value is {other:?}"))),
                }),
            };
            if out.iter().any(|o| o.start == start && o.group == group) {
                return Err(malformed("the same bucket came back twice"));
            }
            out.push(Bucketed {
                start,
                group,
                value,
                rows,
            });
        }
        Ok(out)
    }
}

fn malformed(why: &str) -> StudioError {
    StudioError::MalformedRows {
        reason: format!("chart read: {why}"),
    }
}

/// An aggregate's value. NULL is a bucket whose values were all NULL.
fn number(v: &Value) -> Result<Option<f64>, StudioError> {
    match v {
        Value::Null => Ok(None),
        Value::Float(f) => Ok(Some(*f)),
        Value::Integer(i) => Ok(Some(*i as f64)),
        Value::Decimal(d) => d
            .to_string()
            .parse::<f64>()
            .map(Some)
            .map_err(|_| malformed(&format!("the value {d} is not a number"))),
        other => Err(malformed(&format!("a value is {other:?}, not a number"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::format::epoch;
    use crate::models::records::Filter;
    use crate::models::timeseries::Measure as Picked;

    fn table(rows: &[&[&str]]) -> Table {
        Table {
            columns: ["field", "type", "nullable", "primary_key"]
                .map(String::from)
                .to_vec(),
            rows: rows
                .iter()
                .map(|r| r.iter().map(|s| s.to_string()).collect())
                .collect(),
        }
    }

    /// `DESCRIBE studio_probe_t_c1` on NodeDB 0.6.2, as `to_table` prints it.
    fn schema() -> Schema {
        Schema::from_describe(
            "c1",
            &table(&[
                &["id", "TEXT", "false", "false"],
                &["ts", "TIMESTAMP TIME_KEY", "true", "false"],
                &["host", "VARCHAR", "true", "false"],
                &["v", "FLOAT", "true", "false"],
                &["n", "BIGINT", "true", "false"],
                &["d", "DECIMAL", "true", "false"],
                &["b", "BOOL", "true", "false"],
                &["Host Name", "VARCHAR", "true", "false"],
                &["__storage", "timeseries", "false", "false"],
                &["__collection_type", "timeseries", "false", "false"],
            ]),
        )
        .expect("schema")
    }

    const H: i64 = 3_600;
    const DAY: i64 = epoch(2026, 6, 1, 0, 0, 0);

    fn query() -> ExploreQuery {
        ExploreQuery {
            collection: "c1".into(),
            time_field: "ts".into(),
            measure: Picked::of(Aggregate::Avg, "v"),
            filters: vec![Filter {
                field: "host".into(),
                value: "a".into(),
            }],
            bucket: Bucket::Hour1,
            group_by: Some("host".into()),
            gap: GapPolicy::Missing,
            span: TimeSpan::new(DAY, DAY + 24 * H),
        }
    }

    fn chart() -> ChartQuery {
        ChartQuery::new(&schema(), &query()).expect("closed")
    }

    fn at(secs: i64) -> Value {
        Value::NaiveDateTime(NdbDateTime::from_micros(secs * 1_000_000))
    }

    fn result(columns: &[&str], rows: Vec<Vec<Value>>) -> QueryResult {
        QueryResult {
            columns: columns.iter().map(|c| c.to_string()).collect(),
            rows,
            rows_affected: 0,
            command: None,
        }
    }

    #[test]
    fn the_schema_skips_settings_and_the_made_up_id() {
        let s = schema();
        let names: Vec<String> = s.fields().into_iter().map(|f| f.name).collect();
        assert_eq!(names, ["ts", "host", "v", "n", "d", "b", "Host Name"]);
        assert_eq!(
            s.time_fields(),
            [TimeField {
                name: "ts".into(),
                time_key: true
            }]
        );
        assert_eq!(s.names_of(true), ["v", "n", "d"]);
        assert_eq!(
            s.names_of(false),
            ["host"],
            "a name it cannot write is left out"
        );
    }

    #[test]
    fn every_numeric_type_the_server_declares_is_a_number() {
        for t in [
            "FLOAT", "BIGINT", "INT", "REAL", "DECIMAL", "DOUBLE", "INTEGER",
        ] {
            assert_eq!(kind_of(t).0, Kind::Number, "{t}");
        }
        for t in ["TEXT", "VARCHAR", "VARCHAR(12)"] {
            assert_eq!(kind_of(t).0, Kind::Text, "{t}");
        }
        assert_eq!(kind_of("TIMESTAMP TIME_KEY").0, Kind::Time);
        assert_eq!(kind_of("TIMESTAMP").0, Kind::Time);
        assert_eq!(kind_of("BOOL").0, Kind::Other);
    }

    /// The exact text sent: no alias on the aggregate, the row count beside
    /// it, the range and the filter value bound.
    #[test]
    fn the_query_is_the_one_shape_proven_live() {
        let q = chart();
        assert_eq!(
            q.sql(),
            "SELECT time_bucket('1h', ts) AS bucket, host, avg(v), count(*)\nFROM c1\nWHERE ts >= $1\n  AND ts < $2\n  AND host = $3\nGROUP BY bucket, host\nORDER BY bucket, host"
        );
        assert_eq!(
            q.params(),
            [at(DAY), at(DAY + 24 * H), Value::String("a".into())]
        );
        // The preview shows the same statement.
        assert!(query().sql().starts_with(&q.sql()));
    }

    #[test]
    fn a_row_count_is_asked_once() {
        let mut q = query();
        q.measure = Picked::count_rows();
        q.group_by = None;
        q.filters.clear();
        let c = ChartQuery::new(&schema(), &q).expect("closed");
        assert_eq!(
            c.sql(),
            "SELECT time_bucket('1h', ts) AS bucket, count(*)\nFROM c1\nWHERE ts >= $1\n  AND ts < $2\nGROUP BY bucket\nORDER BY bucket"
        );
        assert_eq!(c.params().len(), 2);
    }

    #[test]
    fn every_column_comes_from_the_schema_with_the_kind_it_needs() {
        let cases: [(&str, fn(&mut ExploreQuery)); 9] = [
            ("no column", |q| {
                q.measure = Picked::of(Aggregate::Sum, "nosuch")
            }),
            ("sum of text", |q| {
                q.measure = Picked::of(Aggregate::Sum, "host")
            }),
            ("sum of a bool", |q| {
                q.measure = Picked::of(Aggregate::Max, "b")
            }),
            ("group by a number", |q| q.group_by = Some("v".into())),
            ("filter on a number", |q| q.filters[0].field = "n".into()),
            ("time of text", |q| q.time_field = "host".into()),
            ("a name it cannot write", |q| {
                q.group_by = Some("Host Name".into())
            }),
            ("an empty range", |q| q.span = TimeSpan::new(DAY, DAY)),
            ("a filled gap", |q| q.gap = GapPolicy::Zero),
        ];
        for (why, change) in cases {
            let mut q = query();
            change(&mut q);
            assert!(ChartQuery::new(&schema(), &q).is_err(), "{why}");
        }
        let mut q = query();
        q.measure = Picked::of(Aggregate::Count, "host");
        assert!(ChartQuery::new(&schema(), &q).is_ok(), "count of text");
    }

    #[test]
    fn a_range_past_the_bucket_budget_is_refused_with_the_reason() {
        let mut q = query();
        q.bucket = Bucket::Minute1;
        q.span = TimeSpan::new(DAY, DAY + 2 * 24 * H);
        let e = ChartQuery::new(&schema(), &q).expect_err("2880 buckets");
        assert!(
            matches!(&e, StudioError::Refused { reason } if reason.contains("2000 buckets")),
            "{e:?}"
        );
        q.span = TimeSpan::new(DAY, DAY + 2_000 * 60);
        assert!(ChartQuery::new(&schema(), &q).is_ok(), "exactly the budget");
    }

    #[test]
    fn only_a_timeseries_collection_is_charted() {
        let doc = Schema::from_describe(
            "d",
            &table(&[
                &["id", "TEXT", "false", "true"],
                &["at", "TIMESTAMP", "true", "false"],
                &["__storage", "document_strict", "false", "false"],
            ]),
        )
        .expect("schema");
        let mut q = query();
        q.collection = "d".into();
        q.time_field = "at".into();
        assert!(matches!(
            ChartQuery::new(&doc, &q),
            Err(StudioError::Unsupported { .. })
        ));
    }

    /// The fast-path answer of `live_timeseries_*`'s seed, columns in the
    /// server's alphabetical order.
    #[test]
    fn the_answer_is_read_by_column_name() {
        let r = result(
            &["avg(v)", "bucket", "count(*)", "host"],
            vec![
                vec![
                    Value::Float(15.0),
                    at(DAY),
                    Value::Integer(2),
                    Value::String("a".into()),
                ],
                vec![
                    Value::Null,
                    at(DAY + H),
                    Value::Integer(1),
                    Value::String("b".into()),
                ],
                vec![
                    Value::Float(30.0),
                    at(DAY + 3 * H),
                    Value::Integer(1),
                    Value::Null,
                ],
            ],
        );
        let rows = chart().decode(&r).expect("decodes");
        assert_eq!(
            rows,
            [
                Bucketed {
                    start: DAY,
                    group: Some(Some("a".into())),
                    value: Some(15.0),
                    rows: 2
                },
                Bucketed {
                    start: DAY + H,
                    group: Some(Some("b".into())),
                    value: None,
                    rows: 1
                },
                Bucketed {
                    start: DAY + 3 * H,
                    group: Some(None),
                    value: Some(30.0),
                    rows: 1
                },
            ]
        );
    }

    #[test]
    fn zero_columns_is_a_range_with_no_rows() {
        assert_eq!(chart().decode(&result(&[], Vec::new())).expect("empty"), []);
        assert!(
            chart()
                .decode(&result(&[], vec![vec![Value::Integer(1)]]))
                .is_err()
        );
    }

    /// Each way NodeDB 0.6.2 answers wrong without an error fails the read.
    #[test]
    fn a_silently_wrong_answer_is_an_error() {
        let row = |b: Value| {
            vec![
                Value::Float(1.0),
                b,
                Value::Integer(1),
                Value::String("a".into()),
            ]
        };
        let cases = [
            // The aggregate's column went missing.
            result(
                &["bucket", "count(*)", "host"],
                vec![vec![at(DAY), Value::Integer(1), Value::String("a".into())]],
            ),
            // The generic path: the bucket is `group_0`, as text.
            result(
                &["group_0", "host", "avg(\"v\")", "count(*)"],
                vec![vec![
                    Value::String("2026-06-01T00:00:00.000000Z".into()),
                    Value::String("a".into()),
                    Value::Float(1.0),
                    Value::Integer(1),
                ]],
            ),
            // An interval it did not understand: one NULL bucket.
            result(
                &["avg(v)", "bucket", "count(*)", "host"],
                vec![row(Value::Null)],
            ),
            // `INTERVAL '1 hour'`: everything in 1970.
            result(&["avg(v)", "bucket", "count(*)", "host"], vec![row(at(0))]),
            // A bucket that is not on the bucket grid.
            result(
                &["avg(v)", "bucket", "count(*)", "host"],
                vec![row(at(DAY + 60))],
            ),
            // A bucket as text.
            result(
                &["avg(v)", "bucket", "count(*)", "host"],
                vec![row(Value::String("2026-06-01".into()))],
            ),
            // An extra column.
            result(
                &["avg(v)", "bucket", "count(*)", "host", "extra"],
                vec![{
                    let mut r = row(at(DAY));
                    r.push(Value::Null);
                    r
                }],
            ),
            // The same bucket twice.
            result(
                &["avg(v)", "bucket", "count(*)", "host"],
                vec![row(at(DAY)), row(at(DAY))],
            ),
        ];
        for (i, r) in cases.iter().enumerate() {
            assert!(chart().decode(r).is_err(), "case {i}: {:?}", r.columns);
        }
    }

    #[test]
    fn only_a_plain_lower_case_name_is_written() {
        for ok in ["sales", "studio_probe_t_c1", "v2", "_x"] {
            assert_eq!(bare(ok, "column").ok(), Some(ok));
        }
        for bad in ["Sales", "Host Name", "2x", "a-b", "", "a\"b"] {
            assert!(
                matches!(bare(bad, "column"), Err(StudioError::Unsupported { .. })),
                "{bad}"
            );
        }
    }
}
