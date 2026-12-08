//! Feature encoders: GML 3.1.1, GML 3.2 and GeoJSON.
//!
//! Written by hand against a `String` buffer: no intermediate DOM, no per-value
//! allocations for numbers (itoa/ryu).

use wfs_core::crs::CrsCode;
use wfs_core::time::write_timestamp;
use wfs_core::{Coord, Crs, Feature, FeatureTypeDef, Geometry, QueryResult, Value};

use crate::xml::escape_into;

/// GML dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gml {
    V311,
    V32,
}

impl Gml {
    pub fn ns(self) -> &'static str {
        match self {
            Gml::V311 => crate::xml::NS_GML,
            Gml::V32 => crate::xml::NS_GML32,
        }
    }
}

#[inline]
pub fn push_f64(out: &mut String, v: f64) {
    if v.is_finite() {
        if v.fract() == 0.0 && v.abs() < 1e15 {
            out.push_str(itoa::Buffer::new().format(v as i64));
        } else {
            out.push_str(ryu::Buffer::new().format_finite(v));
        }
    } else {
        out.push_str("NaN");
    }
}

#[inline]
fn push_coord(out: &mut String, c: Coord, crs: &Crs) {
    let c = crs.from_wgs84(c);
    push_f64(out, c.x);
    out.push(' ');
    push_f64(out, c.y);
}

fn push_pos_list(out: &mut String, cs: &[Coord], crs: &Crs) {
    for (i, c) in cs.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        push_coord(out, *c, crs);
    }
}

/// Write a GML geometry element. `gid` is used for mandatory gml:id in GML 3.2.
pub fn write_gml_geometry(
    out: &mut String,
    g: &Geometry,
    crs: &Crs,
    gml: Gml,
    gid: &str,
    with_srs: bool,
) {
    let mut n = 0usize;
    let mut open = |out: &mut String, tag: &str, top: bool| {
        out.push_str("<gml:");
        out.push_str(tag);
        if gml == Gml::V32 {
            out.push_str(" gml:id=\"");
            escape_into(out, gid);
            if n > 0 {
                out.push('.');
                out.push_str(itoa::Buffer::new().format(n));
            }
            out.push('"');
            n += 1;
        }
        if top && with_srs {
            out.push_str(" srsName=\"");
            escape_into(out, &crs.uri);
            out.push_str("\" srsDimension=\"2\"");
        }
        out.push('>');
    };
    fn ring(out: &mut String, tag: &str, r: &[Coord], crs: &Crs) {
        out.push_str("<gml:");
        out.push_str(tag);
        out.push_str("><gml:LinearRing><gml:posList>");
        push_pos_list(out, r, crs);
        out.push_str("</gml:posList></gml:LinearRing></gml:");
        out.push_str(tag);
        out.push('>');
    }
    let poly_body = |out: &mut String, rs: &[Vec<Coord>]| {
        for (i, r) in rs.iter().enumerate() {
            ring(out, if i == 0 { "exterior" } else { "interior" }, r, crs);
        }
    };
    match g {
        Geometry::Point(c) => {
            open(out, "Point", true);
            out.push_str("<gml:pos>");
            push_coord(out, *c, crs);
            out.push_str("</gml:pos></gml:Point>");
        }
        Geometry::LineString(cs) => {
            open(out, "LineString", true);
            out.push_str("<gml:posList>");
            push_pos_list(out, cs, crs);
            out.push_str("</gml:posList></gml:LineString>");
        }
        Geometry::Polygon(rs) => {
            open(out, "Polygon", true);
            poly_body(out, rs);
            out.push_str("</gml:Polygon>");
        }
        Geometry::MultiPoint(cs) => {
            open(out, "MultiPoint", true);
            for c in cs {
                out.push_str("<gml:pointMember>");
                open(out, "Point", false);
                out.push_str("<gml:pos>");
                push_coord(out, *c, crs);
                out.push_str("</gml:pos></gml:Point></gml:pointMember>");
            }
            out.push_str("</gml:MultiPoint>");
        }
        Geometry::MultiLineString(ls) => {
            open(out, "MultiCurve", true);
            for l in ls {
                out.push_str("<gml:curveMember>");
                open(out, "LineString", false);
                out.push_str("<gml:posList>");
                push_pos_list(out, l, crs);
                out.push_str("</gml:posList></gml:LineString></gml:curveMember>");
            }
            out.push_str("</gml:MultiCurve>");
        }
        Geometry::MultiPolygon(ps) => {
            open(out, "MultiSurface", true);
            for p in ps {
                out.push_str("<gml:surfaceMember>");
                open(out, "Polygon", false);
                poly_body(out, p);
                out.push_str("</gml:Polygon></gml:surfaceMember>");
            }
            out.push_str("</gml:MultiSurface>");
        }
    }
}

/// Write a scalar value as XML text.
#[inline]
pub fn write_value_xml(out: &mut String, v: &Value) {
    match v {
        Value::Null => {}
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Int(i) => out.push_str(itoa::Buffer::new().format(*i)),
        Value::Float(f) => push_f64(out, *f),
        Value::Str(s) => escape_into(out, s),
        Value::DateTime(t) => write_timestamp(out, *t),
    }
}

/// Write one feature element.
#[allow(clippy::too_many_arguments)]
pub fn write_gml_feature(
    out: &mut String,
    prefix: &str,
    def: &FeatureTypeDef,
    f: &Feature,
    selected: &[usize],
    include_geometry: bool,
    crs: &Crs,
    gml: Gml,
    extra_ns: &str,
) {
    out.push('<');
    out.push_str(prefix);
    out.push(':');
    out.push_str(&def.name);
    out.push_str(extra_ns);
    out.push_str(" gml:id=\"");
    escape_into(out, &def.name);
    out.push('.');
    escape_into(out, &f.id);
    out.push_str("\">");
    if include_geometry && let Some(g) = &f.geometry {
        out.push('<');
        out.push_str(prefix);
        out.push(':');
        out.push_str(&def.geometry.name);
        out.push('>');
        let mut gid = String::with_capacity(def.name.len() + f.id.len() + 8);
        gid.push_str(&def.name);
        gid.push('.');
        gid.push_str(&f.id);
        gid.push_str(".geom");
        write_gml_geometry(out, g, crs, gml, &gid, true);
        out.push_str("</");
        out.push_str(prefix);
        out.push(':');
        out.push_str(&def.geometry.name);
        out.push('>');
    }
    for &i in selected {
        let v = f.prop(i);
        if v.is_null() {
            continue;
        }
        let name = &def.fields[i].name;
        out.push('<');
        out.push_str(prefix);
        out.push(':');
        out.push_str(name);
        out.push('>');
        write_value_xml(out, v);
        out.push_str("</");
        out.push_str(prefix);
        out.push(':');
        out.push_str(name);
        out.push('>');
    }
    out.push_str("</");
    out.push_str(prefix);
    out.push(':');
    out.push_str(&def.name);
    out.push('>');
}

/// One query's worth of results to encode.
pub struct Block<'a> {
    pub def: &'a FeatureTypeDef,
    pub result: &'a QueryResult,
    pub crs: Crs,
}

/// Paging/collection metadata.
pub struct CollectionInfo<'a> {
    pub number_matched: Option<u64>,
    pub number_returned: u64,
    pub time_stamp: &'a str,
    pub next: Option<&'a str>,
    pub previous: Option<&'a str>,
    /// `xsi:schemaLocation` value.
    pub schema_location: &'a str,
}

/// WFS 1.1.0 `wfs:FeatureCollection` (GML 3.1.1).
pub fn gml311_collection(
    prefix: &str,
    ns_uri: &str,
    blocks: &[Block],
    info: &CollectionInfo,
    hits: bool,
) -> String {
    let est: usize = blocks
        .iter()
        .map(|b| b.result.features.len())
        .sum::<usize>()
        * 400
        + 1024;
    let mut out = String::with_capacity(est);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<wfs:FeatureCollection xmlns:wfs=\"http://www.opengis.net/wfs\" xmlns:gml=\"http://www.opengis.net/gml\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:");
    out.push_str(prefix);
    out.push_str("=\"");
    escape_into(&mut out, ns_uri);
    out.push_str("\" numberOfFeatures=\"");
    let n = if hits {
        info.number_matched.unwrap_or(0)
    } else {
        info.number_returned
    };
    out.push_str(itoa::Buffer::new().format(n));
    out.push_str("\" timeStamp=\"");
    out.push_str(info.time_stamp);
    out.push_str("\" xsi:schemaLocation=\"");
    escape_into(&mut out, info.schema_location);
    out.push_str("\">");
    if !hits {
        for b in blocks {
            for f in &b.result.features {
                out.push_str("<gml:featureMember>");
                write_gml_feature(
                    &mut out,
                    prefix,
                    b.def,
                    f,
                    &b.result.selected_fields,
                    b.result.include_geometry,
                    &b.crs,
                    Gml::V311,
                    "",
                );
                out.push_str("</gml:featureMember>");
            }
        }
    }
    out.push_str("</wfs:FeatureCollection>\n");
    out
}

fn push_matched(out: &mut String, m: Option<u64>) {
    match m {
        Some(n) => out.push_str(itoa::Buffer::new().format(n)),
        None => out.push_str("unknown"),
    }
}

/// WFS 2.0 `wfs:FeatureCollection` (GML 3.2). Multiple queries produce nested collections.
pub fn gml32_collection(
    prefix: &str,
    ns_uri: &str,
    blocks: &[Block],
    info: &CollectionInfo,
    hits: bool,
) -> String {
    let est: usize = blocks
        .iter()
        .map(|b| b.result.features.len())
        .sum::<usize>()
        * 450
        + 1024;
    let mut out = String::with_capacity(est);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<wfs:FeatureCollection xmlns:wfs=\"http://www.opengis.net/wfs/2.0\" xmlns:gml=\"http://www.opengis.net/gml/3.2\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:");
    out.push_str(prefix);
    out.push_str("=\"");
    escape_into(&mut out, ns_uri);
    out.push_str("\" numberMatched=\"");
    push_matched(&mut out, info.number_matched);
    out.push_str("\" numberReturned=\"");
    out.push_str(itoa::Buffer::new().format(if hits { 0 } else { info.number_returned }));
    out.push_str("\" timeStamp=\"");
    out.push_str(info.time_stamp);
    out.push('"');
    if let Some(n) = info.next {
        out.push_str(" next=\"");
        escape_into(&mut out, n);
        out.push('"');
    }
    if let Some(p) = info.previous {
        out.push_str(" previous=\"");
        escape_into(&mut out, p);
        out.push('"');
    }
    out.push_str(" xsi:schemaLocation=\"");
    escape_into(&mut out, info.schema_location);
    out.push_str("\">");
    if !hits {
        let nested = blocks.len() > 1;
        for b in blocks {
            if nested {
                out.push_str("<wfs:member><wfs:FeatureCollection numberMatched=\"");
                push_matched(&mut out, b.result.number_matched);
                out.push_str("\" numberReturned=\"");
                out.push_str(itoa::Buffer::new().format(b.result.features.len()));
                out.push_str("\" timeStamp=\"");
                out.push_str(info.time_stamp);
                out.push_str("\">");
            }
            for f in &b.result.features {
                out.push_str("<wfs:member>");
                write_gml_feature(
                    &mut out,
                    prefix,
                    b.def,
                    f,
                    &b.result.selected_fields,
                    b.result.include_geometry,
                    &b.crs,
                    Gml::V32,
                    "",
                );
                out.push_str("</wfs:member>");
            }
            if nested {
                out.push_str("</wfs:FeatureCollection></wfs:member>");
            }
        }
    }
    out.push_str("</wfs:FeatureCollection>\n");
    out
}

/// A single standalone feature (GetFeatureById response).
pub fn gml_standalone_feature(prefix: &str, ns_uri: &str, block: &Block, gml: Gml) -> String {
    let mut out = String::with_capacity(2048);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let mut ns = String::new();
    ns.push_str(" xmlns:gml=\"");
    ns.push_str(gml.ns());
    ns.push_str("\" xmlns:");
    ns.push_str(prefix);
    ns.push_str("=\"");
    escape_into(&mut ns, ns_uri);
    ns.push('"');
    if let Some(f) = block.result.features.first() {
        write_gml_feature(
            &mut out,
            prefix,
            block.def,
            f,
            &block.result.selected_fields,
            block.result.include_geometry,
            &block.crs,
            gml,
            &ns,
        );
    }
    out.push('\n');
    out
}

// ---- GeoJSON ----------------------------------------------------------------------------

#[inline]
pub fn json_str(out: &mut String, s: &str) {
    out.push('"');
    if !s.bytes().any(|b| b == b'"' || b == b'\\' || b < 0x20) {
        out.push_str(s);
    } else {
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    out.push_str(&format!("\\u{:04x}", c as u32));
                }
                c => out.push(c),
            }
        }
    }
    out.push('"');
}

#[inline]
fn json_coord(out: &mut String, c: Coord, crs: &Crs) {
    // GeoJSON is always x/y (lon/lat) regardless of the CRS axis order.
    let c = match crs.code {
        CrsCode::Wgs84 => c,
        CrsCode::WebMercator => crs.from_wgs84(c),
    };
    out.push('[');
    push_f64(out, c.x);
    out.push(',');
    push_f64(out, c.y);
    out.push(']');
}

fn json_line(out: &mut String, cs: &[Coord], crs: &Crs) {
    out.push('[');
    for (i, c) in cs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json_coord(out, *c, crs);
    }
    out.push(']');
}

fn json_rings(out: &mut String, rs: &[Vec<Coord>], crs: &Crs) {
    out.push('[');
    for (i, r) in rs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json_line(out, r, crs);
    }
    out.push(']');
}

pub fn write_geojson_geometry(out: &mut String, g: &Geometry, crs: &Crs) {
    match g {
        Geometry::Point(c) => {
            out.push_str("{\"type\":\"Point\",\"coordinates\":");
            json_coord(out, *c, crs);
        }
        Geometry::LineString(cs) => {
            out.push_str("{\"type\":\"LineString\",\"coordinates\":");
            json_line(out, cs, crs);
        }
        Geometry::Polygon(rs) => {
            out.push_str("{\"type\":\"Polygon\",\"coordinates\":");
            json_rings(out, rs, crs);
        }
        Geometry::MultiPoint(cs) => {
            out.push_str("{\"type\":\"MultiPoint\",\"coordinates\":");
            json_line(out, cs, crs);
        }
        Geometry::MultiLineString(ls) => {
            out.push_str("{\"type\":\"MultiLineString\",\"coordinates\":");
            json_rings(out, ls, crs);
        }
        Geometry::MultiPolygon(ps) => {
            out.push_str("{\"type\":\"MultiPolygon\",\"coordinates\":[");
            for (i, p) in ps.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_rings(out, p, crs);
            }
            out.push(']');
        }
    }
    out.push('}');
}

#[inline]
fn json_value(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Int(i) => out.push_str(itoa::Buffer::new().format(*i)),
        Value::Float(f) if f.is_finite() => push_f64(out, *f),
        Value::Float(_) => out.push_str("null"),
        Value::Str(s) => json_str(out, s),
        Value::DateTime(t) => {
            out.push('"');
            write_timestamp(out, *t);
            out.push('"');
        }
    }
}

pub fn write_geojson_feature(
    out: &mut String,
    def: &FeatureTypeDef,
    f: &Feature,
    selected: &[usize],
    include_geometry: bool,
    crs: &Crs,
) {
    out.push_str("{\"type\":\"Feature\",\"id\":\"");
    // ids are plain tokens in practice; escape defensively.
    let mut idbuf = String::with_capacity(def.name.len() + f.id.len() + 1);
    idbuf.push_str(&def.name);
    idbuf.push('.');
    idbuf.push_str(&f.id);
    let mut tmp = String::new();
    json_str(&mut tmp, &idbuf);
    out.push_str(&tmp[1..tmp.len() - 1]);
    out.push_str("\",\"geometry\":");
    match (&f.geometry, include_geometry) {
        (Some(g), true) => write_geojson_geometry(out, g, crs),
        _ => out.push_str("null"),
    }
    out.push_str(",\"properties\":{");
    let mut first = true;
    for &i in selected {
        if !first {
            out.push(',');
        }
        first = false;
        json_str(out, &def.fields[i].name);
        out.push(':');
        json_value(out, f.prop(i));
    }
    out.push_str("}}");
}

/// GeoJSON FeatureCollection with WFS paging members.
pub fn geojson_collection(blocks: &[Block], info: &CollectionInfo, hits: bool) -> String {
    let est: usize = blocks
        .iter()
        .map(|b| b.result.features.len())
        .sum::<usize>()
        * 300
        + 512;
    let mut out = String::with_capacity(est);
    out.push_str("{\"type\":\"FeatureCollection\",\"features\":[");
    let mut first = true;
    if !hits {
        for b in blocks {
            for f in &b.result.features {
                if !first {
                    out.push(',');
                }
                first = false;
                write_geojson_feature(
                    &mut out,
                    b.def,
                    f,
                    &b.result.selected_fields,
                    b.result.include_geometry,
                    &b.crs,
                );
            }
        }
    }
    out.push_str("],\"totalFeatures\":");
    match info.number_matched {
        Some(n) => out.push_str(itoa::Buffer::new().format(n)),
        None => out.push_str("\"unknown\""),
    }
    out.push_str(",\"numberMatched\":");
    match info.number_matched {
        Some(n) => out.push_str(itoa::Buffer::new().format(n)),
        None => out.push_str("\"unknown\""),
    }
    out.push_str(",\"numberReturned\":");
    out.push_str(itoa::Buffer::new().format(if hits { 0 } else { info.number_returned }));
    out.push_str(",\"timeStamp\":\"");
    out.push_str(info.time_stamp);
    out.push('"');
    if let Some(b) = blocks.first()
        && b.crs.code == CrsCode::WebMercator
    {
        out.push_str(
            ",\"crs\":{\"type\":\"name\",\"properties\":{\"name\":\"urn:ogc:def:crs:EPSG::3857\"}}",
        );
    }
    if info.next.is_some() || info.previous.is_some() {
        out.push_str(",\"links\":[");
        let mut first = true;
        for (rel, href) in [("next", info.next), ("previous", info.previous)] {
            if let Some(h) = href {
                if !first {
                    out.push(',');
                }
                first = false;
                out.push_str("{\"rel\":\"");
                out.push_str(rel);
                out.push_str("\",\"type\":\"application/json\",\"href\":");
                json_str(&mut out, h);
                out.push('}');
            }
        }
        out.push(']');
    }
    out.push_str("}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use wfs_core::schema::GeometryDef;
    use wfs_core::{FieldDef, FieldType};

    fn sample() -> (FeatureTypeDef, QueryResult) {
        let mut d = FeatureTypeDef::new(
            "obs",
            GeometryDef::default(),
            vec![
                FieldDef::new("name", FieldType::String),
                FieldDef::new("t", FieldType::DateTime),
                FieldDef::new("v", FieldType::Float),
            ],
        );
        d.finalize().unwrap();
        let f = Feature::new(
            "1",
            Some(Geometry::Point(Coord::new(2.5, 48.75))),
            vec![
                Value::Str("a<b \"q\"".into()),
                Value::DateTime(1000),
                Value::Float(1.5),
            ],
        );
        let r = QueryResult {
            features: vec![f],
            number_matched: Some(10),
            selected_fields: vec![0, 1, 2],
            include_geometry: true,
        };
        (d, r)
    }

    #[test]
    fn gml32_output() {
        let (d, r) = sample();
        let blocks = [Block {
            def: &d,
            result: &r,
            crs: Crs::wgs84_uri(),
        }];
        let info = CollectionInfo {
            number_matched: Some(10),
            number_returned: 1,
            time_stamp: "2024-01-01T00:00:00Z",
            next: Some("http://x/?a=1&b=2"),
            previous: None,
            schema_location: "s",
        };
        let x = gml32_collection("ns", "http://ns", &blocks, &info, false);
        assert!(x.contains("numberMatched=\"10\" numberReturned=\"1\""));
        assert!(x.contains("<gml:Point gml:id=\"obs.1.geom\" srsName=\"http://www.opengis.net/def/crs/EPSG/0/4326\" srsDimension=\"2\"><gml:pos>48.75 2.5</gml:pos>"));
        assert!(x.contains("<ns:name>a&lt;b &quot;q&quot;</ns:name>"));
        assert!(x.contains("next=\"http://x/?a=1&amp;b=2\""));
        assert!(x.contains("<ns:t>1970-01-01T00:00:01Z</ns:t>"));
        crate::xml::parse(x.as_bytes()).expect("well-formed");
    }

    #[test]
    fn geojson_output_is_valid_json() {
        let (d, r) = sample();
        let blocks = [Block {
            def: &d,
            result: &r,
            crs: Crs::crs84(),
        }];
        let info = CollectionInfo {
            number_matched: None,
            number_returned: 1,
            time_stamp: "2024-01-01T00:00:00Z",
            next: None,
            previous: None,
            schema_location: "",
        };
        let j = geojson_collection(&blocks, &info, false);
        let v: serde_json::Value = serde_json::from_str(&j).unwrap();
        assert_eq!(v["features"][0]["geometry"]["coordinates"][0], 2.5);
        assert_eq!(v["features"][0]["properties"]["name"], "a<b \"q\"");
        assert_eq!(v["numberMatched"], "unknown");
    }

    #[test]
    fn gml311_polygon() {
        let mut out = String::new();
        let g = Geometry::Polygon(vec![vec![
            Coord::new(0.0, 0.0),
            Coord::new(1.0, 0.0),
            Coord::new(1.0, 1.0),
            Coord::new(0.0, 0.0),
        ]]);
        write_gml_geometry(&mut out, &g, &Crs::wgs84_lonlat(), Gml::V311, "x", true);
        assert_eq!(
            out,
            "<gml:Polygon srsName=\"EPSG:4326\" srsDimension=\"2\"><gml:exterior><gml:LinearRing><gml:posList>0 0 1 0 1 1 0 0</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon>"
        );
    }
}
