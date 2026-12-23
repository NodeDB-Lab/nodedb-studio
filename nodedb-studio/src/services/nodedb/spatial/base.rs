//! Spatial reads from a NodeDB 0.7.0 server. One read uses one client.
//! Rasters are not read: the Raster tab is hidden on this server.

use async_trait::async_trait;
use nodedb_client::QueryResult;
use nodedb_types::error::ErrorDetails;

use crate::models::spatial::analyze::{AnalysisRequest, AnalysisResult};
use crate::models::spatial::geo_ops::Validity;
use crate::models::spatial::{
    Feature, FeatureRef, LayerPage, RasterRequest, RasterSlice, SourceRef, SpatialSetup, Viewport,
    ViewportRequest,
};
use crate::services::decode::decode_rows;
use crate::services::error::StudioError;
use crate::services::nodedb::NodeDbConnectionService;
use crate::services::nodedb::client::NativeClient;
use crate::services::nodedb::explorer::records::{meta, table};
use crate::services::nodedb::explorer::sql::{Statement, count_of};
use crate::services::nodedb::explorer::{decode_indexes, profile_of_describe, schema_of};
use crate::services::nodedb::spatial::read;
use crate::services::nodedb::sql::quoted;
use crate::services::spatial_data::SpatialData;

/// `SHOW COLLECTIONS` reports an array with this `partition_strategy`.
const ARRAY_STRATEGY: &str = "array";

async fn run(c: &NativeClient, s: &Statement) -> Result<QueryResult, StudioError> {
    Ok(c.execute_sql(&s.sql, &s.params).await?)
}

/// One source's features in the box of `request`.
async fn layer(
    c: &NativeClient,
    source: &SourceRef,
    request: &ViewportRequest,
) -> Result<LayerPage, StudioError> {
    let meta = meta(c, &source.collection).await?;
    let (page, count) =
        read::viewport_statements(&meta, &source.field, request.bbox, request.limit)?;
    let matching = count_of(&run(c, &count).await?)?;
    let (features, undrawn) = read::features_of(&meta, &source.field, &run(c, &page).await?)?;
    Ok(LayerPage {
        source: source.clone(),
        features,
        matching,
        undrawn,
        error: None,
    })
}

#[async_trait(?Send)]
impl SpatialData for NodeDbConnectionService {
    async fn spatial_setup(&self) -> Result<SpatialSetup, StudioError> {
        let c = self.client(None)?;
        let listed = table(&c, "SHOW COLLECTIONS").await?;
        let names = decode_rows(&listed, &["name", "partition_strategy"], |r| {
            Ok((
                r.field("name")?.to_string(),
                r.field("partition_strategy")? == ARRAY_STRATEGY,
            ))
        })?;
        let indexes = decode_indexes(&table(&c, "SHOW INDEXES").await?)?;
        let mut sources = Vec::new();
        // ponytail: one DESCRIBE per collection, as the Explorer catalog does.
        // Add a batched source if the server grows one.
        for (name, _) in names.iter().filter(|(_, array)| !array) {
            let describe = table(&c, &format!("DESCRIBE {}", quoted(name, "collection")?)).await?;
            let profile = profile_of_describe(name, &describe)?;
            let schema = schema_of(name, profile, &describe, &indexes)?;
            for mut source in read::sources_of(profile, &schema, &describe)? {
                let srid = read::srid_statement(name, &source.source.field)?;
                source.srid = match c.query(&srid).await {
                    Ok(answer) => read::srid_of(&answer)?,
                    // The value it read is not a geometry, as text in a
                    // document: the SRID is unknown. Any other error is not
                    // about this source, so it fails the list.
                    Err(e) if matches!(e.details(), ErrorDetails::DataException { .. }) => None,
                    Err(e) => return Err(e.into()),
                };
                sources.push(source);
            }
        }
        Ok(SpatialSetup {
            sources,
            rasters: Vec::new(),
            operations: read::operations(),
        })
    }

    async fn spatial_viewport(&self, request: &ViewportRequest) -> Result<Viewport, StudioError> {
        let c = self.client(None)?;
        let mut layers = Vec::with_capacity(request.sources.len());
        for source in &request.sources {
            layers.push(match layer(&c, source, request).await {
                Ok(page) => page,
                // The server is gone for every source: the read fails whole,
                // and the last result stays on the map.
                Err(e @ StudioError::Connection(_)) => return Err(e),
                Err(e) => LayerPage {
                    source: source.clone(),
                    features: Vec::new(),
                    matching: 0,
                    undrawn: 0,
                    error: Some(e.to_string()),
                },
            });
        }
        Ok(Viewport {
            request: request.clone(),
            layers,
        })
    }

    async fn spatial_feature(&self, feature: &FeatureRef) -> Result<Feature, StudioError> {
        let c = self.client(None)?;
        let meta = meta(&c, &feature.source.collection).await?;
        let record = Self::stored(&c, &meta, &feature.id).await?;
        let label = read::label_field(&meta.schema);
        read::feature_of(&meta, &feature.source.field, label, &record)
    }

    async fn spatial_validity(&self, feature: &FeatureRef) -> Result<Validity, StudioError> {
        let c = self.client(None)?;
        let meta = meta(&c, &feature.source.collection).await?;
        let field = &feature.source.field;
        let statement = read::validity_statement(&meta, field, &feature.id)?;
        read::validity_of(&meta, field, &feature.id, &run(&c, &statement).await?)
    }

    async fn spatial_analyze(
        &self,
        request: &AnalysisRequest,
    ) -> Result<AnalysisResult, StudioError> {
        let c = self.client(None)?;
        let meta = meta(&c, &request.source.collection).await?;
        let (page, count) = read::analysis_statements(&meta, request)?;
        // Two reads, not one snapshot: a write between them can make the
        // count disagree with the page.
        let matching = count_of(&run(&c, &count).await?)?;
        read::analysis_of(&meta, request, &run(&c, &page).await?, matching)
    }

    async fn raster_slice(&self, request: &RasterRequest) -> Result<RasterSlice, StudioError> {
        Err(StudioError::Unsupported {
            what: format!(
                "reading array {} as a raster: Studio reads no raster from NodeDB 0.7.2.",
                request.array
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::spatial::GeoSource;
    use crate::models::spatial::analyze::{AnalysisForm, AreaKind, Availability, Operation};
    use crate::models::spatial::geo_ops::{Bbox, Shape};
    use crate::services::nodedb::service::live;

    #[tokio::test]
    async fn a_raster_read_is_unsupported() {
        let svc = NodeDbConnectionService::default();
        let r = svc
            .raster_slice(&RasterRequest {
                array: "a".into(),
                slice_index: 0,
                band: "b".into(),
            })
            .await;
        assert!(matches!(r, Err(StudioError::Unsupported { .. })));
    }

    const P: &str = "studio_spatial_t_";

    /// Drop and create every test collection, so a second run starts from
    /// the same rows. Points are `(longitude, latitude)`.
    async fn seed(svc: &NodeDbConnectionService) {
        let c = svc.client(None).expect("a client");
        let point = |id: &str, name: &str, lon: f64, lat: f64| {
            format!("('{id}', '{name}', ST_Point({lon}, {lat}))")
        };
        let collections: [(&str, &str, Vec<String>); 8] = [
            (
                "pts",
                "(id TEXT PRIMARY KEY, name TEXT, geom GEOMETRY SPATIAL_INDEX) WITH (engine='spatial')",
                vec![
                    point("a", "Alpha", 10.0, 50.0),
                    point("b", "Beta", 50.0, 10.0),
                    "('c', 'Gamma', ST_GeomFromText('POLYGON((10.01 50, 10.02 50, 10.02 50.01, 10.01 50.01, 10.01 50))'))".into(),
                ],
            ),
            (
                "plain",
                "(id TEXT PRIMARY KEY, name TEXT, geom GEOMETRY) WITH (engine='document_strict')",
                vec![
                    point("a", "Alpha", 10.0, 50.0),
                    "('bow', 'Bow', ST_GeomFromText('POLYGON((0 0, 1 1, 1 0, 0 1, 0 0))'))".into(),
                    "('line', 'Line', ST_GeomFromText('LINESTRING(100 -40, 100.01 -40.01)'))".into(),
                    "('none', 'Nothing', NULL)".into(),
                ],
            ),
            (
                "col",
                "(id BIGINT, name TEXT, geom GEOMETRY SPATIAL_INDEX) WITH (engine='columnar')",
                vec!["(1, 'Alpha', ST_Point(10, 50))".into()],
            ),
            (
                "merc",
                "(id TEXT PRIMARY KEY, name TEXT, geom GEOMETRY SPATIAL_INDEX) WITH (engine='spatial')",
                vec!["('m', 'Merc', ST_Transform(ST_Point(10, 50), 3857))".into()],
            ),
            (
                "empty",
                "(id TEXT PRIMARY KEY, geom GEOMETRY SPATIAL_INDEX) WITH (engine='spatial')",
                vec![],
            ),
            ("nogeo", "(id TEXT PRIMARY KEY, name TEXT) WITH (engine='document_strict')", vec![]),
            ("doc", "", vec![]),
            ("txt", "", vec![]),
        ];
        for (name, shape, rows) in collections {
            c.query(&format!("DROP COLLECTION IF EXISTS {P}{name}"))
                .await
                .expect("drops");
            c.query(&format!("CREATE COLLECTION {P}{name} {shape}"))
                .await
                .expect("creates");
            let columns = if name == "empty" {
                "(id, geom)"
            } else {
                "(id, name, geom)"
            };
            for row in rows {
                c.query(&format!("INSERT INTO {P}{name} {columns} VALUES {row}"))
                    .await
                    .expect("inserts");
            }
        }
        for name in ["doc", "txt"] {
            c.query(&format!(
                "CREATE SPATIAL INDEX {P}{name}_idx ON {P}{name} FIELDS loc"
            ))
            .await
            .expect("indexes");
        }
        c.query(&format!("INSERT INTO {P}txt {{ id: 'a', loc: 'unknown' }}"))
            .await
            .expect("inserts");
        // A native geometry, then GeoJSON stored as an object and as text.
        for row in [
            "(id, name, loc) VALUES ('a', 'Alpha', ST_Point(10, 50))",
            "{ id: 'obj', name: 'Object', loc: { type: 'Point', coordinates: [10.001, 50.0] } }",
            r#"{ id: 'str', name: 'Text', loc: '{"type":"Point","coordinates":[10.002,50.0]}' }"#,
        ] {
            c.query(&format!("INSERT INTO {P}doc {row}"))
                .await
                .expect("inserts");
        }
    }

    async fn source(svc: &NodeDbConnectionService, name: &str, field: &str) -> GeoSource {
        let setup = svc.spatial_setup().await.expect("setup reads");
        setup
            .source(&SourceRef::new(&format!("{P}{name}"), field))
            .unwrap_or_else(|| panic!("{name}.{field} is listed"))
            .clone()
    }

    fn run_form(source: &GeoSource, form: AnalysisForm) -> AnalysisRequest {
        form.check(source, &Availability::Supported).expect("valid")
    }

    fn nearby(source: &GeoSource, lon: f64, lat: f64, radius_m: f64) -> AnalysisRequest {
        run_form(
            source,
            AnalysisForm {
                lon: lon.to_string(),
                lat: lat.to_string(),
                radius: radius_m.to_string(),
                ..AnalysisForm::default()
            },
        )
    }

    fn area(source: &GeoSource, op: Operation, b: Bbox) -> AnalysisRequest {
        run_form(
            source,
            AnalysisForm {
                op,
                west: b.west.to_string(),
                south: b.south.to_string(),
                east: b.east.to_string(),
                north: b.north.to_string(),
                ..AnalysisForm::default()
            },
        )
    }

    fn ids(r: &AnalysisResult) -> Vec<&str> {
        r.rows.iter().map(|row| row.id.as_str()).collect()
    }

    fn view(name: &str, field: &str, bbox: Bbox, limit: u32) -> ViewportRequest {
        ViewportRequest {
            sources: vec![SourceRef::new(&format!("{P}{name}"), field)],
            bbox,
            limit,
        }
    }

    fn page_ids(v: &Viewport) -> Vec<&str> {
        let mut ids: Vec<&str> = v.layers[0].features.iter().map(|f| f.id.as_str()).collect();
        ids.sort_unstable();
        ids
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_spatial_setup_lists_every_geometry_source() {
        let svc = live().await;
        seed(&svc).await;
        let setup = svc.spatial_setup().await.expect("setup reads");
        // key, srid, id field, label field, storage, index names
        let mut mine: Vec<String> = setup
            .sources
            .iter()
            .filter(|s| s.source.collection.starts_with(P))
            .map(|s| {
                let ix: Vec<&str> = s.indexes.iter().map(|i| i.name.as_str()).collect();
                format!(
                    "{} {:?} {} {} {} {ix:?}",
                    s.source.key().trim_start_matches(P),
                    s.srid,
                    s.id_field,
                    s.label_field,
                    s.storage
                )
            })
            .collect();
        mine.sort();
        assert_eq!(
            mine,
            [
                r#"col.geom Some(4326) id name Columnar ["SPATIAL_INDEX"]"#.to_string(),
                format!(r#"doc.loc Some(4326) id id Document (flexible) ["{P}doc_idx"]"#),
                r#"empty.geom None id id Columnar / Spatial ["SPATIAL_INDEX"]"#.into(),
                r#"merc.geom Some(3857) id name Columnar / Spatial ["SPATIAL_INDEX"]"#.into(),
                "plain.geom Some(4326) id name Document (strict) []".into(),
                r#"pts.geom Some(4326) id name Columnar / Spatial ["SPATIAL_INDEX"]"#.into(),
                // Its one `loc` is text, so its SRID is unknown.
                format!(r#"txt.loc None id id Document (flexible) ["{P}txt_idx"]"#),
            ]
        );
        assert!(setup.sources.iter().all(|s| s.ordinates.is_none()
            && s.geometry_count.is_none()
            && s.record_count.is_none()
            && s.extent.is_none()));
        assert!(setup.rasters.is_empty(), "the Raster tab is hidden");
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_spatial_viewport_reads_the_box_and_counts_every_match() {
        let svc = live().await;
        seed(&svc).await;
        let around = Bbox::new(9.0, 49.0, 11.0, 51.0);
        let v = svc
            .spatial_viewport(&view("pts", "geom", around, 10))
            .await
            .expect("viewport");
        assert_eq!(page_ids(&v), ["a", "c"]);
        assert_eq!(v.layers[0].matching, 2);
        let a = v.feature(&FeatureRef {
            source: SourceRef::new(&format!("{P}pts"), "geom"),
            id: "a".into(),
        });
        assert_eq!(
            a.map(|f| (&f.title, &f.shape)),
            Some((&"Alpha".to_string(), &Shape::Point(10.0, 50.0)))
        );
        let c = v.layers[0]
            .features
            .iter()
            .find(|f| f.id == "c")
            .expect("c");
        assert_eq!(
            c.shape,
            Shape::Polygon(vec![vec![
                (10.01, 50.0),
                (10.02, 50.0),
                (10.02, 50.01),
                (10.01, 50.01),
                (10.01, 50.0)
            ]])
        );

        let cut = svc
            .spatial_viewport(&view("pts", "geom", around, 1))
            .await
            .expect("viewport");
        assert_eq!(
            (cut.layers[0].features.len(), cut.layers[0].matching),
            (1, 2)
        );
        assert!(cut.layers[0].capped());

        let doc = svc
            .spatial_viewport(&view("doc", "loc", around, 10))
            .await
            .expect("viewport");
        assert_eq!(page_ids(&doc), ["a", "obj", "str"], "GeoJSON draws too");
        assert_eq!(doc.layers[0].undrawn, 0);
        let obj = doc.layers[0].features.iter().find(|f| f.id == "obj");
        let obj = obj.expect("obj");
        assert_eq!(obj.shape, Shape::Point(10.001, 50.0));
        assert!(obj.props.iter().all(|(k, _)| k != "loc"), "{:?}", obj.props);
        let col = svc
            .spatial_viewport(&view("col", "geom", around, 10))
            .await
            .expect("viewport");
        assert_eq!(page_ids(&col), ["1"], "a numeric key reads as its text");
        let ocean = svc
            .spatial_viewport(&view("pts", "geom", Bbox::new(-40.0, 0.0, -39.0, 1.0), 10))
            .await
            .expect("viewport");
        assert_eq!(
            (ocean.layers[0].features.len(), ocean.layers[0].matching),
            (0, 0)
        );
    }

    /// `(10, 50)` and `(50, 10)` are both valid in either axis order, so a
    /// server that read latitude first would answer with the other row.
    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_spatial_axis_order_is_longitude_then_latitude() {
        let svc = live().await;
        seed(&svc).await;
        let s = source(&svc, "pts", "geom").await;
        let at_a = svc
            .spatial_analyze(&nearby(&s, 10.0, 50.0, 100.0))
            .await
            .expect("runs");
        assert_eq!(ids(&at_a), ["a"]);
        let at_b = svc
            .spatial_analyze(&nearby(&s, 50.0, 10.0, 100.0))
            .await
            .expect("runs");
        assert_eq!(ids(&at_b), ["b"]);
        // One degree of longitude at 50°N is 71.7 km. One degree of
        // latitude is 111 km and would fall outside the radius.
        let r = svc
            .spatial_analyze(&nearby(&s, 11.0, 50.0, 80_000.0))
            .await
            .expect("runs");
        assert_eq!(ids(&r), ["c", "a"], "nearest first");
        assert_eq!(r.rows[1].cells, ["a", "Alpha", "71695.2"]);
        assert_eq!(r.matching, 2);
        let mut nearest = nearby(&s, 11.0, 50.0, 80_000.0);
        nearest.limit = 1;
        let nearest = svc.spatial_analyze(&nearest).await.expect("runs");
        assert_eq!(ids(&nearest), ["c"], "the limit keeps the nearest row");
        // The SQL the Query panel shows answers the same rows.
        let shown = svc
            .client(None)
            .expect("a client")
            .query(&nearby(&s, 11.0, 50.0, 80_000.0).sql())
            .await
            .expect("the shown SQL runs");
        assert_eq!(shown.rows.len(), 2);
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_spatial_area_within_and_intersects() {
        let svc = live().await;
        seed(&svc).await;
        let s = source(&svc, "pts", "geom").await;
        let around = Bbox::new(9.0, 49.0, 11.0, 51.0);
        let within = svc
            .spatial_analyze(&area(&s, Operation::Within, around))
            .await
            .expect("runs");
        assert_eq!(ids(&within), ["a", "c"]);
        assert_eq!(within.rows[0].cells, ["a", "Alpha", "10", "50"]);
        assert_eq!(within.rows[1].cells, ["c", "Gamma", "—", "—"]);
        assert_eq!(within.matching, 2);
        // A box over part of c: it intersects c, and holds nothing whole.
        let part = Bbox::new(10.015, 50.005, 10.03, 50.02);
        let hit = svc
            .spatial_analyze(&area(&s, Operation::Intersects, part))
            .await
            .expect("runs");
        assert_eq!(ids(&hit), ["c"]);
        let inside = svc
            .spatial_analyze(&area(&s, Operation::Within, part))
            .await
            .expect("runs");
        assert!(inside.rows.is_empty() && inside.matching == 0);
        // A drawn triangle around a only.
        let triangle = run_form(
            &s,
            AnalysisForm {
                op: Operation::Within,
                area: AreaKind::Polygon,
                polygon: Some(vec![
                    (9.5, 49.0),
                    (10.005, 49.0),
                    (10.005, 51.0),
                    (9.5, 49.0),
                ]),
                ..AnalysisForm::default()
            },
        );
        let tri = svc.spatial_analyze(&triangle).await.expect("runs");
        assert_eq!(ids(&tri), ["a"]);
        let mut cut = area(&s, Operation::Within, around);
        cut.limit = 1;
        let cut = svc.spatial_analyze(&cut).await.expect("runs");
        assert_eq!((ids(&cut), cut.matching), (vec!["a"], 2));
        assert!(cut.limit_reached());
    }

    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_spatial_feature_and_validity() {
        let svc = live().await;
        seed(&svc).await;
        let at = |name: &str, id: &str| FeatureRef {
            source: SourceRef::new(&format!("{P}{name}"), "geom"),
            id: id.into(),
        };
        let a = svc.spatial_feature(&at("pts", "a")).await.expect("feature");
        assert_eq!(a.title, "Alpha");
        assert_eq!(a.shape, Shape::Point(10.0, 50.0));
        assert_eq!(
            a.props,
            [
                ("id".to_string(), "a".to_string()),
                ("name".to_string(), "Alpha".to_string())
            ]
        );
        let one = svc.spatial_feature(&at("col", "1")).await.expect("feature");
        assert_eq!((one.id.as_str(), one.title.as_str()), ("1", "Alpha"));
        assert!(matches!(
            svc.spatial_feature(&at("pts", "zzz")).await,
            Err(StudioError::RecordMissing { .. })
        ));
        let merc = svc.spatial_feature(&at("merc", "m")).await;
        assert!(
            matches!(&merc, Err(StudioError::Unsupported { what }) if what.contains("SRID 3857")),
            "{merc:?}"
        );
        let none = svc.spatial_feature(&at("plain", "none")).await;
        assert!(
            matches!(&none, Err(StudioError::Unsupported { what }) if what.contains("no geometry")),
            "{none:?}"
        );

        assert_eq!(
            svc.spatial_validity(&at("pts", "c")).await.ok(),
            Some(Validity::Valid)
        );
        assert_eq!(
            svc.spatial_validity(&at("plain", "bow")).await.ok(),
            Some(Validity::Invalid("shell: ring crosses itself".into()))
        );
        assert!(matches!(
            svc.spatial_validity(&at("pts", "zzz")).await,
            Err(StudioError::RecordMissing { .. })
        ));
        assert!(matches!(
            svc.spatial_validity(&at("plain", "none")).await,
            Err(StudioError::Unsupported { .. })
        ));
    }

    /// A geometry field with no spatial index listed still answers with
    /// its rows, never an empty page.
    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_spatial_a_field_without_a_listed_index_answers_its_rows() {
        let svc = live().await;
        seed(&svc).await;
        let s = source(&svc, "plain", "geom").await;
        assert!(s.indexes.is_empty());
        let r = svc
            .spatial_analyze(&nearby(&s, 10.0, 50.0, 100.0))
            .await
            .expect("runs");
        assert_eq!((ids(&r), r.matching), (vec!["a"], 1));
        let v = svc
            .spatial_viewport(&view("plain", "geom", Bbox::new(9.0, 49.0, 11.0, 51.0), 10))
            .await
            .expect("viewport");
        assert_eq!((page_ids(&v), v.layers[0].matching), (vec!["a"], 1));
    }

    /// One source in another SRID and one that holds a line must not take
    /// the good source's features with them.
    #[tokio::test]
    #[ignore = "needs a live server: NODEDB_PROBE_ADDR"]
    async fn live_spatial_one_bad_source_leaves_the_other_layers() {
        let svc = live().await;
        seed(&svc).await;
        let request = ViewportRequest {
            sources: ["merc", "plain", "pts"]
                .map(|n| SourceRef::new(&format!("{P}{n}"), "geom"))
                .to_vec(),
            bbox: Bbox::new(-180.0, -60.0, 180.0, 75.0),
            limit: 10,
        };
        let v = svc.spatial_viewport(&request).await.expect("a viewport");
        let [merc, plain, pts] = &v.layers[..] else {
            panic!("{:?}", v.layers);
        };
        assert_eq!((pts.features.len(), pts.undrawn, &pts.error), (3, 0, &None));
        // `a` and `bow` draw, `line` is counted, `none` holds no geometry.
        assert_eq!(
            (plain.features.len(), plain.undrawn, plain.matching),
            (2, 1, 3)
        );
        assert!(!plain.capped() && plain.error.is_none());
        assert!(merc.features.is_empty());
        let why = merc.error.as_deref().unwrap_or_default();
        assert!(why.contains("is SRID 3857"), "{why}");

        // The line ranks in an analysis, at its box's middle.
        let s = source(&svc, "plain", "geom").await;
        let near = svc
            .spatial_analyze(&nearby(&s, 100.0, -40.0, 100.0))
            .await
            .expect("runs");
        assert_eq!(near.rows[0].cells, ["line", "Line", "0.0"]);
        let (x, y) = near.rows[0].at;
        assert!((x - 100.005).abs() < 1e-9 && (y + 40.005).abs() < 1e-9);
        let merc = source(&svc, "merc", "geom").await;
        let r = svc.spatial_analyze(&nearby(&merc, 10.0, 50.0, 100.0)).await;
        assert!(
            matches!(&r, Err(e) if e.to_string().contains("is SRID 3857")),
            "{r:?}"
        );
    }
}
