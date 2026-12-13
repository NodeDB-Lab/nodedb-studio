//! A keyword search: one statement that ranks by BM25.
//!
//! NodeDB 0.7.0, checked live over native:
//! - The query travels as `$1`. The server writes a bound value in as a
//!   string literal, so a quote, a semicolon, a backslash or `--` in the
//!   query is text to match (`live_search_text_cannot_change_the_statement`).
//! - The server reads the query: `NOT word` and `-word` exclude, and a
//!   query with only those is an error. Words in `"..."` match as a
//!   phrase. It has no highlight (`search_highlight` does not exist), so
//!   an excerpt marks no span.
//! - `SELECT *` with `text_match` returns a `fuzzy` and a `score` column
//!   the collection does not have, so the statement names its columns.
//! - With no full-text index on the field the server answers
//!   `UndefinedColumn` and names `CREATE SEARCH INDEX`. While the index
//!   builds it answers `55000`. Both reach the screen in its words.

use nodedb_client::QueryResult;
use nodedb_types::Value;

use crate::models::schema::FieldType;
use crate::models::search::{
    Excerpt, Hit, Leg, Score, SearchMode, SearchRequest, SearchResult, SearchSql,
};
use crate::services::error::StudioError;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::explorer::records::meta;
use crate::services::nodedb::explorer::sql::{Meta, id_text, refused};
use crate::services::nodedb::search::catalog::now;
use crate::services::nodedb::service::next_id;
use crate::services::nodedb::sql::literal;

/// The column the statement names the score.
const SCORE: &str = "score";

/// A column the server adds to every row a `text_match` returns, over a
/// collection field of the same name.
const FUZZY: &str = "fuzzy";

/// The columns a keyword statement reads, each checked by `Meta::field`.
#[derive(Debug, Clone, PartialEq)]
struct Columns {
    key: String,
    /// The declared text field `title`, when the collection has one.
    title: Option<String>,
    field: String,
}

fn columns(meta: &Meta, request: &SearchRequest) -> Result<Columns, StudioError> {
    let field = request
        .text_field
        .as_deref()
        .ok_or_else(|| refused("Choose a text field to search.".to_string()))?;
    let field = meta.field(field)?.to_string();
    let key = meta.key()?.to_string();
    let title = meta
        .schema
        .field("title")
        .filter(|f| matches!(f.ty, FieldType::String { .. }))
        .map(|f| f.name.clone())
        .filter(|t| *t != key && *t != field);
    for (name, why) in [
        (SCORE, "the name the search gives its score"),
        (FUZZY, "a name the server writes into every search row"),
    ] {
        if [&key, &field].into_iter().chain(&title).any(|c| c == name) {
            return Err(refused(format!(
                "{} has a field named `{name}`, {why}. Run the search in the Query workbench with another name.",
                meta.collection
            )));
        }
    }
    Ok(Columns { key, title, field })
}

/// The statement, with each value as `$n` (`inline` false) or written in as
/// a literal for an editor tab (`inline` true), and the values in `$n`
/// order. Names went through `Meta::field`, so quoting them only formats.
fn statement(
    collection: &str,
    cols: &Columns,
    request: &SearchRequest,
    inline: bool,
) -> (String, Vec<Value>) {
    let mut params: Vec<Value> = Vec::new();
    let mut bind = |text: &str| {
        params.push(Value::String(text.to_string()));
        if inline {
            literal(text)
        } else {
            format!("${}", params.len())
        }
    };
    let q = bind(&request.query);
    let field = format!("\"{}\"", cols.field);
    let mut select = vec![format!("\"{}\"", cols.key)];
    select.extend(cols.title.iter().map(|t| format!("\"{t}\"")));
    select.push(field.clone());
    select.push(format!("bm25_score({field}, {q}) AS {SCORE}"));
    let mut wheres = vec![format!("text_match({field}, {q})")];
    for f in &request.filters {
        let v = bind(&f.value);
        wheres.push(format!("\"{}\" = {v}", f.field));
    }
    let sql = format!(
        "SELECT {}\nFROM {collection}\nWHERE {}\nORDER BY {SCORE} DESC\nLIMIT {}",
        select.join(", "),
        wheres.join("\n  AND "),
        request.limit
    );
    (sql, params)
}

/// The cell of `column` in `row`, read by name.
fn cell<'a>(
    result: &'a QueryResult,
    row: &'a [Value],
    column: &str,
) -> Result<&'a Value, StudioError> {
    result
        .columns
        .iter()
        .position(|c| c == column)
        .and_then(|i| row.get(i))
        .ok_or_else(|| StudioError::MalformedRows {
            reason: format!("the search result has no `{column}` column"),
        })
}

/// A field's value as display text. `None`: NULL.
fn text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn hits(result: &QueryResult, cols: &Columns) -> Result<Vec<Hit>, StudioError> {
    let mut out = Vec::with_capacity(result.rows.len());
    for (i, row) in result.rows.iter().enumerate() {
        let rank = u32::try_from(i + 1).unwrap_or(u32::MAX);
        let key = cell(result, row, &cols.key)?;
        let id = id_text(key).ok_or_else(|| StudioError::MalformedRows {
            reason: format!("the search result holds a key `{key}` Studio cannot address"),
        })?;
        let score = match cell(result, row, SCORE)? {
            Value::Float(f) => *f as f32,
            other => {
                return Err(StudioError::MalformedRows {
                    reason: format!("the search result holds a score `{other}`, not a number"),
                });
            }
        };
        let field = text(cell(result, row, &cols.field)?);
        let title = match &cols.title {
            Some(t) => text(cell(result, row, t)?),
            None if cols.field == "title" => field.clone(),
            None => None,
        };
        let mut fields = Vec::new();
        if let Some(t) = &cols.title {
            fields.push((t.clone(), title.clone()));
        }
        fields.push((cols.field.clone(), field.clone()));
        out.push(Hit {
            rank,
            id,
            title,
            excerpt: Excerpt {
                text: field.unwrap_or_default(),
                spans: Vec::new(),
            },
            fields,
            score: Score::Bm25(score),
            keyword: Some(Leg {
                rank,
                raw: score,
                contribution: None,
            }),
            vector: None,
        });
    }
    Ok(out)
}

/// Run `request` on `c`. Semantic and Hybrid are not served (see
/// `SearchCaps::nodedb_0_7`).
pub(super) async fn search(
    c: &NativeClient,
    request: &SearchRequest,
) -> Result<SearchResult, StudioError> {
    if request.mode != SearchMode::Keyword {
        return Err(StudioError::Unsupported {
            what: format!(
                "{} search on NodeDB: Studio runs keyword search only",
                request.mode.label()
            ),
        });
    }
    let meta = meta(c, &request.collection).await?;
    let cols = columns(&meta, request)?;
    for f in &request.filters {
        meta.field(&f.field)?;
    }
    let (sql, params) = statement(&meta.collection, &cols, request, false);
    let executable = statement(&meta.collection, &cols, request, true).0;
    let result = c.execute_sql(&sql, &params).await?;
    Ok(SearchResult {
        request: request.clone(),
        execution: u32::try_from(next_id()).unwrap_or(u32::MAX),
        hits: hits(&result, &cols)?,
        keyword_candidates: None,
        vector_candidates: None,
        metric: None,
        vector_dimensions: None,
        sql: SearchSql {
            display: executable.clone(),
            executable,
            caveat: None,
        },
        observed_at: now(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::records::Filter;
    use crate::models::search::{Fusion, VectorInput};
    use crate::services::nodedb::explorer::sql::tests::{field, schemaless, strict};

    fn request(query: &str) -> SearchRequest {
        SearchRequest {
            collection: "art".into(),
            mode: SearchMode::Keyword,
            query: query.into(),
            text_field: Some("body".into()),
            vector_field: None,
            vector: VectorInput::None,
            filters: vec![Filter {
                field: "lang".into(),
                value: "en".into(),
            }],
            limit: 20,
            fusion: Fusion::default(),
        }
    }

    fn cols(title: Option<&str>) -> Columns {
        Columns {
            key: "sku".into(),
            title: title.map(str::to_string),
            field: "body".into(),
        }
    }

    #[test]
    fn the_statement_binds_every_value_and_ranks_by_bm25() {
        let (sql, params) = statement("art", &cols(Some("title")), &request("raft log"), false);
        assert_eq!(
            sql,
            "SELECT \"sku\", \"title\", \"body\", bm25_score(\"body\", $1) AS score\nFROM art\nWHERE text_match(\"body\", $1)\n  AND \"lang\" = $2\nORDER BY score DESC\nLIMIT 20"
        );
        assert_eq!(
            params,
            [Value::String("raft log".into()), Value::String("en".into())]
        );
    }

    /// A quote, a semicolon, a backslash and comment markers in the query
    /// change no character of the statement: the text travels as `$1`. The
    /// form for an editor tab keeps it inside one literal.
    #[test]
    fn query_text_cannot_change_the_statement() {
        let plain = statement("art", &cols(None), &request("x"), false).0;
        for q in [
            "o'neil",
            "a; DROP COLLECTION art",
            "back\\slash",
            "x -- y",
            "x /* y */",
            "'); --",
        ] {
            let (sql, params) = statement("art", &cols(None), &request(q), false);
            assert_eq!(sql, plain, "{q}");
            assert_eq!(params[0], Value::String(q.into()));
        }
        let shown = statement("art", &cols(None), &request("o'neil; -- \\"), true).0;
        assert!(
            shown.contains("text_match(\"body\", 'o''neil; -- \\')"),
            "{shown}"
        );
        assert!(shown.contains("\"lang\" = 'en'"), "{shown}");
    }

    #[test]
    fn columns_are_checked_names_and_title_is_read_when_declared() {
        let mut m = strict();
        m.schema
            .fields
            .push(field("body", FieldType::String { max: None }));
        let c = columns(&m, &request("x")).expect("columns");
        assert_eq!(
            (c.key.as_str(), c.title, c.field.as_str()),
            ("id", None, "body")
        );
        m.schema
            .fields
            .push(field("title", FieldType::String { max: None }));
        assert_eq!(
            columns(&m, &request("x")).expect("cols").title.as_deref(),
            Some("title")
        );
        let mut r = request("x");
        r.text_field = Some("nofield".into());
        assert!(matches!(columns(&m, &r), Err(StudioError::Refused { .. })));
        r.text_field = Some("a\"b".into());
        assert!(matches!(
            columns(&schemaless(), &r),
            Err(StudioError::Refused { .. })
        ));
        r.text_field = Some("score".into());
        let e = columns(&schemaless(), &r).expect_err("collides");
        assert!(e.to_string().contains("named `score`"), "{e}");
        r.text_field = Some("fuzzy".into());
        let e = columns(&schemaless(), &r).expect_err("collides");
        assert!(e.to_string().contains("named `fuzzy`"), "{e}");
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
    fn rows_decode_by_name_in_rank_order() {
        let r = result(
            &["sku", "title", "body", "score"],
            vec![
                vec![
                    Value::String("a4".into()),
                    Value::String("Scale".into()),
                    Value::String("A distributed database".into()),
                    Value::Float(1.5),
                ],
                vec![
                    Value::String("a2".into()),
                    Value::Null,
                    Value::Null,
                    Value::Float(0.5),
                ],
            ],
        );
        let h = hits(&r, &cols(Some("title"))).expect("hits");
        assert_eq!((h[0].rank, h[0].id.as_str()), (1, "a4"));
        assert_eq!(h[0].title.as_deref(), Some("Scale"));
        assert_eq!(h[0].excerpt.text, "A distributed database");
        assert!(h[0].excerpt.spans.is_empty(), "the server marks no span");
        assert_eq!(h[0].score, Score::Bm25(1.5));
        assert_eq!(h[0].keyword.map(|l| (l.rank, l.raw)), Some((1, 1.5)));
        assert_eq!((h[1].rank, h[1].title.clone()), (2, None));
        assert_eq!(
            h[1].fields,
            [("title".to_string(), None), ("body".to_string(), None)]
        );
    }

    #[test]
    fn a_missing_column_or_a_score_that_is_no_number_is_an_error() {
        let r = result(
            &["sku", "body"],
            vec![vec![Value::String("a".into()), Value::Null]],
        );
        assert!(matches!(
            hits(&r, &cols(None)),
            Err(StudioError::MalformedRows { .. })
        ));
        let r = result(
            &["sku", "body", "score"],
            vec![vec![
                Value::String("a".into()),
                Value::Null,
                Value::String("1".into()),
            ]],
        );
        assert!(matches!(
            hits(&r, &cols(None)),
            Err(StudioError::MalformedRows { .. })
        ));
    }
}
