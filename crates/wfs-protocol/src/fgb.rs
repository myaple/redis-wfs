//! FlatGeobuf (<https://flatgeobuf.org>, format version 3) encoder.
//!
//! Written directly on top of the `flatbuffers` builder (safe API), streaming
//! into one `Vec<u8>` without temp files. The output is a single layer with no
//! spatial index (`index_node_size = 0`), which is the streaming profile that
//! all FlatGeobuf readers accept.
//!
//! Layout: magic, size-prefixed `Header`, then one size-prefixed `Feature`
//! per record. Properties use the FlatGeobuf binary encoding:
//! `u16 column index` followed by the little-endian value; nulls are omitted.
//!
//! WFS paging members (`numberMatched`, `numberReturned`, `timeStamp`,
//! `next`, `previous`) are carried as JSON in the header `metadata` field.

use flatbuffers::{FlatBufferBuilder, WIPOffset};
use wfs_core::crs::CrsCode;
use wfs_core::time::write_timestamp;
use wfs_core::{Coord, Crs, FieldType, Geometry, GeometryKind, Value};

use crate::encode::{Block, CollectionInfo, json_str};

/// `fgb\x03fgb\x00`
pub const MAGIC: [u8; 8] = [b'f', b'g', b'b', 3, b'f', b'g', b'b', 0];

// Header vtable slots.
const H_NAME: u16 = 4;
const H_ENVELOPE: u16 = 6;
const H_GEOMETRY_TYPE: u16 = 8;
const H_COLUMNS: u16 = 18;
const H_FEATURES_COUNT: u16 = 20;
const H_INDEX_NODE_SIZE: u16 = 22;
const H_CRS: u16 = 24;
const H_TITLE: u16 = 26;
const H_METADATA: u16 = 30;
// Column slots.
const C_NAME: u16 = 4;
const C_TYPE: u16 = 6;
const C_NULLABLE: u16 = 18;
// Crs slots.
const CRS_ORG: u16 = 4;
const CRS_CODE: u16 = 6;
// Geometry slots.
const G_ENDS: u16 = 4;
const G_XY: u16 = 6;
const G_TYPE: u16 = 16;
const G_PARTS: u16 = 18;
// Feature slots.
const F_GEOMETRY: u16 = 4;
const F_PROPERTIES: u16 = 6;

// GeometryType
const GT_UNKNOWN: u8 = 0;
const GT_POINT: u8 = 1;
const GT_LINESTRING: u8 = 2;
const GT_POLYGON: u8 = 3;
const GT_MULTIPOINT: u8 = 4;
const GT_MULTILINESTRING: u8 = 5;
const GT_MULTIPOLYGON: u8 = 6;

// ColumnType
const CT_BOOL: u8 = 2;
const CT_LONG: u8 = 7;
const CT_DOUBLE: u8 = 10;
const CT_STRING: u8 = 11;
const CT_DATETIME: u8 = 13;

type Off = WIPOffset<flatbuffers::TableFinishedWIPOffset>;

fn kind_type(k: GeometryKind) -> u8 {
    match k {
        GeometryKind::Point => GT_POINT,
        GeometryKind::LineString => GT_LINESTRING,
        GeometryKind::Polygon => GT_POLYGON,
        GeometryKind::MultiPoint => GT_MULTIPOINT,
        GeometryKind::MultiLineString => GT_MULTILINESTRING,
        GeometryKind::MultiPolygon => GT_MULTIPOLYGON,
        _ => GT_UNKNOWN,
    }
}

fn field_type(t: FieldType) -> u8 {
    match t {
        FieldType::String => CT_STRING,
        FieldType::Int => CT_LONG,
        FieldType::Float => CT_DOUBLE,
        FieldType::Bool => CT_BOOL,
        FieldType::DateTime => CT_DATETIME,
    }
}

struct Column {
    name: String,
    ty: u8,
}

/// Columns shared by all blocks (union by name; conflicting types become
/// strings), plus per-block maps from selected field position to column.
fn layout(blocks: &[Block]) -> (Vec<Column>, Vec<Vec<u16>>) {
    let mut cols = vec![Column {
        name: "id".into(),
        ty: CT_STRING,
    }];
    let mut maps = Vec::with_capacity(blocks.len());
    for b in blocks {
        let mut map = Vec::with_capacity(b.result.selected_fields.len());
        for &i in &b.result.selected_fields {
            let f = &b.def.fields[i];
            let ty = field_type(f.ty);
            let idx = match cols.iter().position(|c| c.name == f.name) {
                Some(p) => {
                    if cols[p].ty != ty {
                        cols[p].ty = CT_STRING;
                    }
                    p
                }
                None => {
                    cols.push(Column {
                        name: f.name.clone(),
                        ty,
                    });
                    cols.len() - 1
                }
            };
            map.push(idx as u16);
        }
        maps.push(map);
    }
    (cols, maps)
}

#[inline]
fn project(c: Coord, crs: &Crs) -> Coord {
    // FlatGeobuf is always x/y, like GeoJSON.
    match crs.code {
        CrsCode::Wgs84 => c,
        CrsCode::WebMercator => crs.from_wgs84(c),
    }
}

fn extend_env(env: &mut [f64; 4], c: Coord) {
    env[0] = env[0].min(c.x);
    env[1] = env[1].min(c.y);
    env[2] = env[2].max(c.x);
    env[3] = env[3].max(c.y);
}

fn geometry_coords(g: &Geometry, f: &mut impl FnMut(Coord)) {
    match g {
        Geometry::Point(c) => f(*c),
        Geometry::LineString(cs) | Geometry::MultiPoint(cs) => cs.iter().for_each(|c| f(*c)),
        Geometry::Polygon(rs) | Geometry::MultiLineString(rs) => {
            rs.iter().flatten().for_each(|c| f(*c))
        }
        Geometry::MultiPolygon(ps) => ps.iter().flatten().flatten().for_each(|c| f(*c)),
    }
}

/// Reusable scratch buffers for geometry encoding.
#[derive(Default)]
struct Scratch {
    xy: Vec<f64>,
    ends: Vec<u32>,
    props: Vec<u8>,
    text: String,
}

fn push_line(xy: &mut Vec<f64>, cs: &[Coord], crs: &Crs) {
    for c in cs {
        let c = project(*c, crs);
        xy.push(c.x);
        xy.push(c.y);
    }
}

/// Builds one `Geometry` table from flat coordinates (+ ring ends).
fn simple_geometry<'b>(
    fbb: &mut FlatBufferBuilder<'b>,
    xy: &[f64],
    ends: &[u32],
    ty: Option<u8>,
) -> Off {
    let xy = fbb.create_vector(xy);
    // Single ends are omitted to save space (as the reference writer does).
    let ends = (ends.len() > 1).then(|| fbb.create_vector(ends));
    let start = fbb.start_table();
    fbb.push_slot_always(G_XY, xy);
    if let Some(e) = ends {
        fbb.push_slot_always(G_ENDS, e);
    }
    if let Some(t) = ty {
        fbb.push_slot::<u8>(G_TYPE, t, 0);
    }
    fbb.end_table(start)
}

fn rings(s: &mut Scratch, rs: &[Vec<Coord>], crs: &Crs) {
    s.xy.clear();
    s.ends.clear();
    for r in rs {
        push_line(&mut s.xy, r, crs);
        s.ends.push((s.xy.len() / 2) as u32);
    }
}

fn build_geometry<'b>(
    fbb: &mut FlatBufferBuilder<'b>,
    s: &mut Scratch,
    g: &Geometry,
    crs: &Crs,
    with_type: bool,
) -> Off {
    let ty = with_type.then(|| kind_type(g.kind()));
    match g {
        Geometry::Point(c) => {
            let c = project(*c, crs);
            simple_geometry(fbb, &[c.x, c.y], &[], ty)
        }
        Geometry::LineString(cs) | Geometry::MultiPoint(cs) => {
            s.xy.clear();
            push_line(&mut s.xy, cs, crs);
            simple_geometry(fbb, &s.xy, &[], ty)
        }
        Geometry::Polygon(rs) | Geometry::MultiLineString(rs) => {
            rings(s, rs, crs);
            simple_geometry(fbb, &s.xy, &s.ends, ty)
        }
        Geometry::MultiPolygon(ps) => {
            let mut parts: Vec<Off> = Vec::with_capacity(ps.len());
            for p in ps {
                rings(s, p, crs);
                parts.push(simple_geometry(fbb, &s.xy, &s.ends, Some(GT_POLYGON)));
            }
            let parts = fbb.create_vector(&parts);
            let start = fbb.start_table();
            fbb.push_slot_always(G_PARTS, parts);
            if let Some(t) = ty {
                fbb.push_slot::<u8>(G_TYPE, t, 0);
            }
            fbb.end_table(start)
        }
    }
}

fn push_str_prop(out: &mut Vec<u8>, col: u16, s: &str) {
    out.extend_from_slice(&col.to_le_bytes());
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn push_prop(s: &mut Scratch, col: u16, ty: u8, v: &Value) {
    let out = &mut s.props;
    match (ty, v) {
        (_, Value::Null) => {}
        (CT_BOOL, Value::Bool(b)) => {
            out.extend_from_slice(&col.to_le_bytes());
            out.push(*b as u8);
        }
        (CT_LONG, Value::Int(i)) => {
            out.extend_from_slice(&col.to_le_bytes());
            out.extend_from_slice(&i.to_le_bytes());
        }
        (CT_DOUBLE, Value::Float(f)) => {
            out.extend_from_slice(&col.to_le_bytes());
            out.extend_from_slice(&f.to_le_bytes());
        }
        (CT_DOUBLE, Value::Int(i)) => {
            out.extend_from_slice(&col.to_le_bytes());
            out.extend_from_slice(&(*i as f64).to_le_bytes());
        }
        (_, Value::Str(st)) => push_str_prop(out, col, st),
        (_, other) => {
            // DateTime columns, and string columns that absorbed a type
            // conflict: ISO-8601 / textual form.
            s.text.clear();
            match other {
                Value::DateTime(t) => write_timestamp(&mut s.text, *t),
                Value::Bool(b) => s.text.push_str(if *b { "true" } else { "false" }),
                Value::Int(i) => s.text.push_str(itoa::Buffer::new().format(*i)),
                Value::Float(f) => s.text.push_str(ryu::Buffer::new().format(*f)),
                Value::Null | Value::Str(_) => unreachable!(),
            }
            push_str_prop(out, col, &s.text);
        }
    }
}

fn metadata(info: &CollectionInfo, hits: bool) -> String {
    let mut m = String::with_capacity(256);
    m.push_str("{\"numberMatched\":");
    match info.number_matched {
        Some(n) => m.push_str(itoa::Buffer::new().format(n)),
        None => m.push_str("\"unknown\""),
    }
    m.push_str(",\"numberReturned\":");
    m.push_str(itoa::Buffer::new().format(if hits { 0 } else { info.number_returned }));
    m.push_str(",\"timeStamp\":");
    json_str(&mut m, info.time_stamp);
    if let Some(n) = info.next {
        m.push_str(",\"next\":");
        json_str(&mut m, n);
    }
    if let Some(p) = info.previous {
        m.push_str(",\"previous\":");
        json_str(&mut m, p);
    }
    m.push('}');
    m
}

/// Encodes a WFS GetFeature result as a FlatGeobuf file.
pub fn flatgeobuf_collection(blocks: &[Block], info: &CollectionInfo, hits: bool) -> Vec<u8> {
    let (cols, maps) = layout(blocks);
    let n_features: usize = if hits {
        0
    } else {
        blocks.iter().map(|b| b.result.features.len()).sum()
    };
    let crs = blocks
        .first()
        .map(|b| b.crs.clone())
        .unwrap_or_else(Crs::wgs84_lonlat);

    // Header geometry type: the common declared kind, else Unknown (then each
    // feature geometry carries its own type).
    let mut header_type = blocks
        .first()
        .map(|b| kind_type(b.def.geometry.kind))
        .unwrap_or(GT_UNKNOWN);
    if blocks
        .iter()
        .any(|b| kind_type(b.def.geometry.kind) != header_type)
    {
        header_type = GT_UNKNOWN;
    }
    // A declared kind must match the data; fall back to Unknown otherwise.
    let mut env = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    if !hits {
        for b in blocks.iter().filter(|b| b.result.include_geometry) {
            for f in &b.result.features {
                if let Some(g) = &f.geometry {
                    if header_type != GT_UNKNOWN && kind_type(g.kind()) != header_type {
                        header_type = GT_UNKNOWN;
                    }
                    geometry_coords(g, &mut |c| extend_env(&mut env, project(c, &crs)));
                }
            }
        }
    }
    let typed_geoms = header_type == GT_UNKNOWN;

    let mut out: Vec<u8> = Vec::with_capacity(n_features * 160 + 1024);
    out.extend_from_slice(&MAGIC);

    // ---- header ----
    let mut fbb = FlatBufferBuilder::with_capacity(1024);
    {
        let name = blocks.first().map(|b| b.def.name.as_str()).unwrap_or("");
        let title = blocks.first().and_then(|b| b.def.title.as_deref());
        let name = fbb.create_string(name);
        let title = title.map(|t| fbb.create_string(t));
        let meta = fbb.create_string(&metadata(info, hits));
        let envelope = env[0].is_finite().then(|| fbb.create_vector(&env));
        let col_offs: Vec<Off> = cols
            .iter()
            .map(|c| {
                let n = fbb.create_string(&c.name);
                let start = fbb.start_table();
                fbb.push_slot_always(C_NAME, n);
                fbb.push_slot::<u8>(C_TYPE, c.ty, 0);
                fbb.push_slot::<bool>(C_NULLABLE, c.name != "id", true);
                fbb.end_table(start)
            })
            .collect();
        let columns = fbb.create_vector(&col_offs);
        let org = fbb.create_string("EPSG");
        let crs_off = {
            let start = fbb.start_table();
            fbb.push_slot_always(CRS_ORG, org);
            fbb.push_slot::<i32>(CRS_CODE, crs.epsg() as i32, 0);
            fbb.end_table(start)
        };
        let start = fbb.start_table();
        fbb.push_slot::<u64>(H_FEATURES_COUNT, n_features as u64, 0);
        if let Some(e) = envelope {
            fbb.push_slot_always(H_ENVELOPE, e);
        }
        fbb.push_slot_always(H_NAME, name);
        if let Some(t) = title {
            fbb.push_slot_always(H_TITLE, t);
        }
        fbb.push_slot_always(H_COLUMNS, columns);
        fbb.push_slot_always(H_CRS, crs_off);
        fbb.push_slot_always(H_METADATA, meta);
        fbb.push_slot_always::<u16>(H_INDEX_NODE_SIZE, 0);
        fbb.push_slot::<u8>(H_GEOMETRY_TYPE, header_type, 0);
        let h = fbb.end_table(start);
        fbb.finish_size_prefixed(h, None);
        out.extend_from_slice(fbb.finished_data());
    }
    if hits {
        return out;
    }

    // ---- features ----
    let mut s = Scratch::default();
    let mut id = String::new();
    for (b, map) in blocks.iter().zip(&maps) {
        let crs = &b.crs;
        for f in &b.result.features {
            fbb.reset();
            s.props.clear();
            id.clear();
            id.push_str(&b.def.name);
            id.push('.');
            id.push_str(&f.id);
            push_str_prop(&mut s.props, 0, &id);
            for (k, &i) in b.result.selected_fields.iter().enumerate() {
                let col = map[k];
                push_prop(&mut s, col, cols[col as usize].ty, f.prop(i));
            }
            let geom = match (&f.geometry, b.result.include_geometry) {
                (Some(g), true) => Some(build_geometry(&mut fbb, &mut s, g, crs, typed_geoms)),
                _ => None,
            };
            let props = fbb.create_vector(&s.props);
            let start = fbb.start_table();
            if let Some(g) = geom {
                fbb.push_slot_always(F_GEOMETRY, g);
            }
            fbb.push_slot_always(F_PROPERTIES, props);
            let root = fbb.end_table(start);
            fbb.finish_size_prefixed(root, None);
            out.extend_from_slice(fbb.finished_data());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use flatgeobuf::{FallibleStreamingIterator, FgbReader};
    use geozero::{ColumnValue, FeatureProperties, PropertyProcessor, ToWkt};
    use wfs_core::schema::GeometryDef;
    use wfs_core::{Feature, FeatureTypeDef, FieldDef, QueryResult};

    fn def(kind: GeometryKind) -> FeatureTypeDef {
        FeatureTypeDef::new(
            "obs",
            GeometryDef {
                name: "geom".into(),
                kind,
            },
            vec![
                FieldDef::new("name", FieldType::String),
                FieldDef::new("n", FieldType::Int),
                FieldDef::new("v", FieldType::Float),
                FieldDef::new("ok", FieldType::Bool),
                FieldDef::new("t", FieldType::DateTime),
            ],
        )
    }

    fn c(x: f64, y: f64) -> Coord {
        Coord { x, y }
    }

    fn feats() -> Vec<Feature> {
        vec![
            Feature::new(
                "1",
                Some(Geometry::Point(c(10.5, -3.25))),
                vec![
                    Value::Str("alpha".into()),
                    Value::Int(-7),
                    Value::Float(1.5),
                    Value::Bool(true),
                    Value::DateTime(1_700_000_000_000),
                ],
            ),
            Feature::new(
                "2",
                Some(Geometry::Polygon(vec![
                    vec![c(0., 0.), c(4., 0.), c(4., 4.), c(0., 0.)],
                    vec![c(1., 1.), c(2., 1.), c(2., 2.), c(1., 1.)],
                ])),
                vec![
                    Value::Null,
                    Value::Int(3),
                    Value::Null,
                    Value::Bool(false),
                    Value::Null,
                ],
            ),
            Feature::new(
                "3",
                Some(Geometry::MultiPolygon(vec![
                    vec![vec![c(0., 0.), c(1., 0.), c(1., 1.), c(0., 0.)]],
                    vec![vec![c(5., 5.), c(6., 5.), c(6., 6.), c(5., 5.)]],
                ])),
                vec![
                    Value::Str("é \"q\"".into()),
                    Value::Null,
                    Value::Null,
                    Value::Null,
                    Value::Null,
                ],
            ),
        ]
    }

    struct Props(Vec<(String, String)>);
    impl PropertyProcessor for Props {
        fn property(
            &mut self,
            _i: usize,
            n: &str,
            v: &ColumnValue,
        ) -> geozero::error::Result<bool> {
            self.0.push((n.to_string(), v.to_string()));
            Ok(false)
        }
    }

    #[test]
    fn roundtrip_with_reference_reader() {
        let d = def(GeometryKind::Geometry);
        let r = QueryResult {
            features: feats(),
            selected_fields: vec![0, 1, 2, 3, 4],
            include_geometry: true,
            ..Default::default()
        };
        let blocks = [Block {
            def: &d,
            result: &r,
            crs: Crs::wgs84_urn(),
        }];
        let info = CollectionInfo {
            number_matched: Some(42),
            number_returned: 3,
            time_stamp: "2026-01-01T00:00:00Z",
            next: Some("http://x/wfs?startIndex=3"),
            previous: None,
            schema_location: "",
        };
        let bytes = flatgeobuf_collection(&blocks, &info, false);
        assert_eq!(&bytes[..8], &MAGIC);
        let mut cur = std::io::Cursor::new(&bytes);
        let rd = FgbReader::open(&mut cur).unwrap();
        let h = rd.header();
        assert_eq!(h.features_count(), 3);
        assert_eq!(h.name(), Some("obs"));
        assert_eq!(h.crs().unwrap().code(), 4326);
        assert_eq!(h.index_node_size(), 0);
        assert_eq!(
            h.envelope().unwrap().iter().collect::<Vec<_>>(),
            vec![0., -3.25, 10.5, 6.]
        );
        let meta: serde_json::Value = serde_json::from_str(h.metadata().unwrap()).unwrap();
        assert_eq!(meta["numberMatched"], 42);
        assert_eq!(meta["next"], "http://x/wfs?startIndex=3");
        let cols: Vec<_> = h
            .columns()
            .unwrap()
            .iter()
            .map(|c| c.name().to_string())
            .collect();
        assert_eq!(cols, ["id", "name", "n", "v", "ok", "t"]);

        let mut it = rd.select_all_seq().unwrap();
        let mut seen = vec![];
        while let Some(f) = it.next().unwrap() {
            let mut p = Props(vec![]);
            f.process_properties(&mut p).unwrap();
            seen.push((p.0, f.to_wkt().unwrap()));
        }
        assert_eq!(seen.len(), 3);
        let kv = |v: &[(String, String)], k: &str| {
            v.iter().find(|(n, _)| n == k).map(|(_, x)| x.clone())
        };
        assert_eq!(kv(&seen[0].0, "id").as_deref(), Some("obs.1"));
        assert_eq!(kv(&seen[0].0, "name").as_deref(), Some("alpha"));
        assert_eq!(kv(&seen[0].0, "n").as_deref(), Some("-7"));
        assert_eq!(kv(&seen[0].0, "v").as_deref(), Some("1.5"));
        assert_eq!(kv(&seen[0].0, "ok").as_deref(), Some("true"));
        assert_eq!(kv(&seen[0].0, "t").as_deref(), Some("2023-11-14T22:13:20Z"));
        assert_eq!(seen[0].1, "POINT(10.5 -3.25)");
        assert_eq!(kv(&seen[1].0, "name"), None);
        assert_eq!(seen[1].1, "POLYGON((0 0,4 0,4 4,0 0),(1 1,2 1,2 2,1 1))");
        assert_eq!(kv(&seen[2].0, "name").as_deref(), Some("é \"q\""));
        assert_eq!(
            seen[2].1,
            "MULTIPOLYGON(((0 0,1 0,1 1,0 0)),((5 5,6 5,6 6,5 5)))"
        );
    }

    #[test]
    fn typed_header_and_hits() {
        let d = def(GeometryKind::Point);
        let r = QueryResult {
            features: vec![feats().remove(0)],
            selected_fields: vec![1],
            include_geometry: true,
            ..Default::default()
        };
        let blocks = [Block {
            def: &d,
            result: &r,
            crs: Crs::parse("EPSG:3857").unwrap(),
        }];
        let info = CollectionInfo {
            number_matched: None,
            number_returned: 1,
            time_stamp: "t",
            next: None,
            previous: None,
            schema_location: "",
        };
        let bytes = flatgeobuf_collection(&blocks, &info, false);
        let mut cur = std::io::Cursor::new(&bytes);
        let rd = FgbReader::open(&mut cur).unwrap();
        assert_eq!(rd.header().geometry_type(), flatgeobuf::GeometryType::Point);
        assert_eq!(rd.header().crs().unwrap().code(), 3857);
        let mut it = rd.select_all_seq().unwrap();
        let f = it.next().unwrap().unwrap();
        let x = f.geometry().unwrap().xy().unwrap().get(0);
        assert!((x - 1_168_854.65).abs() < 1.0, "{x}");

        let bytes = flatgeobuf_collection(&blocks, &info, true);
        let mut cur = std::io::Cursor::new(&bytes);
        let rd = FgbReader::open(&mut cur).unwrap();
        assert_eq!(rd.header().features_count(), 0);
        let meta: serde_json::Value =
            serde_json::from_str(rd.header().metadata().unwrap()).unwrap();
        assert_eq!(meta["numberMatched"], "unknown");
    }
}
