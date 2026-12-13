//! Search against a live NodeDB 0.7.0 server over native. Each test seeds
//! its own `studio_probe_s_*` objects and passes on a second run.

use crate::models::records::Filter;
use crate::models::search::{Fusion, Score, SearchMode, SearchRequest, SearchResult, VectorInput};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::service::live;
use crate::services::search_data::SearchData;

const ART: &str = "studio_probe_s_art";
const LOOSE: &str = "studio_probe_s_loose";
const COLS: &str = "studio_probe_s_col";

async fn run(svc: &NodeDbConnectionService, sql: &str) {
    svc.client(None)
        .expect("a session")
        .query(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// A strict and a schemaless collection with a full-text index on `body`,
/// and a columnar one with none.
async fn seed(svc: &NodeDbConnectionService) {
    for sql in [
        format!("DROP INDEX IF EXISTS {ART}_body"),
        format!("DROP INDEX IF EXISTS {LOOSE}_body"),
        format!("DROP INDEX IF EXISTS fts_{COLS}"),
        format!("DROP INDEX IF EXISTS fts_{LOOSE}"),
        format!("DROP COLLECTION IF EXISTS {ART} PURGE"),
        format!("DROP COLLECTION IF EXISTS {LOOSE} PURGE"),
        format!("DROP COLLECTION IF EXISTS {COLS} PURGE"),
        format!(
            "CREATE COLLECTION {ART} (sku TEXT PRIMARY KEY, title TEXT, body TEXT, lang TEXT, views INT) WITH (engine='document_strict')"
        ),
        format!(
            "INSERT INTO {ART} (sku, title, body, lang, views) VALUES \
             ('a1', 'Raft', 'Raft consensus keeps a distributed log', 'en', 10), \
             ('a2', 'Storage', 'A database stores rows on disk', 'en', 3), \
             ('a3', 'Pasta', 'Boil water and add pasta', 'en', 5), \
             ('a4', 'Scale', 'A distributed database scales across many databases', 'fr', 8), \
             ('a5', 'Quote', 'o''neil; -- \\ said x', 'en', 1)"
        ),
        format!("CREATE FULLTEXT INDEX {ART}_body ON {ART} (body)"),
        format!("CREATE COLLECTION {LOOSE}"),
        format!(
            "INSERT INTO {LOOSE} (id, title, body) VALUES ('s1', 'Hello', 'distributed database here'), ('s2', 'Bye', 'cooking pasta')"
        ),
        format!("INSERT INTO {LOOSE} (id, title, body, n) VALUES ('s3', 'Count', 'no match', 7)"),
        format!("CREATE FULLTEXT INDEX {LOOSE}_body ON {LOOSE} (body)"),
        format!(
            "CREATE COLLECTION {COLS} (id TEXT PRIMARY KEY, body TEXT, n INT) WITH (engine='columnar')"
        ),
        format!("INSERT INTO {COLS} (id, body, n) VALUES ('c1', 'distributed database', 1)"),
    ] {
        run(svc, &sql).await;
    }
}

fn request(collection: &str, query: &str) -> SearchRequest {
    SearchRequest {
        collection: collection.into(),
        mode: SearchMode::Keyword,
        query: query.into(),
        text_field: Some("body".into()),
        vector_field: None,
        vector: VectorInput::None,
        filters: Vec::new(),
        limit: 10,
        fusion: Fusion::default(),
    }
}

fn ids(r: &SearchResult) -> Vec<&str> {
    r.hits.iter().map(|h| h.id.as_str()).collect()
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_search_setup_lists_collections_with_and_without_an_index() {
    let svc = live().await;
    seed(&svc).await;
    let setup = svc.search_setup().await.expect("setup");
    let art = setup.collection(ART).expect("strict listed");
    let text = art.text.as_ref().expect("an index");
    assert_eq!(
        (text.index.as_str(), text.fields.as_slice()),
        (&*format!("{ART}_body"), &["body".to_string()][..])
    );
    assert_eq!((text.analyzer.clone(), text.binding_revision), (None, None));
    assert_eq!(art.id_field, "sku");
    assert_eq!(art.text_columns, ["title", "body", "lang"]);
    let loose = setup.collection(LOOSE).expect("schemaless listed");
    assert!(loose.text.is_some());
    assert!(loose.text_columns.is_empty(), "declares no field");
    let cols = setup.collection(COLS).expect("columnar listed");
    assert_eq!(cols.text, None, "needs an index");
    assert_eq!(cols.text_columns, ["body"]);
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_search_indexes_lists_full_text_indexes() {
    let svc = live().await;
    seed(&svc).await;
    let o = svc.search_indexes(ART).await.expect("indexes");
    let names: Vec<&str> = o.indexes.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, [format!("{ART}_body")]);
    assert_eq!(o.indexes[0].fields, ["body"]);
    assert!(
        svc.search_indexes(COLS)
            .await
            .expect("none")
            .indexes
            .is_empty()
    );
    let missing = svc.search_indexes("studio_probe_s_missing").await;
    assert!(
        missing.is_err(),
        "a missing collection is an error: {missing:?}"
    );
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_search_keyword_ranks_by_bm25() {
    let svc = live().await;
    seed(&svc).await;
    let r = svc
        .search_run(&request(ART, "distributed database"))
        .await
        .expect("search");
    assert_eq!(ids(&r), ["a4", "a2", "a1"]);
    let scores: Vec<f32> = r
        .hits
        .iter()
        .map(|h| match h.score {
            Score::Bm25(s) => s,
            Score::Distance(_) | Score::Fused(_) => f32::NAN,
        })
        .collect();
    assert!(scores.windows(2).all(|w| w[0] >= w[1]), "{scores:?}");
    assert_eq!(r.hits[0].title.as_deref(), Some("Scale"));
    assert_eq!(
        r.hits[0].excerpt.text,
        "A distributed database scales across many databases"
    );
    assert!(
        r.sql.executable.contains("'distributed database'"),
        "{}",
        r.sql.executable
    );
    // A filter on a text and on a number field.
    let mut f = request(ART, "distributed database");
    f.filters = vec![Filter {
        field: "lang".into(),
        value: "en".into(),
    }];
    assert_eq!(
        ids(&svc.search_run(&f).await.expect("text filter")),
        ["a2", "a1"]
    );
    f.filters = vec![Filter {
        field: "views".into(),
        value: "8".into(),
    }];
    assert_eq!(
        ids(&svc.search_run(&f).await.expect("number filter")),
        ["a4"]
    );
    // The server's own operators: `-word` excludes.
    let r = svc
        .search_run(&request(ART, "database -scales"))
        .await
        .expect("exclude");
    assert_eq!(ids(&r), ["a2"]);
    // Words in double quotes match as a phrase.
    let r = svc
        .search_run(&request(ART, "\"distributed database\""))
        .await
        .expect("phrase");
    assert_eq!(ids(&r), ["a4"]);
    let mut limited = request(ART, "distributed database");
    limited.limit = 1;
    assert_eq!(ids(&svc.search_run(&limited).await.expect("limit")), ["a4"]);
    let r = svc
        .search_run(&request(LOOSE, "database"))
        .await
        .expect("schemaless");
    assert_eq!(ids(&r), ["s1"]);
    assert_eq!(r.hits[0].title, None, "a schemaless title is not declared");
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_search_without_an_index_is_an_error_never_no_rows() {
    let svc = live().await;
    seed(&svc).await;
    let e = svc
        .search_run(&request(COLS, "database"))
        .await
        .expect_err("no index");
    assert!(e.to_string().contains("has no full-text index"), "{e}");
    let mut other = request(ART, "raft");
    other.text_field = Some("title".into());
    let e = svc.search_run(&other).await.expect_err("no index on title");
    assert!(e.to_string().contains("has no full-text index"), "{e}");
    other.text_field = Some("nofield".into());
    let e = svc.search_run(&other).await.expect_err("no such field");
    assert!(matches!(e, StudioError::Refused { .. }), "{e}");
    let e = svc
        .search_run(&request(ART, "NOT database"))
        .await
        .expect_err("not only");
    assert!(e.to_string().contains("positive term"), "{e}");
}

/// The query reaches the server as `$1`: quotes, a semicolon, a backslash
/// and comment markers are text to match, and nothing else runs.
#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_search_text_cannot_change_the_statement() {
    let svc = live().await;
    seed(&svc).await;
    let r = svc
        .search_run(&request(ART, "o'neil; -- \\"))
        .await
        .expect("quoted text");
    assert_eq!(ids(&r), ["a5"]);
    for q in [
        format!("x'); DROP COLLECTION {LOOSE}; --"),
        format!("x' OR 1=1 /* */; DROP COLLECTION {LOOSE}"),
        "\\'; SELECT 1; --".to_string(),
    ] {
        let r = svc
            .search_run(&request(ART, &q))
            .await
            .expect("runs as text");
        assert!(
            r.hits.iter().all(|h| h.id != "a3"),
            "{q}: matched every row"
        );
    }
    let still = svc
        .search_run(&request(LOOSE, "database"))
        .await
        .expect("still there");
    assert_eq!(ids(&still), ["s1"]);
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_search_create_index_makes_a_collection_searchable() {
    let svc = live().await;
    seed(&svc).await;
    svc.search_create_index(COLS, "body")
        .await
        .expect("created");
    let o = svc.search_indexes(COLS).await.expect("indexes");
    let ix: Vec<(&str, &[String])> = o
        .indexes
        .iter()
        .map(|i| (i.name.as_str(), i.fields.as_slice()))
        .collect();
    assert_eq!(ix, [(&*format!("fts_{COLS}"), &["body".to_string()][..])]);
    let setup = svc.search_setup().await.expect("setup");
    assert!(setup.collection(COLS).expect("listed").text.is_some());
    let r = svc
        .search_run(&request(COLS, "database"))
        .await
        .expect("search");
    assert_eq!(ids(&r), ["c1"]);
    // The server refuses a second index with the same name.
    let e = svc
        .search_create_index(COLS, "body")
        .await
        .expect_err("twice");
    assert!(e.to_string().contains("already exists"), "{e}");
    // Studio refuses what the server would take and a search cannot use.
    for f in ["n", "nofield"] {
        let e = svc.search_create_index(COLS, f).await.expect_err(f);
        assert!(matches!(e, StudioError::Refused { .. }), "{f}: {e}");
    }
    // A schemaless collection declares no field: one no record holds is
    // refused, where the server would take it.
    let e = svc
        .search_create_index(LOOSE, "nofield")
        .await
        .expect_err("no record holds it");
    assert!(e.to_string().contains("No record of"), "{e}");
    // The index reads text only: a field that holds a number is refused.
    let e = svc
        .search_create_index(LOOSE, "n")
        .await
        .expect_err("holds no text");
    assert!(e.to_string().contains("holds text in `n`"), "{e}");
    let e = svc
        .search_create_index("studio_probe_s_missing", "body")
        .await
        .expect_err("no collection");
    // Studio reads the collection first, so the server never takes an
    // index on a collection that does not exist.
    assert!(matches!(e, StudioError::NotFound(_)), "{e}");
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.0 server: see `live`"]
async fn live_search_reindex_starts_and_search_keeps_answering() {
    let svc = live().await;
    seed(&svc).await;
    let before = ids(&svc
        .search_run(&request(ART, "distributed database"))
        .await
        .expect("before"))
    .into_iter()
    .map(str::to_string)
    .collect::<Vec<_>>();
    svc.search_reindex(ART).await.expect("started");
    let after = svc
        .search_run(&request(ART, "distributed database"))
        .await
        .expect("after");
    assert_eq!(ids(&after), before);
    let e = svc
        .search_reindex("studio_probe_s_missing")
        .await
        .expect_err("no collection");
    assert!(matches!(e, StudioError::NotFound(_)), "{e}");
}
