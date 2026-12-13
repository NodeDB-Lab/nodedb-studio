//! A nearest-neighbour search: one statement that ranks by
//! `vector_distance`, and the record reads around it.
//!
//! NodeDB 0.7.0, checked live over native:
//! - The query vector travels as `$1`, an array of floats the server
//!   writes in as `ARRAY[...]`. Studio parsed and checked every number
//!   itself, so text typed in the vector box never reaches the statement.
//! - `vector_distance(f, q)` ranks by a listed index's metric: `1 - cos`
//!   for cosine, the squared distance for L2, the negative inner product
//!   for inner product. Without one it ranks by squared L2.
//! - A filter value travels as `$n` text, which the server reads as the
//!   column's type (`n = '5'` matches 5). Filters and the source
//!   exclusion sit in the same `SELECT` as the `LIMIT`, so they apply
//!   before the top-k cut.
//! - An index leaves a record with no vector in the field out of the
//!   result. A scan without one ranks it last with a NULL distance: Studio
//!   leaves that row out too. When every row has a NULL distance (a field
//!   no record holds), Studio says so, never shows an empty list.
//! - A query of another length is the server's error
//!   `vector dimension mismatch: expected 3, got 2`.

use std::collections::HashMap;

use nodedb_client::QueryResult;
use nodedb_types::Value;

use crate::models::vector::{Neighbor, NeighborRequest, NeighborResult, QuerySource, VectorRecord};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::explorer::records::meta;
use crate::services::nodedb::explorer::sql::{Binder, Meta, Statement, id_text, refused};

/// The column the statement names the distance.
const DISTANCE: &str = "distance";

fn malformed(reason: String) -> StudioError {
    StudioError::MalformedRows { reason }
}

/// The vector `value` holds: a vector, or an array of numbers (floats,
/// integers or decimals, as the server reads them). `None` for a value
/// that is no vector.
fn floats(value: &Value) -> Option<Vec<f32>> {
    match value {
        Value::Vector(v) => Some(v.to_vec()),
        Value::Array(items) => items
            .iter()
            .map(|x| match x {
                Value::Float(f) => Some(*f as f32),
                Value::Integer(n) => Some(*n as f32),
                Value::Decimal(d) => d.to_string().parse().ok(),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// A field's value as display text. `None`: it holds no value.
fn text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// The nearest-neighbour statement of `request` from `query`. Names went
/// through `Meta::field`, so quoting them only formats.
fn statement(
    meta: &Meta,
    request: &NeighborRequest,
    query: &[f32],
) -> Result<Statement, StudioError> {
    let key = meta.key()?;
    let field = meta.field(&request.field)?;
    if key == DISTANCE {
        return Err(refused(format!(
            "{}'s key is named `{DISTANCE}`, the name the search gives its distance. Run the search in the Query workbench with another name.",
            meta.collection
        )));
    }
    // The one guard every source passes: a pasted vector and a stored one.
    if query.is_empty() || !query.iter().all(|v| v.is_finite()) {
        return Err(refused(
            "The query vector needs at least one value, and every value must be a finite number."
                .to_string(),
        ));
    }
    let mut b = Binder::default();
    let q = b.push(Value::Array(
        query.iter().map(|v| Value::Float(f64::from(*v))).collect(),
    ));
    let mut wheres: Vec<String> = Vec::new();
    if request.exclude_source
        && let QuerySource::Record(id) = &request.source
    {
        let v = b.push(meta.id_value(id)?);
        wheres.push(format!("\"{key}\" <> {v}"));
    }
    for f in &request.filters {
        let name = meta.field(&f.field)?;
        let v = b.push(Value::String(f.value.clone()));
        wheres.push(format!("\"{name}\" = {v}"));
    }
    let filter = if wheres.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", wheres.join(" AND "))
    };
    let tuning = request
        .ef_search
        .map(|e| format!(", ef_search => {e}"))
        .unwrap_or_default();
    Ok(Statement {
        sql: format!(
            "SELECT \"{key}\", vector_distance(\"{field}\", {q}) AS {DISTANCE} FROM {}{filter} \
             ORDER BY vector_distance(\"{field}\", {q}{tuning}) LIMIT {}",
            meta.collection, request.top_k
        ),
        params: b.params,
    })
}

/// The ranked rows of `result`, read by column name. A row with a NULL
/// distance holds no vector in `field` and is left out.
fn neighbors(result: &QueryResult, key: &str, field: &str) -> Result<Vec<Neighbor>, StudioError> {
    let col = |name: &str| {
        result
            .columns
            .iter()
            .position(|c| c == name)
            .ok_or_else(|| malformed(format!("the search result has no `{name}` column")))
    };
    let (k, d) = (col(key)?, col(DISTANCE)?);
    let mut out = Vec::with_capacity(result.rows.len());
    for row in &result.rows {
        let id = row.get(k).and_then(id_text).ok_or_else(|| {
            malformed("the search result holds a row without a key Studio can address".into())
        })?;
        let distance = match row.get(d) {
            Some(Value::Float(f)) => *f as f32,
            Some(Value::Null) => continue,
            other => {
                return Err(malformed(format!(
                    "the search result gives {id} the distance {other:?}, not a number"
                )));
            }
        };
        out.push(Neighbor {
            rank: u32::try_from(out.len() + 1).unwrap_or(u32::MAX),
            id,
            distance,
            title: None,
            excerpt: None,
        });
    }
    if out.is_empty() && !result.rows.is_empty() {
        return Err(refused(format!(
            "No record the search reached holds a vector in {field}."
        )));
    }
    Ok(out)
}

/// The fields of record `id` of `meta`, and the vector it holds in `field`.
async fn stored_vector(
    c: &NativeClient,
    meta: &Meta,
    field: &str,
    id: &str,
) -> Result<(HashMap<String, Value>, Vec<f32>), StudioError> {
    let record = NodeDbConnectionService::stored(c, meta, id).await?;
    let no_vector = || {
        refused(format!(
            "Record {id} holds no vector in {field}. Pick a record that has one."
        ))
    };
    let Value::Object(map) = record.value else {
        return Err(no_vector());
    };
    let vector = map.get(field).and_then(floats).ok_or_else(no_vector)?;
    Ok((map, vector))
}

/// Record `id` with its vector in `field`. Its other fields are listed by
/// name.
pub(super) async fn record(
    c: &NativeClient,
    collection: &str,
    field: &str,
    id: &str,
) -> Result<VectorRecord, StudioError> {
    let meta = meta(c, collection).await?;
    let field = meta.field(field)?;
    let (map, vector) = stored_vector(c, &meta, field, id).await?;
    let key = meta.key()?;
    let mut fields: Vec<(String, Option<String>)> = map
        .iter()
        .filter(|(name, _)| name.as_str() != field && name.as_str() != key)
        .map(|(name, v)| (name.clone(), text(v)))
        .collect();
    fields.sort();
    Ok(VectorRecord {
        collection: meta.collection.clone(),
        id: id.to_string(),
        fields,
        model: None,
        embedded_at: None,
        vector,
    })
}

/// Run `request` on `c`. A record source reads the record's vector first,
/// on the same client.
pub(super) async fn search(
    c: &NativeClient,
    request: &NeighborRequest,
) -> Result<NeighborResult, StudioError> {
    let meta = meta(c, &request.collection).await?;
    let field = meta.field(&request.field)?;
    let query = match &request.source {
        QuerySource::Vector(v) => v.clone(),
        QuerySource::Record(id) => stored_vector(c, &meta, field, id).await?.1,
    };
    let st = statement(&meta, request, &query)?;
    let result = c.execute_sql(&st.sql, &st.params).await?;
    Ok(NeighborResult {
        request: request.clone(),
        neighbors: neighbors(&result, meta.key()?, field)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::records::Filter;
    use crate::models::schema::FieldType;
    use crate::models::vector::{SearchForm, SourceKind, VectorTarget};
    use crate::services::nodedb::explorer::sql::tests::{field, schemaless, strict};

    fn request(source: QuerySource) -> NeighborRequest {
        NeighborRequest {
            collection: "c".into(),
            field: "emb".into(),
            source,
            top_k: 5,
            exclude_source: true,
            filters: Vec::new(),
            ef_search: None,
        }
    }

    /// A strict collection keyed by `id`, with a vector and a text field.
    fn meta() -> Meta {
        let mut m = strict();
        m.schema.fields = vec![
            field("id", FieldType::String { max: None }),
            field("emb", FieldType::Vector { dimensions: 3 }),
            field("lang", FieldType::String { max: None }),
        ];
        m
    }

    #[test]
    fn the_statement_binds_every_value() {
        let mut r = request(QuerySource::Record("r1".into()));
        r.filters = vec![Filter {
            field: "lang".into(),
            value: "en".into(),
        }];
        r.ef_search = Some(64);
        let st = statement(&meta(), &r, &[1.0, 0.5, -2.0]).expect("statement");
        assert_eq!(
            st.sql,
            "SELECT \"id\", vector_distance(\"emb\", $1) AS distance FROM c \
             WHERE \"id\" <> $2 AND \"lang\" = $3 \
             ORDER BY vector_distance(\"emb\", $1, ef_search => 64) LIMIT 5"
        );
        assert_eq!(
            st.params,
            [
                Value::Array(vec![
                    Value::Float(1.0),
                    Value::Float(0.5),
                    Value::Float(-2.0)
                ]),
                Value::String("r1".into()),
                Value::String("en".into()),
            ]
        );
    }

    #[test]
    fn a_pasted_vector_never_excludes_and_needs_no_where() {
        let st = statement(&meta(), &request(QuerySource::Vector(vec![1.0])), &[1.0])
            .expect("statement");
        assert!(!st.sql.contains("WHERE"), "{}", st.sql);
        assert_eq!(st.params.len(), 1);
    }

    /// Whatever is typed in the vector box, the statement is the same
    /// text: the box reaches the server only as parsed numbers in `$1`.
    #[test]
    fn text_typed_in_the_vector_box_cannot_change_the_statement() {
        let target = VectorTarget {
            collection: "c".into(),
            field: "emb".into(),
            index: None,
            id_field: "id".into(),
            dimensions: Some(3),
            metric: None,
            model: None,
            population: None,
            filter_fields: Vec::new(),
            color_fields: Vec::new(),
        };
        let form = |text: &str| SearchForm {
            source: SourceKind::Vector,
            vector_text: text.into(),
            ..SearchForm::default()
        };
        for hostile in [
            "1, 2]); DROP COLLECTION c; --",
            "1, 2, 3) OR 1=1 --",
            "'1', '2', '3'",
            "1, 2, NaN",
            "1, 2, inf",
            "1e40, 0, 0",
            "$2, $3, $4",
        ] {
            assert!(form(hostile).check(&target).is_err(), "{hostile}");
        }
        let plain = statement(
            &meta(),
            &request(QuerySource::Vector(vec![])),
            &[0.1, 0.2, 0.3],
        )
        .expect("statement");
        let other = statement(
            &meta(),
            &request(QuerySource::Vector(vec![])),
            &[9.0, -1e30, 0.0],
        )
        .expect("statement");
        assert_eq!(plain.sql, other.sql);
        // A non-finite number never reaches a statement, whatever its source.
        for bad in [vec![], vec![f32::NAN], vec![1.0, f32::INFINITY]] {
            let e = statement(&meta(), &request(QuerySource::Vector(vec![])), &bad)
                .expect_err("refused");
            assert!(matches!(e, StudioError::Refused { .. }));
        }
    }

    #[test]
    fn names_are_checked_before_they_reach_the_text() {
        let mut r = request(QuerySource::Vector(vec![1.0]));
        r.field = "title".into();
        assert!(statement(&meta(), &r, &[1.0]).is_err(), "undeclared field");
        let mut r = request(QuerySource::Vector(vec![1.0]));
        r.filters = vec![Filter {
            field: "x\" OR 1=1 --".into(),
            value: "v".into(),
        }];
        assert!(
            statement(&schemaless(), &r, &[1.0]).is_err(),
            "a quote in a name"
        );
        let mut m = meta();
        m.schema.id_field = Some(DISTANCE.into());
        m.schema.fields[0] = field(DISTANCE, FieldType::String { max: None });
        assert!(statement(&m, &request(QuerySource::Vector(vec![1.0])), &[1.0]).is_err());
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
    fn rows_rank_in_server_order_and_read_by_name() {
        let r = result(
            &[DISTANCE, "id"],
            vec![
                vec![Value::Float(0.0), Value::String("a".into())],
                vec![Value::Float(0.25), Value::Integer(7)],
            ],
        );
        let n = neighbors(&r, "id", "emb").expect("rows");
        assert_eq!(
            n.iter()
                .map(|x| (x.rank, x.id.as_str(), x.distance))
                .collect::<Vec<_>>(),
            [(1, "a", 0.0), (2, "7", 0.25)]
        );
        assert!(n.iter().all(|x| x.title.is_none() && x.excerpt.is_none()));
    }

    /// A columnar scan ranks a record without a vector last, with a NULL
    /// distance. An index leaves such a record out, so Studio does too.
    #[test]
    fn a_row_without_a_vector_is_left_out() {
        let r = result(
            &["id", DISTANCE],
            vec![
                vec![Value::String("a".into()), Value::Float(0.5)],
                vec![Value::String("b".into()), Value::Null],
            ],
        );
        let n = neighbors(&r, "id", "emb").expect("rows");
        assert_eq!(
            n.iter()
                .map(|x| (x.rank, x.id.as_str()))
                .collect::<Vec<_>>(),
            [(1, "a")]
        );
    }

    /// A field no record holds gives every row a NULL distance: an error
    /// that says so, never an empty list.
    #[test]
    fn rows_that_all_lack_a_vector_are_an_error_never_an_empty_list() {
        let r = result(
            &["id", DISTANCE],
            vec![vec![Value::String("a".into()), Value::Null]],
        );
        let e = neighbors(&r, "id", "emb").expect_err("no vector");
        assert!(matches!(e, StudioError::Refused { .. }), "{e:?}");
        assert!(e.to_string().contains("holds a vector in emb"), "{e}");
        let text = result(
            &["id", DISTANCE],
            vec![vec![Value::String("a".into()), Value::String("0.5".into())]],
        );
        assert!(
            neighbors(&text, "id", "emb").is_err(),
            "text is no distance"
        );
        assert!(neighbors(&result(&["id"], Vec::new()), "id", "emb").is_err());
        let none = neighbors(&result(&["id", DISTANCE], Vec::new()), "id", "emb");
        assert!(none.expect("no rows").is_empty());
    }

    #[test]
    fn a_stored_vector_reads_from_floats_or_a_vector() {
        assert_eq!(
            floats(&Value::Array(vec![Value::Float(0.5), Value::Integer(1)])),
            Some(vec![0.5, 1.0])
        );
        assert_eq!(floats(&Value::Vector(vec![1.0].into())), Some(vec![1.0]));
        // `ARRAY[CAST(0.5 AS DECIMAL), ...]` stores decimals, which the
        // server ranks: the record holds a vector.
        let dec = |t: &str| Value::Decimal(t.parse().expect("a decimal"));
        assert_eq!(
            floats(&Value::Array(vec![dec("0.5"), dec("0"), Value::Float(1.0)])),
            Some(vec![0.5, 0.0, 1.0])
        );
        assert_eq!(floats(&Value::Array(vec![Value::String("x".into())])), None);
        assert_eq!(floats(&Value::Null), None);
    }
}
