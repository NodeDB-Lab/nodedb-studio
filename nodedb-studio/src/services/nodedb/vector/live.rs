//! Vector against a live NodeDB 0.7.0 server over native. Each test seeds
//! its own `studio_probe_v_*` objects and passes on a second run.

use crate::models::records::Filter;
use crate::models::vector::{Metric, NeighborRequest, QuerySource, VectorTarget};
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::service::live;
use crate::services::vector_data::VectorData;

/// Strict, with a cosine index on `emb`.
const ART: &str = "studio_probe_v_art";
/// Strict, a `VECTOR(3)` column and no `CREATE VECTOR INDEX`.
const OWN: &str = "studio_probe_v_own";
/// Columnar, a `VECTOR(2)` column and no index.
const COL: &str = "studio_probe_v_col";
/// Schemaless, an L2 index on `emb`, one record without a vector.
const DOC: &str = "studio_probe_v_doc";
/// Strict, an inner-product index that holds no vector.
const NONE: &str = "studio_probe_v_none";

async fn run(svc: &NodeDbConnectionService, sql: &str) {
    svc.client(None)
        .expect("a session")
        .query(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

async fn seed(svc: &NodeDbConnectionService) {
    for c in [ART, DOC, NONE] {
        run(svc, &format!("DROP INDEX IF EXISTS {c}_emb")).await;
    }
    for c in [ART, OWN, COL, DOC, NONE] {
        run(svc, &format!("DROP COLLECTION IF EXISTS {c} PURGE")).await;
    }
    for sql in [
        format!(
            "CREATE COLLECTION {ART} (id TEXT PRIMARY KEY, lang TEXT, n INT, emb VECTOR(3)) WITH (engine='document_strict')"
        ),
        // Cosine ranks a1 a2 a4 a3, squared L2 a1 a4 a3 a2.
        format!(
            "INSERT INTO {ART} (id, lang, n, emb) VALUES \
             ('a1', 'en', 5, ARRAY[1.0, 0.0, 0.0]), ('a2', 'fr', 6, ARRAY[10.0, 1.0, 0.0]), \
             ('a3', 'en', 7, ARRAY[0.0, 1.0, 0.0]), ('a4', 'en', 5, ARRAY[0.1, 0.2, 0.0])"
        ),
        format!("CREATE VECTOR INDEX {ART}_emb ON {ART} (emb) DIM 3 METRIC cosine"),
        format!(
            "CREATE COLLECTION {OWN} (id TEXT PRIMARY KEY, emb VECTOR(3)) WITH (engine='document_strict')"
        ),
        format!(
            "INSERT INTO {OWN} (id, emb) VALUES ('o1', ARRAY[1.0, 0.0, 0.0]), ('o2', ARRAY[10.0, 1.0, 0.0]), ('o3', ARRAY[0.0, 0.2, 0.0])"
        ),
        format!(
            "CREATE COLLECTION {COL} (id TEXT PRIMARY KEY, emb VECTOR(2)) WITH (engine='columnar')"
        ),
        format!(
            "INSERT INTO {COL} (id, emb) VALUES ('k1', ARRAY[1.0, 0.0]), ('k2', ARRAY[0.0, 1.0])"
        ),
        format!("INSERT INTO {COL} (id) VALUES ('k3')"),
        format!("CREATE COLLECTION {DOC}"),
        format!(
            "INSERT INTO {DOC} (id, title, emb) VALUES ('d1', 'one', ARRAY[1.0, 0.0, 0.0]), ('d2', 'two', ARRAY[0.9, 0.1, 0.0])"
        ),
        format!("INSERT INTO {DOC} (id, title) VALUES ('d3', 'no vector')"),
        format!("CREATE VECTOR INDEX {DOC}_emb ON {DOC} (emb) DIM 3 METRIC l2"),
        format!(
            "CREATE COLLECTION {NONE} (id TEXT PRIMARY KEY, emb VECTOR(3)) WITH (engine='document_strict')"
        ),
        format!("CREATE VECTOR INDEX {NONE}_emb ON {NONE} (emb) DIM 3 METRIC inner_product"),
    ] {
        run(svc, &sql).await;
    }
}

fn pasted(collection: &str, v: &[f32]) -> NeighborRequest {
    NeighborRequest {
        collection: collection.into(),
        field: "emb".into(),
        source: QuerySource::Vector(v.to_vec()),
        top_k: 10,
        exclude_source: true,
        filters: Vec::new(),
        ef_search: None,
    }
}

async fn ranked(svc: &NodeDbConnectionService, r: &NeighborRequest) -> Vec<(String, f32)> {
    svc.vector_search(r)
        .await
        .unwrap_or_else(|e| panic!("{r:?}: {e}"))
        .neighbors
        .into_iter()
        .map(|n| (n.id, n.distance))
        .collect()
}

fn ids(rows: &[(String, f32)]) -> Vec<&str> {
    rows.iter().map(|(id, _)| id.as_str()).collect()
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-4
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_vector_setup_lists_every_vector_field() {
    let svc = live().await;
    seed(&svc).await;
    let setup = svc.vector_setup().await.expect("setup");
    let t = |c: &str| -> VectorTarget {
        setup
            .target(c, "emb")
            .unwrap_or_else(|| panic!("{c}.emb is listed"))
            .clone()
    };
    let art = t(ART);
    assert_eq!(art.index.as_deref(), Some("studio_probe_v_art_emb"));
    assert_eq!(
        (art.dimensions, art.metric, art.population),
        (Some(3), Some(Metric::Cosine), Some(4))
    );
    assert_eq!(art.id_field, "id");
    assert_eq!(art.filter_fields, ["id", "lang", "n"]);
    // Its own index reports `cosine` and ranks by squared L2.
    let own = t(OWN);
    assert_eq!(
        (own.index, own.dimensions, own.metric, own.population),
        (None, Some(3), None, Some(3))
    );
    // No index: the declared dimension only.
    let col = t(COL);
    assert_eq!(
        (col.index, col.dimensions, col.metric, col.population),
        (None, Some(2), None, None)
    );
    let doc = t(DOC);
    assert_eq!(
        (doc.dimensions, doc.metric, doc.population),
        (Some(3), Some(Metric::L2), Some(2))
    );
    assert!(doc.filter_fields.is_empty(), "schemaless declares no field");
    // An index with no vector: the server reports nothing about it.
    let none = t(NONE);
    assert_eq!(none.index.as_deref(), Some("studio_probe_v_none_emb"));
    assert_eq!(
        (none.dimensions, none.metric, none.population),
        (Some(3), None, None)
    );
    assert!(setup.provider.is_none());
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_vector_search_ranks_by_the_index_metric_with_filters_first() {
    let svc = live().await;
    seed(&svc).await;
    let r = ranked(&svc, &pasted(ART, &[1.0, 0.0, 0.0])).await;
    // Cosine: a2 points almost the same way as the query.
    assert_eq!(ids(&r), ["a1", "a2", "a4", "a3"]);
    assert!(close(r[0].1, 0.0) && close(r[1].1, 0.004_963));
    assert!(close(r[2].1, 0.552_786) && close(r[3].1, 1.0));
    // A text filter, a number filter and the beam width, before the cut.
    let mut f = pasted(ART, &[1.0, 0.0, 0.0]);
    f.top_k = 2;
    f.ef_search = Some(64);
    f.filters = vec![Filter {
        field: "lang".into(),
        value: "en".into(),
    }];
    assert_eq!(ids(&ranked(&svc, &f).await), ["a1", "a4"]);
    f.filters = vec![Filter {
        field: "n".into(),
        value: "5".into(),
    }];
    assert_eq!(ids(&ranked(&svc, &f).await), ["a1", "a4"]);
    // From a record, which is left out.
    let mut rec = pasted(ART, &[]);
    rec.source = QuerySource::Record("a1".into());
    assert_eq!(ids(&ranked(&svc, &rec).await), ["a2", "a4", "a3"]);
    rec.exclude_source = false;
    assert_eq!(ids(&ranked(&svc, &rec).await)[0], "a1");
    // L2 ranks by the squared distance, and a record without a vector is
    // left out.
    let doc = ranked(&svc, &pasted(DOC, &[1.0, 0.0, 0.0])).await;
    assert_eq!(ids(&doc), ["d1", "d2"]);
    assert!(close(doc[1].1, 0.02), "squared: {}", doc[1].1);
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_vector_search_without_an_index_is_what_the_server_does() {
    let svc = live().await;
    seed(&svc).await;
    // A column's own index ranks by squared L2: o3 before o2.
    let own = ranked(&svc, &pasted(OWN, &[1.0, 0.0, 0.0])).await;
    assert_eq!(ids(&own), ["o1", "o3", "o2"]);
    assert!(close(own[1].1, 1.04) && close(own[2].1, 82.0));
    // No index at all: the server scans every row, and ranks k3, which
    // holds no vector, last with a NULL distance. Studio leaves it out.
    let col = ranked(&svc, &pasted(COL, &[1.0, 0.0])).await;
    assert_eq!(ids(&col), ["k1", "k2"]);
    // A field no record holds: every row has a NULL distance.
    let mut nope = pasted(DOC, &[1.0, 0.0, 0.0]);
    nope.field = "nope".into();
    let e = svc.vector_search(&nope).await.expect_err("no vector");
    assert!(matches!(e, StudioError::Refused { .. }), "{e:?}");
    // An index with no vector: no row, and no error.
    assert!(
        ranked(&svc, &pasted(NONE, &[1.0, 0.0, 0.0]))
            .await
            .is_empty()
    );
    // The server checks a length Studio could not.
    let e = svc
        .vector_search(&pasted(ART, &[1.0, 0.0]))
        .await
        .expect_err("length");
    assert!(e.to_string().contains("dimension mismatch"), "{e}");
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_vector_record_reads_its_fields_and_vector() {
    let svc = live().await;
    seed(&svc).await;
    let r = svc.vector_record(ART, "emb", "a2").await.expect("record");
    assert_eq!(r.vector, [10.0, 1.0, 0.0]);
    assert_eq!(
        r.fields,
        [
            ("lang".to_string(), Some("fr".to_string())),
            ("n".to_string(), Some("6".to_string())),
        ]
    );
    assert_eq!((r.model, r.embedded_at), (None, None));
    let d = svc.vector_record(DOC, "emb", "d2").await.expect("record");
    assert_eq!(d.fields, [("title".to_string(), Some("two".to_string()))]);
    let e = svc
        .vector_record(ART, "emb", "nope")
        .await
        .expect_err("missing");
    assert!(matches!(e, StudioError::RecordMissing { .. }), "{e:?}");
    // A record without a vector is no query.
    let mut rec = pasted(DOC, &[]);
    rec.source = QuerySource::Record("d3".into());
    let e = svc.vector_search(&rec).await.expect_err("no vector");
    assert!(matches!(e, StudioError::Refused { .. }), "{e:?}");
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_vector_index_status_reads_the_server_counts() {
    let svc = live().await;
    seed(&svc).await;
    let s = svc.vector_index_status(ART, "emb").await.expect("status");
    assert_eq!(s.index.as_deref(), Some("studio_probe_v_art_emb"));
    assert_eq!((s.counts.live, s.counts.growing), (4, 4));
    assert_eq!(s.coverage, None);
    let own = svc.vector_index_status(OWN, "emb").await.expect("status");
    assert_eq!((own.index, own.counts.live), (None, 3));
    // No index: the server's error, never a zero.
    let e = svc.vector_index_status(COL, "emb").await.expect_err("none");
    assert!(e.to_string().contains("no vector index found"), "{e}");
    // A listed index with no vector yet: the server reports no status.
    let e = svc
        .vector_index_status(NONE, "emb")
        .await
        .expect_err("empty");
    assert_eq!(
        e.to_string(),
        "Index studio_probe_v_none_emb holds no vector yet. NodeDB reports its status once it holds one."
    );
}

#[tokio::test]
#[ignore = "needs a live NodeDB 0.7.2 server: see `live`"]
async fn live_vector_typed_text_cannot_change_the_statement() {
    let svc = live().await;
    seed(&svc).await;
    let mut r = pasted(ART, &[1.0, 0.0, 0.0]);
    r.filters = vec![Filter {
        field: "lang".into(),
        value: format!("en'; DROP COLLECTION {ART}; --"),
    }];
    assert!(ranked(&svc, &r).await.is_empty());
    // The collection is still there.
    assert_eq!(ranked(&svc, &pasted(ART, &[1.0, 0.0, 0.0])).await.len(), 4);
}
