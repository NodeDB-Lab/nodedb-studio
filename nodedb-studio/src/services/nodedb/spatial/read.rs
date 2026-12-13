//! Spatial statements built from checked names and bound values, and their
//! answers decoded into features. No function here touches the network.
//!
//! Every number a person typed reaches the server as a `$n` parameter, and
//! a drawn polygon as WKT text in one. Names pass `Meta::field`, so the
//! statement text depends on names only. Studio reads SRID 4326: a query
//! geometry is 4326, and NodeDB 0.7.0 refuses it against a source in
//! another SRID (checked live).

use std::borrow::Cow;

use nodedb_client::QueryResult;
use nodedb_types::Value;
use nodedb_types::geometry::{
    Position, SridGeometry, decode_stored_geojson, stored_geojson_object,
};

use crate::models::collection::Profile;
use crate::models::graph::value_text;
use crate::models::records::Record;
use crate::models::schema::{CollectionSchema, FieldType, IndexKind};
use crate::models::spatial::analyze::{
    AnalysisRequest, AnalysisResult, Availability, Operation, OperationSupport, Query,
    ResultColumn, ResultRow,
};
use crate::models::spatial::geo_ops::{Bbox, Shape, Validity};
use crate::models::spatial::{Feature, GeoSource, SourceIndex, SourceRef};
use crate::services::decode::{Table, decode_rows};
use crate::services::error::StudioError;
use crate::services::nodedb::explorer::sql::{Binder, Meta, Statement, records_of};
use crate::services::nodedb::sql::quoted;

/// WGS 84 longitude and latitude in degrees: the only SRID Studio draws.
const WGS84: u32 = 4326;

fn unsupported(what: String) -> StudioError {
    StudioError::Unsupported { what }
}

fn malformed(reason: String) -> StudioError {
    StudioError::MalformedRows { reason }
}

/// The field that names a feature: a declared `name`, else the key.
pub(super) fn label_field(schema: &CollectionSchema) -> Option<&str> {
    schema
        .field("name")
        .map(|f| f.name.as_str())
        .or(schema.id_field.as_deref())
}

/// The geometry sources of one collection: each declared GEOMETRY field,
/// and each field a spatial index names (a schemaless collection declares
/// none). The SRID comes later, from a stored geometry.
///
/// `describe` is the collection's `DESCRIBE`: a `SPATIAL_INDEX` in a type
/// is an index `SHOW INDEXES` does not list (checked live).
pub(super) fn sources_of(
    profile: Profile,
    schema: &CollectionSchema,
    describe: &Table,
) -> Result<Vec<GeoSource>, StudioError> {
    // ponytail: a collection without a key (timeseries) is left out: a
    // feature needs a key to be read again. List it when a view needs it.
    let (Some(id), Some(label)) = (schema.id_field.as_ref(), label_field(schema)) else {
        return Ok(Vec::new());
    };
    let declared = decode_rows(describe, &["field", "type"], |r| {
        Ok((r.field("field")?.to_string(), r.field("type")?.to_string()))
    })?;
    let mut fields: Vec<&str> = schema
        .fields
        .iter()
        .filter(|f| matches!(f.ty, FieldType::Geometry { .. }))
        .map(|f| f.name.as_str())
        .collect();
    for i in schema
        .indexes
        .iter()
        .filter(|i| i.kind == IndexKind::Spatial)
    {
        for f in &i.fields {
            if !fields.contains(&f.as_str()) {
                fields.push(f);
            }
        }
    }
    Ok(fields
        .into_iter()
        .map(|field| {
            let mut indexes: Vec<SourceIndex> = schema
                .indexes
                .iter()
                .filter(|i| i.kind == IndexKind::Spatial && i.fields.iter().any(|f| f == field))
                .map(|i| SourceIndex {
                    name: i.name.clone(),
                    kind: i.kind.label().to_string(),
                })
                .collect();
            if declared
                .iter()
                .any(|(f, ty)| f == field && ty.split_whitespace().any(|w| w == "SPATIAL_INDEX"))
            {
                indexes.push(SourceIndex {
                    name: "SPATIAL_INDEX".to_string(),
                    kind: IndexKind::Spatial.label().to_string(),
                });
            }
            GeoSource {
                source: SourceRef::new(&schema.collection, field),
                id_field: id.clone(),
                label_field: label.to_string(),
                srid: None,
                storage: profile.storage_label().to_string(),
                // The catalog reports none of these.
                ordinates: None,
                geometry_count: None,
                record_count: None,
                extent: None,
                indexes,
            }
        })
        .collect())
}

/// The SRID of one stored geometry of a source. The document and columnar
/// engines refuse a second SRID in a field, index or not, so one geometry
/// speaks for the source. The key-value engine accepts one, so there this is
/// a sample, and the server refuses a spatial query on the mix (both checked
/// live).
pub(super) fn srid_statement(collection: &str, field: &str) -> Result<String, StudioError> {
    let (c, g) = (quoted(collection, "collection")?, quoted(field, "field")?);
    Ok(format!(
        "SELECT ST_SRID({g}) AS srid FROM {c} WHERE {g} IS NOT NULL LIMIT 1"
    ))
}

/// `None` for a source with no geometry stored yet.
pub(super) fn srid_of(result: &QueryResult) -> Result<Option<u32>, StudioError> {
    let Some(i) = result.columns.iter().position(|c| c == "srid") else {
        return Err(StudioError::UnexpectedColumns {
            expected: "srid".to_string(),
            got: result.columns.join(", "),
        });
    };
    match result.rows.first().map(|row| row.get(i)) {
        None => Ok(None),
        Some(Some(Value::Integer(n))) => u32::try_from(*n)
            .map(Some)
            .map_err(|_| malformed(format!("ST_SRID answered {n}"))),
        Some(other) => Err(malformed(format!("ST_SRID answered {other:?}"))),
    }
}

/// What 0.7.0 runs for the Analyze form. Every operation exists on the
/// server: the ones without a Studio form say so.
pub(super) fn operations() -> Vec<OperationSupport> {
    Operation::ALL
        .iter()
        .map(|&op| OperationSupport {
            op,
            availability: match op {
                Operation::Nearby | Operation::Within | Operation::Intersects => {
                    Availability::Supported
                }
                Operation::Contains | Operation::Covers | Operation::H3Bins => {
                    Availability::Unsupported(format!(
                        "Studio has no form for {} yet. Open in Query to write it by hand.",
                        op.function()
                    ))
                }
                Operation::IsValid => Availability::Unsupported(
                    "A validity scan of a whole source is not available. Check one feature in Map, Feature, Geometry.".to_string(),
                ),
                Operation::Transform => Availability::Unsupported(
                    "Studio reads SRID 4326 only, so it offers no transform.".to_string(),
                ),
            },
        })
        .collect()
}

/// The page of features that touch `bbox`, and the count of all of them.
pub(super) fn viewport_statements(
    meta: &Meta,
    field: &str,
    bbox: Bbox,
    limit: u32,
) -> Result<(Statement, Statement), StudioError> {
    let corners = [bbox.west, bbox.south, bbox.east, bbox.north];
    if corners.iter().any(|v| !v.is_finite()) || bbox.west > bbox.east || bbox.south > bbox.north {
        return Err(StudioError::Refused {
            reason: "The map box must run west to east and south to north without crossing the antimeridian. Move the map and search again.".to_string(),
        });
    }
    let g = meta.field(field)?;
    let mut b = Binder::default();
    let [w, s, e, n] = corners.map(|v| b.push(Value::Float(v)));
    let filter = format!("ST_Intersects(\"{g}\", ST_MakeEnvelope({w}, {s}, {e}, {n}))");
    Ok(paged(meta, &filter, "", "", b, limit))
}

/// The page and the count of one filter. A spatial scan cannot aggregate:
/// the count reads through a subquery with an alias (checked live).
fn paged(
    meta: &Meta,
    filter: &str,
    extra: &str,
    order: &str,
    mut b: Binder,
    limit: u32,
) -> (Statement, Statement) {
    let c = &meta.collection;
    let count = Statement {
        sql: format!("SELECT count(*) AS n FROM (SELECT * FROM {c} WHERE {filter}) AS s"),
        params: b.params.clone(),
    };
    let limit = b.push(Value::Integer(i64::from(limit)));
    let page = Statement {
        sql: format!("SELECT *{extra} FROM {c} WHERE {filter}{order} LIMIT {limit}"),
        params: b.params,
    };
    (page, count)
}

/// The page of an analysis, ordered by its measure, and its match count.
/// Nearby sorts by its distance alias: 0.7.0 refuses `ORDER BY ST_Distance(..)`.
pub(super) fn analysis_statements(
    meta: &Meta,
    req: &AnalysisRequest,
) -> Result<(Statement, Statement), StudioError> {
    let g = meta.field(&req.source.field)?;
    let key = meta.key()?;
    let mut b = Binder::default();
    let (extra, filter, order) = match (req.op, &req.query) {
        (Operation::Nearby, Query::Nearby { lon, lat, radius_m }) => {
            let (x, y, r) = (
                b.push(Value::Float(*lon)),
                b.push(Value::Float(*lat)),
                b.push(Value::Float(*radius_m)),
            );
            (
                format!(", ST_Distance(\"{g}\", ST_Point({x}, {y})) AS distance_m"),
                format!("ST_DWithin(\"{g}\", ST_Point({x}, {y}), {r})"),
                format!(" ORDER BY distance_m, \"{key}\""),
            )
        }
        (Operation::Within | Operation::Intersects, Query::Area(rings)) => {
            let area = b.push(Value::String(Shape::Polygon(rings.clone()).wkt()));
            (
                format!(", ST_X(\"{g}\") AS lon, ST_Y(\"{g}\") AS lat"),
                format!("{}(\"{g}\", ST_GeomFromText({area}))", req.op.function()),
                format!(" ORDER BY \"{key}\""),
            )
        }
        (op, _) => {
            return Err(unsupported(format!(
                "{} with this input: Studio has no statement for it.",
                op.label()
            )));
        }
    };
    Ok(paged(meta, &filter, &extra, &order, b, req.limit))
}

/// The geometry of `field` in `record`, or why it has no place on a map.
/// A document keeps GeoJSON as it was written, an object or text, and the
/// server indexes and measures it as a geometry (checked live).
fn geometry_of<'a>(
    collection: &str,
    record: &'a Record,
    field: &str,
) -> Result<Cow<'a, SridGeometry>, StudioError> {
    let at = format!("{collection}/{} {field}", record.id);
    let g = match record.get(field) {
        Some(Value::Geometry(g)) => Some(Cow::Borrowed(g)),
        None | Some(Value::Null) => {
            return Err(unsupported(format!("{at}: it holds no geometry.")));
        }
        Some(Value::String(text)) => decode_stored_geojson(text.as_bytes()).ok().map(Cow::Owned),
        Some(other) => stored_geojson_object(other).ok().map(Cow::Owned),
    }
    .ok_or_else(|| unsupported(format!("{at}: it holds a value that is not a geometry.")))?;
    if g.srid.code() != WGS84 {
        return Err(unsupported(format!(
            "{at}: it is in SRID {}, and Studio draws SRID 4326 only.",
            g.srid.code()
        )));
    }
    if g.is_empty() {
        return Err(unsupported(format!(
            "{at}: it is EMPTY, so it has no place on a map."
        )));
    }
    Ok(g)
}

/// The record's `label` field, or its key when that holds nothing.
fn title_of(label: Option<&str>, record: &Record) -> String {
    match label.and_then(|l| record.get(l)) {
        None | Some(Value::Null) => record.id.clone(),
        Some(v) => value_text(v),
    }
}

/// One record as a feature of `field`. The one error is `Unsupported`: the
/// record holds no shape Studio draws.
pub(super) fn feature_of(
    meta: &Meta,
    field: &str,
    label: Option<&str>,
    record: &Record,
) -> Result<Feature, StudioError> {
    let g = geometry_of(&meta.collection, record, field)?;
    let shape = Shape::of_geometry(g.geometry()).ok_or_else(|| {
        unsupported(format!(
            "{}/{} {field}: it is a {}, and Studio draws points and polygons only.",
            meta.collection,
            record.id,
            g.geometry().geometry_type()
        ))
    })?;
    let mut props: Vec<(String, String)> = match &record.value {
        Value::Object(map) => map
            .iter()
            .filter(|(k, v)| *k != field && !matches!(v, Value::Geometry(_)))
            .map(|(k, v)| (k.clone(), value_text(v)))
            .collect(),
        _ => Vec::new(),
    };
    // Declared fields in schema order, then the rest by name.
    let rank = |k: &str| meta.schema.fields.iter().position(|f| f.name == k);
    props.sort_by(|a, b| {
        (rank(&a.0).unwrap_or(usize::MAX), &a.0).cmp(&(rank(&b.0).unwrap_or(usize::MAX), &b.0))
    });
    Ok(Feature {
        id: record.id.clone(),
        title: title_of(label, record),
        props,
        shape,
    })
}

/// The features of a page, in the order the server sent them, and how many
/// rows hold a shape Studio does not draw.
pub(super) fn features_of(
    meta: &Meta,
    field: &str,
    result: &QueryResult,
) -> Result<(Vec<Feature>, u64), StudioError> {
    let label = label_field(&meta.schema);
    let records = records_of(meta, result)?;
    let features: Vec<Feature> = records
        .iter()
        .filter_map(|r| feature_of(meta, field, label, r).ok())
        .collect();
    let undrawn = (records.len() - features.len()) as u64;
    Ok((features, undrawn))
}

fn number(record: &Record, column: &str) -> Result<f64, StudioError> {
    match record.get(column) {
        Some(Value::Float(v)) => Ok(*v),
        Some(Value::Integer(v)) => Ok(*v as f64),
        other => Err(malformed(format!("{column} is {other:?}, not a number"))),
    }
}

/// `ST_X` and `ST_Y` as the server answers them. Only a point has them: the
/// server answers NULL for any other kind, shown as a dash because the row
/// does have a location.
fn ordinate(record: &Record, column: &str) -> Result<String, StudioError> {
    match record.get(column) {
        Some(Value::Null) => Ok("—".to_string()),
        _ => Ok(number(record, column)?.to_string()),
    }
}

/// Where Show on map draws a row: the middle of its geometry's box.
fn middle(g: &SridGeometry) -> (f64, f64) {
    let mid = |axis: fn(Position) -> f64| {
        let (lo, hi) = g
            .positions()
            .map(axis)
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
                (lo.min(v), hi.max(v))
            });
        (lo + hi) / 2.0
    };
    (mid(|p| p.x), mid(|p| p.y))
}

fn column(name: &str, numeric: bool) -> ResultColumn {
    ResultColumn {
        name: name.to_string(),
        numeric,
    }
}

/// The rows of an analysis page. `matching` is the count read before it: a
/// row that lands between the two reads can make the page longer.
pub(super) fn analysis_of(
    meta: &Meta,
    req: &AnalysisRequest,
    result: &QueryResult,
    matching: u64,
) -> Result<AnalysisResult, StudioError> {
    let nearby = matches!(req.query, Query::Nearby { .. });
    let rows = records_of(meta, result)?
        .iter()
        .map(|r| {
            // Every geometry kind ranks, the ones the map does not draw too.
            let g = geometry_of(&meta.collection, r, &req.source.field)?;
            let mut cells = vec![r.id.clone(), title_of(Some(&req.label_field), r)];
            if nearby {
                cells.push(format!("{:.1}", number(r, "distance_m")?));
            } else {
                cells.push(ordinate(r, "lon")?);
                cells.push(ordinate(r, "lat")?);
            }
            Ok(ResultRow {
                id: r.id.clone(),
                cells,
                at: middle(&g),
            })
        })
        .collect::<Result<Vec<_>, StudioError>>()?;
    let mut columns = vec![
        column(&req.id_field, false),
        column(&req.label_field, false),
    ];
    if nearby {
        columns.push(column("distance_m", true));
    } else {
        columns.push(column("lon", true));
        columns.push(column("lat", true));
    }
    Ok(AnalysisResult {
        request: req.clone(),
        columns,
        matching: matching.max(rows.len() as u64),
        rows,
        measure_note: nearby
            .then(|| "Distance in metres · geodesic on the WGS 84 ellipsoid".to_string()),
    })
}

/// `ST_IsValid` and `ST_IsValidReason` of one stored geometry.
pub(super) fn validity_statement(
    meta: &Meta,
    field: &str,
    id: &str,
) -> Result<Statement, StudioError> {
    let (g, key) = (meta.field(field)?, meta.key()?);
    Ok(Statement {
        sql: format!(
            "SELECT ST_IsValid(\"{g}\") AS valid, ST_IsValidReason(\"{g}\") AS reason FROM {} WHERE \"{key}\" = $1 LIMIT 1",
            meta.collection
        ),
        params: vec![meta.id_value(id)?],
    })
}

pub(super) fn validity_of(
    meta: &Meta,
    field: &str,
    id: &str,
    result: &QueryResult,
) -> Result<Validity, StudioError> {
    let cell = |name: &str| {
        let i = result
            .columns
            .iter()
            .position(|c| c == name)
            .ok_or_else(|| StudioError::UnexpectedColumns {
                expected: "valid, reason".to_string(),
                got: result.columns.join(", "),
            })?;
        Ok::<_, StudioError>(result.rows.first().and_then(|r| r.get(i)))
    };
    match (cell("valid")?, cell("reason")?) {
        (None, _) => Err(StudioError::RecordMissing {
            collection: meta.collection.clone(),
            id: id.to_string(),
        }),
        (Some(Value::Bool(true)), _) => Ok(Validity::Valid),
        (Some(Value::Bool(false)), Some(Value::String(why))) => Ok(Validity::Invalid(why.clone())),
        (Some(Value::Null), _) => Err(unsupported(format!(
            "{}/{id} {field}: it holds no geometry to check.",
            meta.collection
        ))),
        (valid, reason) => Err(malformed(format!(
            "ST_IsValid answered {valid:?} and ST_IsValidReason {reason:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use nodedb_types::geometry::{Geometry, Srid};

    use super::*;
    use crate::models::spatial::analyze::{AnalysisForm, AreaKind, Availability};
    use crate::services::nodedb::explorer::{decode_indexes, profile_of_describe, schema_of};

    fn table(cols: &[&str], rows: &[&[&str]]) -> Table {
        Table {
            columns: cols.iter().map(|s| s.to_string()).collect(),
            rows: rows
                .iter()
                .map(|r| r.iter().map(|s| s.to_string()).collect())
                .collect(),
        }
    }

    /// The columns of `DESCRIBE` and `SHOW INDEXES` in 0.7.0
    /// (`collection/describe.rs`, `collection/show_indexes.rs`).
    const DESCRIBE: &[&str] = &["field", "type", "nullable", "primary_key"];
    const INDEXES: &[&str] = &["index_name", "type", "collection", "fields", "owner"];

    fn sources(name: &str, describe: &[&[&str]], indexes: &[&[&str]]) -> Vec<GeoSource> {
        let d = table(DESCRIBE, describe);
        let ix = decode_indexes(&table(INDEXES, indexes)).expect("indexes");
        let profile = profile_of_describe(name, &d).expect("profile");
        let schema = schema_of(name, profile, &d, &ix).expect("schema");
        sources_of(profile, &schema, &d).expect("sources")
    }

    fn meta(name: &str, describe: &[&[&str]]) -> Meta {
        let d = table(DESCRIBE, describe);
        let profile = profile_of_describe(name, &d).expect("profile");
        Meta {
            collection: name.to_string(),
            profile,
            schema: schema_of(name, profile, &d, &[]).expect("schema"),
        }
    }

    fn pts() -> Meta {
        meta(
            "pts",
            &[
                &["id", "TEXT PRIMARY KEY", "false", "true"],
                &["name", "TEXT", "true", "false"],
                &["geom", "GEOMETRY SPATIAL_INDEX", "true", "false"],
                &["__storage", "spatial", "false", "false"],
            ],
        )
    }

    fn source() -> GeoSource {
        sources(
            "pts",
            &[
                &["id", "TEXT PRIMARY KEY", "false", "true"],
                &["name", "TEXT", "true", "false"],
                &["geom", "GEOMETRY SPATIAL_INDEX", "true", "false"],
                &["__storage", "spatial", "false", "false"],
            ],
            &[],
        )
        .remove(0)
    }

    fn geo(srid: u32, g: Geometry) -> Value {
        Value::Geometry(SridGeometry::new(Srid::known(srid), g))
    }

    fn record(id: &str, fields: Vec<(&str, Value)>) -> Record {
        Record::new(id, 0, fields)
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
    fn sources_are_geometry_fields_and_spatial_index_fields() {
        let s = source();
        assert_eq!(s.source.key(), "pts.geom");
        assert_eq!(
            (s.id_field.as_str(), s.label_field.as_str()),
            ("id", "name")
        );
        assert_eq!(s.storage, "Columnar / Spatial");
        assert_eq!(s.indexes[0].name, "SPATIAL_INDEX");
        assert_eq!(
            (
                s.srid,
                &s.ordinates,
                s.geometry_count,
                s.record_count,
                s.extent
            ),
            (None, &None, None, None, None),
            "the catalog reports none of these"
        );

        // A strict GEOMETRY without the modifier lists no index.
        let strict = sources(
            "plain",
            &[
                &["id", "BIGINT", "false", "true"],
                &["geom", "GEOMETRY", "true", "false"],
                &["__storage", "document_strict", "false", "false"],
            ],
            &[],
        );
        assert_eq!(strict[0].label_field, "id", "no name field: the key");
        assert!(strict[0].indexes.is_empty());

        // A schemaless collection declares nothing: the index names the field.
        let doc = sources(
            "doc",
            &[
                &["id", "TEXT", "false", "true"],
                &["document", "JSON", "true", "false"],
                &["__storage", "document_schemaless", "false", "false"],
            ],
            &[
                &["doc_idx", "spatial", "doc", "loc", "nodedb"],
                &["other", "spatial", "elsewhere", "g", "nodedb"],
                &["doc_fts", "fulltext", "doc", "body", "nodedb"],
            ],
        );
        assert_eq!(doc.len(), 1);
        assert_eq!(doc[0].source.key(), "doc.loc");
        assert_eq!(doc[0].indexes[0].name, "doc_idx");
        assert_eq!(doc[0].storage, "Document (flexible)");

        // No geometry, or no key to read a feature again by: no source.
        let none = sources(
            "t",
            &[
                &["ts", "TIMESTAMP TIME_KEY", "true", "false"],
                &["geom", "GEOMETRY", "true", "false"],
                &["__storage", "timeseries", "false", "false"],
            ],
            &[],
        );
        assert!(none.is_empty());
    }

    #[test]
    fn the_srid_is_one_stored_geometrys_or_unknown() {
        assert_eq!(
            srid_statement("pts", "geom").ok().as_deref(),
            Some(
                "SELECT ST_SRID(\"geom\") AS srid FROM \"pts\" WHERE \"geom\" IS NOT NULL LIMIT 1"
            )
        );
        assert!(srid_statement("pts", "g\"; DROP").is_err());
        let one = |v: Value| result(&["srid"], vec![vec![v]]);
        assert_eq!(srid_of(&one(Value::Integer(3857))).ok(), Some(Some(3857)));
        assert_eq!(srid_of(&result(&["srid"], vec![])).ok(), Some(None));
        assert!(srid_of(&one(Value::Null)).is_err());
        assert!(matches!(
            srid_of(&result(&["setting"], vec![])),
            Err(StudioError::UnexpectedColumns { .. })
        ));
        assert!(srid_of(&one(Value::Integer(-1))).is_err());
        assert!(matches!(
            srid_of(&result(&["setting"], vec![vec![Value::Integer(1)]])),
            Err(StudioError::UnexpectedColumns { .. })
        ));
    }

    #[test]
    fn three_operations_run_and_the_rest_say_why_not() {
        let ops = operations();
        let ok: Vec<Operation> = ops
            .iter()
            .filter(|o| o.availability == Availability::Supported)
            .map(|o| o.op)
            .collect();
        assert_eq!(
            ok,
            [Operation::Nearby, Operation::Within, Operation::Intersects]
        );
        assert_eq!(ops.len(), Operation::ALL.len());
    }

    #[test]
    fn a_viewport_binds_its_box_and_counts_through_a_subquery() {
        let (page, count) =
            viewport_statements(&pts(), "geom", Bbox::new(-74.1, 40.7, -73.9, 40.8), 500)
                .expect("statements");
        assert_eq!(
            page.sql,
            "SELECT * FROM pts WHERE ST_Intersects(\"geom\", ST_MakeEnvelope($1, $2, $3, $4)) LIMIT $5"
        );
        assert_eq!(
            count.sql,
            "SELECT count(*) AS n FROM (SELECT * FROM pts WHERE ST_Intersects(\"geom\", ST_MakeEnvelope($1, $2, $3, $4))) AS s"
        );
        assert_eq!(page.params[0], Value::Float(-74.1));
        assert_eq!(page.params[4], Value::Integer(500));
        assert_eq!(count.params.len(), 4);
        for bad in [
            Bbox::new(170.0, 0.0, -170.0, 1.0),
            Bbox::new(0.0, 1.0, 1.0, 0.0),
            Bbox::new(f64::NAN, 0.0, 1.0, 1.0),
        ] {
            assert!(matches!(
                viewport_statements(&pts(), "geom", bad, 1),
                Err(StudioError::Refused { .. })
            ));
        }
        assert!(viewport_statements(&pts(), "nope", Bbox::new(0.0, 0.0, 1.0, 1.0), 1).is_err());
    }

    /// The source as setup lists it once it read a stored geometry.
    fn read_source() -> GeoSource {
        GeoSource {
            srid: Some(4326),
            ..source()
        }
    }

    fn checked(form: AnalysisForm) -> AnalysisRequest {
        form.check(&read_source(), &Availability::Supported)
            .expect("valid")
    }

    #[test]
    fn nearby_sorts_by_its_distance_alias_and_binds_every_number() {
        let req = checked(AnalysisForm {
            lon: "10".into(),
            lat: "50".into(),
            radius: "2".into(),
            unit: crate::models::spatial::analyze::DistanceUnit::Kilometres,
            limit: "7".into(),
            ..AnalysisForm::default()
        });
        let (page, count) = analysis_statements(&pts(), &req).expect("statements");
        assert_eq!(
            page.sql,
            "SELECT *, ST_Distance(\"geom\", ST_Point($1, $2)) AS distance_m FROM pts WHERE ST_DWithin(\"geom\", ST_Point($1, $2), $3) ORDER BY distance_m, \"id\" LIMIT $4"
        );
        assert_eq!(
            page.params,
            [
                Value::Float(10.0),
                Value::Float(50.0),
                Value::Float(2000.0),
                Value::Integer(7)
            ],
            "longitude first, metres, then the limit"
        );
        assert!(
            count
                .sql
                .starts_with("SELECT count(*) AS n FROM (SELECT * FROM pts WHERE ST_DWithin(")
        );
        assert_eq!(count.params.len(), 3);
    }

    #[test]
    fn an_area_travels_as_bound_wkt() {
        let ring = vec![(9.0, 49.0), (11.0, 49.0), (10.0, 51.0), (9.0, 49.0)];
        let req = checked(AnalysisForm {
            op: Operation::Intersects,
            area: AreaKind::Polygon,
            polygon: Some(ring),
            ..AnalysisForm::default()
        });
        let (page, count) = analysis_statements(&pts(), &req).expect("statements");
        assert_eq!(
            page.sql,
            "SELECT *, ST_X(\"geom\") AS lon, ST_Y(\"geom\") AS lat FROM pts WHERE ST_Intersects(\"geom\", ST_GeomFromText($1)) ORDER BY \"id\" LIMIT $2"
        );
        assert_eq!(
            page.params[0],
            Value::String("POLYGON((9 49, 11 49, 10 51, 9 49))".into())
        );
        assert_eq!(count.params.len(), 1);
    }

    /// The statement text is a function of names alone: no typed number
    /// reaches it, so typed text cannot change what runs.
    #[test]
    fn typed_text_cannot_change_the_statement() {
        let a = checked(AnalysisForm::default());
        let b = checked(AnalysisForm {
            lon: "-179.999999".into(),
            lat: " 89.5 ".into(),
            radius: "1e-3".into(),
            limit: "10000".into(),
            ..AnalysisForm::default()
        });
        let (pa, ca) = analysis_statements(&pts(), &a).expect("a");
        let (pb, cb) = analysis_statements(&pts(), &b).expect("b");
        assert_eq!((pa.sql, ca.sql), (pb.sql, cb.sql));
        assert_ne!(pa.params, pb.params);
        // Text that is not a number never becomes a request.
        for hostile in [
            "1); DROP COLLECTION pts; --",
            "0x10",
            "1,5",
            "NaN",
            "inf",
            "",
        ] {
            let form = AnalysisForm {
                lon: hostile.into(),
                ..AnalysisForm::default()
            };
            assert!(
                form.check(&read_source(), &Availability::Supported)
                    .is_err(),
                "{hostile:?}"
            );
        }
        // A name that could leave its quotes is refused before any text.
        let mut bad = a.clone();
        bad.source.field = "geom\" OR 1=1 --".into();
        assert!(analysis_statements(&pts(), &bad).is_err());
    }

    #[test]
    fn an_operation_without_a_statement_is_unsupported() {
        let mut req = checked(AnalysisForm::default());
        req.op = Operation::Contains;
        assert!(matches!(
            analysis_statements(&pts(), &req),
            Err(StudioError::Unsupported { .. })
        ));
    }

    #[test]
    fn a_feature_is_a_point_or_polygon_in_srid_4326() {
        let m = pts();
        let ok = record(
            "a",
            vec![
                ("geom", geo(4326, Geometry::point(10.0, 50.0))),
                ("name", Value::String("Alpha".into())),
                ("id", Value::String("a".into())),
                ("zeta", Value::Integer(3)),
            ],
        );
        let f = feature_of(&m, "geom", Some("name"), &ok).expect("feature");
        assert_eq!(f.shape, Shape::Point(10.0, 50.0));
        assert_eq!(f.title, "Alpha");
        let keys: Vec<&str> = f.props.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["id", "name", "zeta"], "schema order, then by name");

        let untitled = record(
            "b",
            vec![
                ("geom", geo(4326, Geometry::point(1.0, 2.0))),
                ("name", Value::Null),
            ],
        );
        let f = feature_of(&m, "geom", Some("name"), &untitled).expect("feature");
        assert_eq!(f.title, "b", "no name: the key");

        // A document stores GeoJSON as it was written: an object, or text.
        let json = |kind: &str, at: Vec<f64>| {
            Value::Object(
                [
                    ("type".to_string(), Value::String(kind.into())),
                    (
                        "coordinates".to_string(),
                        Value::Array(at.into_iter().map(Value::Float).collect()),
                    ),
                ]
                .into(),
            )
        };
        let text = r#"{"type":"Point","coordinates":[10.0,50.0]}"#;
        for stored in [json("Point", vec![10.0, 50.0]), Value::String(text.into())] {
            let r = record("g", vec![("geom", stored)]);
            let f = feature_of(&m, "geom", None, &r).expect("feature");
            assert_eq!(f.shape, Shape::Point(10.0, 50.0));
            assert!(f.props.is_empty(), "{:?}", f.props);
        }
        let merc = r#"{"type":"Point","coordinates":[1.0,2.0],"crs":{"type":"name","properties":{"name":"EPSG:3857"}}}"#;

        for (value, says) in [
            (Value::Null, "no geometry"),
            (Value::String(merc.into()), "SRID 3857"),
            (json("Point", vec![]), "EMPTY"),
            (json("City", vec![1.0, 2.0]), "not a geometry"),
            (Value::Integer(5), "not a geometry"),
            (Value::String("POINT(1 2)".into()), "not a geometry"),
            (geo(3857, Geometry::point(1e6, 6e6)), "SRID 3857"),
            (geo(4326, Geometry::empty_point()), "EMPTY"),
            (
                geo(4326, Geometry::line_string(vec![[0.0, 0.0], [1.0, 1.0]])),
                "LineString",
            ),
        ] {
            let r = record("x", vec![("geom", value)]);
            let e = feature_of(&m, "geom", Some("name"), &r).expect_err("refused");
            assert!(
                matches!(&e, StudioError::Unsupported { what } if what.contains(says)),
                "{says}: {e}"
            );
        }
    }

    #[test]
    fn a_shape_studio_does_not_draw_is_counted_and_still_ranks() {
        let m = pts();
        let line = geo(
            4326,
            Geometry::line_string(vec![[10.0, 50.0], [12.0, 50.0], [12.0, 52.0]]),
        );
        let row = |id: &str, g: Value| vec![Value::String(id.into()), Value::Null, g];
        let page = result(
            &["id", "name", "geom"],
            vec![
                row("road", line.clone()),
                row("a", geo(4326, Geometry::point(10.0, 50.0))),
            ],
        );
        let (features, undrawn) = features_of(&m, "geom", &page).expect("a page");
        assert_eq!(features.len(), 1);
        assert_eq!((features[0].id.as_str(), undrawn), ("a", 1));

        let mut near = row("road", line);
        near.push(Value::Float(7.0));
        let near = result(&["id", "name", "geom", "distance_m"], vec![near]);
        let req = checked(AnalysisForm::default());
        let out = analysis_of(&m, &req, &near, 1).expect("rows");
        assert_eq!(out.rows[0].cells, ["road", "road", "7.0"]);
        assert_eq!(out.rows[0].at, (11.0, 51.0), "its box's middle");
    }

    #[test]
    fn analysis_rows_carry_the_servers_measure() {
        let m = pts();
        let point = geo(4326, Geometry::point(10.0, 50.0));
        let square = geo(
            4326,
            Geometry::polygon(vec![vec![
                [10.0, 50.0],
                [10.2, 50.0],
                [10.2, 50.2],
                [10.0, 50.0],
            ]]),
        );
        let s = |t: &str| Value::String(t.into());
        let near = checked(AnalysisForm::default());
        let r = result(
            &["id", "name", "geom", "distance_m"],
            vec![vec![
                s("a"),
                s("Alpha"),
                point.clone(),
                Value::Float(71_695.219),
            ]],
        );
        let out = analysis_of(&m, &near, &r, 4).expect("rows");
        assert_eq!(out.rows[0].cells, ["a", "Alpha", "71695.2"]);
        assert_eq!(out.columns.len(), 3);
        assert!(out.limit_reached());

        let area = checked(AnalysisForm {
            op: Operation::Within,
            ..AnalysisForm::default()
        });
        let r = result(
            &["id", "name", "geom", "lon", "lat"],
            vec![
                vec![
                    s("a"),
                    s("Alpha"),
                    point,
                    Value::Float(10.0),
                    Value::Float(50.0),
                ],
                vec![s("c"), s("Gamma"), square, Value::Null, Value::Null],
            ],
        );
        let out = analysis_of(&m, &area, &r, 1).expect("rows");
        assert_eq!(out.matching, 2, "a row landed after the count");
        assert_eq!(out.rows[0].cells, ["a", "Alpha", "10", "50"]);
        assert_eq!(out.rows[1].cells, ["c", "Gamma", "—", "—"]);
        assert_eq!(
            out.rows[1].at,
            (10.1, 50.1),
            "a polygon draws at its box's middle"
        );
        assert!(out.measure_note.is_none());
        let bad = result(
            &["id", "name", "geom", "distance_m"],
            vec![vec![
                s("a"),
                s("A"),
                geo(4326, Geometry::point(0.0, 0.0)),
                s("1"),
            ]],
        );
        assert!(analysis_of(&m, &near, &bad, 1).is_err());
    }

    #[test]
    fn validity_reads_both_answers_by_name() {
        let m = pts();
        let st = validity_statement(&m, "geom", "a").expect("statement");
        assert_eq!(
            st.sql,
            "SELECT ST_IsValid(\"geom\") AS valid, ST_IsValidReason(\"geom\") AS reason FROM pts WHERE \"id\" = $1 LIMIT 1"
        );
        assert_eq!(st.params, [Value::String("a".into())]);
        let one = |v: Value, why: Value| result(&["valid", "reason"], vec![vec![v, why]]);
        let read = |r: QueryResult| validity_of(&m, "geom", "a", &r);
        assert_eq!(
            read(one(
                Value::Bool(true),
                Value::String("Valid Geometry".into())
            ))
            .ok(),
            Some(Validity::Valid)
        );
        assert_eq!(
            read(one(
                Value::Bool(false),
                Value::String("shell: ring crosses itself".into())
            ))
            .ok(),
            Some(Validity::Invalid("shell: ring crosses itself".into()))
        );
        assert!(matches!(
            read(result(&["valid", "reason"], vec![])),
            Err(StudioError::RecordMissing { .. })
        ));
        assert!(matches!(
            read(one(Value::Null, Value::Null)),
            Err(StudioError::Unsupported { .. })
        ));
        assert!(matches!(
            read(result(&["setting"], vec![vec![Value::Null]])),
            Err(StudioError::UnexpectedColumns { .. })
        ));
    }
}
