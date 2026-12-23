//! `SHOW MATERIALIZED VIEWS` and a view's rows as Studio's models.
//!
//! NodeDB lists a view's name, source, refresh mode, owner and query. A
//! streaming view has no query. The server reports no
//! watermark, lag, dependency list or refresh history: those are `None`.

use std::collections::HashSet;

use nodedb_client::QueryResult;
use nodedb_types::Value;

use crate::models::matviews::{MaterializedView, RefreshPolicy, ViewColumn, ViewRows};
use crate::services::decode::{Table, decode_rows};
use crate::services::error::StudioError;
use crate::services::nodedb::explorer::sql::id_text;
use crate::services::nodedb::jobs::write::listed_id;
use crate::services::nodedb::workbench::render_cell;

/// The policy a `refresh_mode` cell names. The server stores any `WITH
/// (REFRESH = ...)` word uppercased, and `auto` for a view a clone or a
/// cascade made, so a word Studio does not know is kept as it is.
pub(super) fn policy(mode: &str) -> RefreshPolicy {
    match mode {
        "FULL" => RefreshPolicy::Full,
        "INCREMENTAL" => RefreshPolicy::Incremental,
        "STREAMING" => RefreshPolicy::Streaming,
        other => RefreshPolicy::Other(other.to_string()),
    }
}

/// The views of `database`, sorted by name: the server lists them in no
/// fixed order. A view's id names its database.
pub(super) fn views(table: &Table, database: &str) -> Result<Vec<MaterializedView>, StudioError> {
    let mut views = decode_rows(table, &["name", "refresh_mode", "query"], |r| {
        let name = r.field("name")?.to_string();
        let policy = policy(r.field("refresh_mode")?);
        let streaming = policy == RefreshPolicy::Streaming;
        Ok(MaterializedView {
            id: listed_id(database, &name),
            name,
            database: database.to_string(),
            // A streaming view's query is NULL.
            definition: (!streaming)
                .then(|| r.field("query").map(str::to_string))
                .transpose()?,
            policy,
            watermark: None,
            lag_secs: None,
            dependencies: None,
            row_count: None,
        })
    })?;
    views.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(views)
}

/// The owner `SHOW MATERIALIZED VIEWS` names for view `name`.
pub(super) fn owner(table: &Table, name: &str) -> Result<String, StudioError> {
    decode_rows(table, &["name", "owner"], |r| {
        Ok((r.field("name")?.to_string(), r.field("owner")?.to_string()))
    })?
    .into_iter()
    .find_map(|(n, owner)| (n == name).then_some(owner))
    .ok_or_else(|| StudioError::UnknownObject {
        kind: "materialized view",
        id: name.to_string(),
    })
}

/// The user `SHOW SESSION` names.
pub(super) fn user(table: &Table) -> Result<String, StudioError> {
    decode_rows(table, &["username"], |r| {
        Ok(r.field("username")?.to_string())
    })?
    .into_iter()
    .next()
    .ok_or_else(|| StudioError::MalformedRows {
        reason: "SHOW SESSION returned no row".to_string(),
    })
}

/// The count `SELECT count(*) AS n` returns.
pub(super) fn count(result: &QueryResult) -> Result<u64, StudioError> {
    let at = result.columns.iter().position(|c| c == "n");
    match at.and_then(|i| result.rows.first().and_then(|r| r.get(i))) {
        Some(Value::Integer(n)) => u64::try_from(*n).map_err(|_| StudioError::MalformedRows {
            reason: format!("the row count {n} is negative"),
        }),
        other => Err(StudioError::MalformedRows {
            reason: format!(
                "the row count came back as {other:?} under [{}]",
                result.columns.join(", ")
            ),
        }),
    }
}

/// One page of a view's rows, keyed by `id`. A streaming view's rows have no
/// `id`: each is one group, so its whole content is its key. A view without
/// rows has no columns either.
pub(super) fn rows(
    result: &QueryResult,
    streaming: bool,
    total: u64,
    page: usize,
    page_size: usize,
) -> Result<ViewRows, StudioError> {
    let width = result.columns.len();
    if let Some(row) = result.rows.iter().find(|r| r.len() != width) {
        return Err(StudioError::MalformedRows {
            reason: format!("a view row has {} cells under {width} columns", row.len()),
        });
    }
    let id_at = result.columns.iter().position(|c| c == "id");
    let mut seen = HashSet::new();
    let mut rows = Vec::with_capacity(result.rows.len());
    for cells in &result.rows {
        let id = || id_at.and_then(|i| cells.get(i)).and_then(id_text);
        let key = streaming
            .then(|| format!("{cells:?}"))
            .or_else(id)
            .ok_or_else(|| StudioError::MalformedRows {
                reason: "a view row has no id".to_string(),
            })?;
        if !seen.insert(key.clone()) {
            return Err(StudioError::MalformedRows {
                reason: format!("two view rows share the id `{key}`"),
            });
        }
        rows.push((key, cells.iter().map(render_cell).collect()));
    }
    let numeric = |i: usize| {
        let mut values = result.rows.iter().filter_map(|r| r.get(i)).peekable();
        values.peek().is_some()
            && values.all(|v| {
                matches!(
                    v,
                    Value::Integer(_) | Value::Float(_) | Value::Decimal(_) | Value::Null
                )
            })
    };
    let columns = result
        .columns
        .iter()
        .enumerate()
        .map(|(i, name)| ViewColumn {
            name: name.clone(),
            numeric: numeric(i),
        })
        .collect();
    Ok(ViewRows {
        columns,
        rows,
        total,
        page,
        page_size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(rows: &[&[&str]]) -> Table {
        Table {
            columns: ["name", "source", "refresh_mode", "owner", "query"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            rows: rows
                .iter()
                .map(|r| r.iter().map(|s| s.to_string()).collect())
                .collect(),
        }
    }

    /// Every mode the server writes: FULL by default, STREAMING, the
    /// uppercased REFRESH word, and `auto` from a clone or cascade.
    #[test]
    fn every_refresh_mode_is_classified() {
        assert_eq!(policy("FULL"), RefreshPolicy::Full);
        assert_eq!(policy("INCREMENTAL"), RefreshPolicy::Incremental);
        assert_eq!(policy("STREAMING"), RefreshPolicy::Streaming);
        assert_eq!(policy("auto"), RefreshPolicy::Other("auto".into()));
        assert_eq!(policy("BOGUS"), RefreshPolicy::Other("BOGUS".into()));
        assert_eq!(policy("BOGUS").label(), "BOGUS");
    }

    #[test]
    fn a_streaming_view_has_no_definition() {
        let t = table(&[
            &["mv_b", "src", "FULL", "nodedb", "SELECT id, n FROM src"],
            &["mv_a", "cs", "STREAMING", "nodedb", "NULL"],
        ]);
        let v = views(&t, "default").expect("decodes");
        let names: Vec<_> = v.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["mv_a", "mv_b"], "sorted");
        assert_eq!(v[0].definition, None);
        assert_eq!(v[1].definition.as_deref(), Some("SELECT id, n FROM src"));
        assert_eq!(v[1].database, "default");
        assert_eq!(
            (&v[1].watermark, v[1].lag_secs, &v[1].dependencies),
            (&None, None, &None)
        );
    }

    #[test]
    fn a_setting_fallback_is_an_error() {
        let t = Table {
            columns: vec!["setting".into()],
            rows: vec![vec![String::new()]],
        };
        assert!(matches!(
            views(&t, "d"),
            Err(StudioError::UnexpectedColumns { .. })
        ));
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
    fn rows_are_keyed_by_id_and_numbers_are_marked() {
        let r = result(
            &["id", "c", "label"],
            vec![
                vec![
                    Value::String("mv_0".into()),
                    Value::Integer(3),
                    Value::String("x".into()),
                ],
                vec![Value::String("mv_1".into()), Value::Null, Value::Null],
            ],
        );
        let page = rows(&r, false, 12, 1, 2).expect("decodes");
        assert_eq!(page.rows[0].0, "mv_0");
        assert_eq!(page.rows[0].1, ["mv_0", "3", "x"]);
        assert_eq!(page.rows[1].1[1], "\u{2013}", "a missing value");
        let numeric: Vec<_> = page.columns.iter().map(|c| c.numeric).collect();
        assert_eq!(numeric, [false, true, false]);
        assert_eq!((page.total, page.page, page.page_size), (12, 1, 2));
    }

    #[test]
    fn an_empty_view_has_no_columns_and_no_rows() {
        let page = rows(&result(&[], Vec::new()), false, 0, 0, 10).expect("decodes");
        assert!(page.columns.is_empty() && page.rows.is_empty());
    }

    #[test]
    fn a_row_without_a_unique_id_or_of_the_wrong_width_is_an_error() {
        let no_id = result(&["n"], vec![vec![Value::Integer(1)]]);
        let twice = result(
            &["id"],
            vec![
                vec![Value::String("a".into())],
                vec![Value::String("a".into())],
            ],
        );
        let short = result(&["id", "n"], vec![vec![Value::String("a".into())]]);
        for r in [no_id, twice, short] {
            assert!(matches!(
                rows(&r, false, 1, 0, 10),
                Err(StudioError::MalformedRows { .. })
            ));
        }
    }

    /// A group column can be named `id` and still repeat, and a NULL group is
    /// not the text `NULL`.
    #[test]
    fn a_streaming_row_is_keyed_by_its_whole_content() {
        let text = |s: &str| Value::String(s.into());
        let r = result(
            &["id", "k", "finalized"],
            vec![
                vec![text("a"), text("x"), Value::Bool(false)],
                vec![text("a"), Value::Null, Value::Bool(false)],
                vec![text("a"), text("NULL"), Value::Bool(false)],
            ],
        );
        let page = rows(&r, true, 3, 0, 10).expect("decodes");
        assert_eq!(page.rows.len(), 3);
        assert_eq!(page.rows[0].1[..2], ["a", "x"]);
        assert!(rows(&r, false, 3, 0, 10).is_err(), "`id` repeats");
    }

    #[test]
    fn a_count_is_a_whole_number_under_n() {
        assert_eq!(
            count(&result(&["n"], vec![vec![Value::Integer(3)]])).ok(),
            Some(3)
        );
        for bad in [
            result(&["count(*)"], vec![vec![Value::Integer(3)]]),
            result(&["n"], vec![vec![Value::String("3".into())]]),
            result(&["n"], vec![vec![Value::Integer(-1)]]),
            result(&["n"], Vec::new()),
        ] {
            assert!(count(&bad).is_err());
        }
    }
}
