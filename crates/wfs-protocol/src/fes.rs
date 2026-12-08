//! OGC Filter Encoding 1.1 / FES 2.0 and GML (2, 3.1.1, 3.2) geometry parsing.

use wfs_core::filter::TemporalValue;
use wfs_core::time::parse_timestamp;
use wfs_core::{CmpOp, Coord, Crs, Envelope, Filter, Geometry, SortBy, SpatialOp, TemporalOp};

use crate::error::WfsError;
use crate::xml::Element;

fn bad(msg: impl Into<String>) -> WfsError {
    WfsError::invalid("filter", msg)
}

/// Parse a timestamp, tolerating a `+` offset that was decoded to a space.
pub fn parse_time(s: &str) -> Option<i64> {
    parse_timestamp(s).or_else(|| {
        let t = s.trim();
        if let Some(pos) = t.rfind(' ')
            && pos > 10
        {
            let mut fixed = t.to_string();
            fixed.replace_range(pos..pos + 1, "+");
            return parse_timestamp(&fixed);
        }
        None
    })
}

/// Parse a `Filter` element (ogc: or fes:).
pub fn parse_filter(el: &Element, default_crs: &Crs) -> Result<Filter, WfsError> {
    if el.name != "Filter" {
        return Err(bad(format!("expected Filter element, found '{}'", el.name)));
    }
    let preds = &el.children;
    if preds.is_empty() {
        return Err(bad("empty Filter"));
    }
    // Multiple identifier elements form one id filter.
    if preds
        .iter()
        .all(|p| matches!(p.name.as_str(), "FeatureId" | "GmlObjectId" | "ResourceId"))
    {
        let mut ids = Vec::new();
        for p in preds {
            let id = p
                .attr("rid")
                .or_else(|| p.attr("fid"))
                .or_else(|| {
                    p.attrs
                        .iter()
                        .find(|(_, n, _)| n == "id")
                        .map(|(_, _, v)| v.as_str())
                })
                .ok_or_else(|| bad(format!("{} without identifier", p.name)))?;
            ids.push(id.to_string());
        }
        return Ok(Filter::ResourceId(ids));
    }
    if preds.len() > 1 {
        return Err(bad("a Filter must contain exactly one predicate"));
    }
    parse_predicate(&preds[0], default_crs)
}

fn value_ref(el: &Element) -> Option<String> {
    el.children
        .iter()
        .find(|c| c.name == "ValueReference" || c.name == "PropertyName")
        .map(|c| c.deep_text())
}

fn literal(el: &Element) -> Option<&Element> {
    el.children.iter().find(|c| c.name == "Literal")
}

fn match_case(el: &Element) -> bool {
    !matches!(
        el.attr("matchCase")
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref(),
        Some("false") | Some("0")
    )
}

fn parse_predicate(el: &Element, crs: &Crs) -> Result<Filter, WfsError> {
    let name = el.name.as_str();
    let cmp = |op: CmpOp| -> Result<Filter, WfsError> {
        // Either `prop op literal` or `literal op prop`.
        let first = el
            .children
            .first()
            .ok_or_else(|| bad(format!("{name} without operands")))?;
        let prop = value_ref(el)
            .ok_or_else(|| bad(format!("{name} requires a ValueReference/PropertyName")))?;
        let lit = literal(el).ok_or_else(|| bad(format!("{name} requires a Literal")))?;
        let op = if first.name == "Literal" {
            op.flipped()
        } else {
            op
        };
        Ok(Filter::Compare {
            property: prop,
            op,
            literal: lit.deep_text(),
            match_case: match_case(el),
        })
    };
    Ok(match name {
        "And" | "Or" => {
            if el.children.is_empty() {
                return Err(bad(format!("{name} requires operands")));
            }
            let v = el
                .children
                .iter()
                .map(|c| parse_predicate(c, crs))
                .collect::<Result<Vec<_>, _>>()?;
            if name == "And" {
                Filter::And(v)
            } else {
                Filter::Or(v)
            }
        }
        "Not" => {
            let c = el
                .children
                .first()
                .ok_or_else(|| bad("Not requires an operand"))?;
            Filter::Not(Box::new(parse_predicate(c, crs)?))
        }
        "PropertyIsEqualTo" => cmp(CmpOp::Eq)?,
        "PropertyIsNotEqualTo" => cmp(CmpOp::Ne)?,
        "PropertyIsLessThan" => cmp(CmpOp::Lt)?,
        "PropertyIsLessThanOrEqualTo" => cmp(CmpOp::Le)?,
        "PropertyIsGreaterThan" => cmp(CmpOp::Gt)?,
        "PropertyIsGreaterThanOrEqualTo" => cmp(CmpOp::Ge)?,
        "PropertyIsLike" => {
            let prop = value_ref(el).ok_or_else(|| bad("PropertyIsLike requires a property"))?;
            let lit = literal(el).ok_or_else(|| bad("PropertyIsLike requires a Literal"))?;
            let ch = |a: &str, d: char| el.attr(a).and_then(|s| s.chars().next()).unwrap_or(d);
            Filter::Like {
                property: prop,
                pattern: lit.deep_text(),
                wildcard: ch("wildCard", '*'),
                single_char: ch("singleChar", '.'),
                escape: el
                    .attr("escapeChar")
                    .or_else(|| el.attr("escape"))
                    .and_then(|s| s.chars().next())
                    .unwrap_or('!'),
                match_case: match_case(el),
            }
        }
        "PropertyIsNull" | "PropertyIsNil" => Filter::IsNull {
            property: value_ref(el).ok_or_else(|| bad(format!("{name} requires a property")))?,
        },
        "PropertyIsBetween" => {
            let prop = value_ref(el).ok_or_else(|| bad("PropertyIsBetween requires a property"))?;
            let bound = |n: &str| -> Result<String, WfsError> {
                let b = el
                    .child(n)
                    .ok_or_else(|| bad(format!("PropertyIsBetween requires {n}")))?;
                Ok(literal(b)
                    .map(|l| l.deep_text())
                    .unwrap_or_else(|| b.deep_text()))
            };
            Filter::Between {
                property: prop,
                lower: bound("LowerBoundary")?,
                upper: bound("UpperBoundary")?,
            }
        }
        "BBOX" | "Intersects" | "Disjoint" | "Within" | "Contains" | "Equals" | "DWithin"
        | "Beyond" => {
            let op = match name {
                "BBOX" => SpatialOp::BBox,
                "Intersects" => SpatialOp::Intersects,
                "Disjoint" => SpatialOp::Disjoint,
                "Within" => SpatialOp::Within,
                "Contains" => SpatialOp::Contains,
                "Equals" => SpatialOp::Equals,
                "DWithin" => SpatialOp::DWithin,
                _ => SpatialOp::Beyond,
            };
            let gel = el
                .children
                .iter()
                .find(|c| {
                    !matches!(
                        c.name.as_str(),
                        "ValueReference" | "PropertyName" | "Distance"
                    )
                })
                .ok_or_else(|| bad(format!("{name} requires a geometry operand")))?;
            let geometry = parse_gml_geometry(gel, crs)?;
            let distance = if matches!(op, SpatialOp::DWithin | SpatialOp::Beyond) {
                let d = el
                    .child("Distance")
                    .ok_or_else(|| bad(format!("{name} requires Distance")))?;
                let v: f64 = d
                    .deep_text()
                    .parse()
                    .map_err(|_| bad("Distance must be numeric"))?;
                let units = d.attr("uom").or_else(|| d.attr("units")).unwrap_or("m");
                Some(
                    v * meters_per_unit(units)
                        .ok_or_else(|| bad(format!("unsupported distance unit '{units}'")))?,
                )
            } else {
                None
            };
            Filter::Spatial {
                op,
                property: value_ref(el),
                geometry,
                distance,
            }
        }
        "After" | "Before" | "During" | "TEquals" | "AnyInteracts" => {
            let op = match name {
                "After" => TemporalOp::After,
                "Before" => TemporalOp::Before,
                "During" => TemporalOp::During,
                "TEquals" => TemporalOp::TEquals,
                _ => TemporalOp::AnyInteracts,
            };
            let prop =
                value_ref(el).ok_or_else(|| bad(format!("{name} requires a ValueReference")))?;
            let tel = el
                .children
                .iter()
                .find(|c| !matches!(c.name.as_str(), "ValueReference" | "PropertyName"))
                .ok_or_else(|| bad(format!("{name} requires a temporal operand")))?;
            Filter::Temporal {
                op,
                property: prop,
                value: parse_temporal(tel)?,
            }
        }
        "FeatureId" | "GmlObjectId" | "ResourceId" => {
            let id = el
                .attr("rid")
                .or_else(|| el.attr("fid"))
                .or_else(|| el.attr("id"))
                .ok_or_else(|| bad(format!("{name} without identifier")))?;
            Filter::ResourceId(vec![id.to_string()])
        }
        other => {
            return Err(WfsError::new(
                crate::error::ExceptionCode::InvalidParameterValue,
                Some("filter"),
                format!("unsupported filter operator '{other}'"),
            ));
        }
    })
}

fn meters_per_unit(u: &str) -> Option<f64> {
    let l = u.trim().to_ascii_lowercase();
    let tail = l.rsplit([':', '#', '/']).next().unwrap_or(&l);
    Some(match tail {
        "m" | "meter" | "meters" | "metre" | "metres" | "9001" | "" => 1.0,
        "km" | "kilometer" | "kilometers" | "kilometre" | "kilometres" | "9036" => 1000.0,
        "mi" | "mile" | "miles" | "statute_mile" | "9093" => 1609.344,
        "nmi" | "nautical_mile" | "9030" => 1852.0,
        "ft" | "foot" | "feet" | "9002" => 0.3048,
        "deg" | "degree" | "degrees" | "9102" => 111_195.08,
        _ => return None,
    })
}

/// Parse a gml:TimeInstant / gml:TimePeriod (or a bare literal).
pub fn parse_temporal(el: &Element) -> Result<TemporalValue, WfsError> {
    let t = |s: &str| parse_time(s).ok_or_else(|| bad(format!("invalid time '{s}'")));
    match el.name.as_str() {
        "TimeInstant" => {
            let pos = el
                .child("timePosition")
                .map(|p| p.deep_text())
                .unwrap_or_else(|| el.deep_text());
            Ok(TemporalValue::Instant(t(&pos)?))
        }
        "TimePeriod" => {
            let get = |pos_name: &str, wrap: &str| -> Option<String> {
                el.child(pos_name).map(|p| p.deep_text()).or_else(|| {
                    el.child(wrap)
                        .and_then(|w| w.child("TimeInstant"))
                        .and_then(|i| i.child("timePosition"))
                        .map(|p| p.deep_text())
                })
            };
            let b = get("beginPosition", "begin").ok_or_else(|| bad("TimePeriod without begin"))?;
            let e = get("endPosition", "end").ok_or_else(|| bad("TimePeriod without end"))?;
            Ok(TemporalValue::Period(t(&b)?, t(&e)?))
        }
        "Literal" => {
            if let Some(c) = el.children.first() {
                return parse_temporal(c);
            }
            Ok(TemporalValue::Instant(t(&el.deep_text())?))
        }
        other => Err(bad(format!("unsupported temporal operand '{other}'"))),
    }
}

fn parse_numbers(s: &str) -> Result<Vec<f64>, WfsError> {
    s.split_whitespace()
        .map(|t| {
            t.parse::<f64>()
                .map_err(|_| bad(format!("invalid coordinate '{t}'")))
        })
        .collect()
}

fn pairs(nums: &[f64], dim: usize) -> Vec<Coord> {
    nums.chunks(dim.max(2))
        .filter(|c| c.len() >= 2)
        .map(|c| Coord::new(c[0], c[1]))
        .collect()
}

/// GML2 `coordinates` text: tuples separated by whitespace, ordinates by commas.
fn parse_coordinates(el: &Element) -> Result<Vec<Coord>, WfsError> {
    let cs = el.attr("cs").unwrap_or(",");
    let ts = el.attr("ts");
    let text = el.deep_text();
    let tuples: Vec<&str> = match ts {
        Some(t) if t.trim().is_empty() => text.split_whitespace().collect(),
        Some(t) => text.split(t).collect(),
        None => text.split_whitespace().collect(),
    };
    tuples
        .into_iter()
        .filter(|t| !t.trim().is_empty())
        .map(|t| {
            let mut it = t.split(cs).map(|x| x.trim().parse::<f64>());
            match (it.next(), it.next()) {
                (Some(Ok(x)), Some(Ok(y))) => Ok(Coord::new(x, y)),
                _ => Err(bad(format!("invalid coordinate tuple '{t}'"))),
            }
        })
        .collect()
}

fn coord_list(el: &Element) -> Result<Vec<Coord>, WfsError> {
    let dim = el
        .attr("srsDimension")
        .and_then(|d| d.parse().ok())
        .unwrap_or(2usize);
    if let Some(pl) = el.child("posList") {
        let d = pl
            .attr("srsDimension")
            .and_then(|d| d.parse().ok())
            .unwrap_or(dim);
        return Ok(pairs(&parse_numbers(&pl.deep_text())?, d));
    }
    if let Some(c) = el.child("coordinates") {
        return parse_coordinates(c);
    }
    let mut out = Vec::new();
    for p in el
        .children
        .iter()
        .filter(|c| c.name == "pos" || c.name == "coord")
    {
        if p.name == "pos" {
            let n = parse_numbers(&p.deep_text())?;
            if n.len() < 2 {
                return Err(bad("gml:pos needs at least 2 ordinates"));
            }
            out.push(Coord::new(n[0], n[1]));
        } else {
            let x = p.child("X").map(|e| e.deep_text()).unwrap_or_default();
            let y = p.child("Y").map(|e| e.deep_text()).unwrap_or_default();
            out.push(Coord::new(
                x.parse().map_err(|_| bad("bad X"))?,
                y.parse().map_err(|_| bad("bad Y"))?,
            ));
        }
    }
    for p in el
        .children
        .iter()
        .filter(|c| c.name == "pointProperty" || c.name == "pointRep")
    {
        if let Some(pt) = p.child("Point") {
            out.extend(coord_list(pt)?);
        }
    }
    Ok(out)
}

fn ring(el: &Element) -> Result<Vec<Coord>, WfsError> {
    let lr = el
        .child("LinearRing")
        .ok_or_else(|| bad("expected LinearRing"))?;
    coord_list(lr)
}

/// Parse a GML geometry element into internal lon/lat, honouring `srsName` (falling
/// back to `default_crs`) for axis order and reprojection.
pub fn parse_gml_geometry(el: &Element, default_crs: &Crs) -> Result<Geometry, WfsError> {
    let crs = match el.attr("srsName") {
        Some(s) if !s.trim().is_empty() => {
            Crs::parse(s).ok_or_else(|| bad(format!("unsupported srsName '{s}'")))?
        }
        _ => default_crs.clone(),
    };
    let mut g = parse_gml_raw(el, &crs)?;
    crs.geometry_to_wgs84(&mut g);
    Ok(g)
}

fn parse_gml_raw(el: &Element, crs: &Crs) -> Result<Geometry, WfsError> {
    // Children of multi-geometries may carry their own srsName; nested parse handles it
    // by converting to the parent CRS-less representation (we only support one CRS per geometry).
    let _ = crs;
    Ok(match el.name.as_str() {
        "Envelope" => {
            let lo = el
                .child("lowerCorner")
                .map(|c| parse_numbers(&c.deep_text()))
                .transpose()?;
            let hi = el
                .child("upperCorner")
                .map(|c| parse_numbers(&c.deep_text()))
                .transpose()?;
            let (lo, hi) = match (lo, hi) {
                (Some(l), Some(h)) if l.len() >= 2 && h.len() >= 2 => (l, h),
                _ => {
                    let cs = coord_list(el)?;
                    if cs.len() < 2 {
                        return Err(bad("Envelope requires lowerCorner and upperCorner"));
                    }
                    (vec![cs[0].x, cs[0].y], vec![cs[1].x, cs[1].y])
                }
            };
            Envelope::new(lo[0], lo[1], hi[0], hi[1]).to_polygon()
        }
        "Box" => {
            let cs = coord_list(el)?;
            if cs.len() < 2 {
                return Err(bad("Box requires two coordinates"));
            }
            Envelope::new(cs[0].x, cs[0].y, cs[1].x, cs[1].y).to_polygon()
        }
        "Point" => {
            let cs = coord_list(el)?;
            Geometry::Point(*cs.first().ok_or_else(|| bad("Point without coordinates"))?)
        }
        "LineString" | "LinearRing" => {
            let cs = coord_list(el)?;
            if cs.len() < 2 {
                return Err(bad("LineString needs at least two positions"));
            }
            Geometry::LineString(cs)
        }
        "Curve" => {
            // gml:Curve/segments/LineStringSegment*
            let mut cs = Vec::new();
            if let Some(segs) = el.child("segments") {
                for s in &segs.children {
                    cs.extend(coord_list(s)?);
                }
            }
            Geometry::LineString(cs)
        }
        "Polygon" => {
            let ext = el
                .child("exterior")
                .or_else(|| el.child("outerBoundaryIs"))
                .ok_or_else(|| bad("Polygon without exterior"))?;
            let mut rings = vec![ring(ext)?];
            for i in el
                .children
                .iter()
                .filter(|c| c.name == "interior" || c.name == "innerBoundaryIs")
            {
                rings.push(ring(i)?);
            }
            Geometry::Polygon(rings)
        }
        "Surface" => {
            let patches = el
                .child("patches")
                .ok_or_else(|| bad("Surface without patches"))?;
            let p = patches
                .children
                .first()
                .ok_or_else(|| bad("Surface without patches"))?;
            let mut poly = p.clone();
            poly.name = "Polygon".into();
            parse_gml_raw(&poly, crs)?
        }
        "MultiPoint" => {
            let mut pts = Vec::new();
            for m in members(el, &["pointMember", "pointMembers"]) {
                if let Geometry::Point(c) = parse_gml_raw(m, crs)? {
                    pts.push(c);
                }
            }
            Geometry::MultiPoint(pts)
        }
        "MultiLineString" | "MultiCurve" => {
            let mut ls = Vec::new();
            for m in members(el, &["lineStringMember", "curveMember", "curveMembers"]) {
                if let Geometry::LineString(c) = parse_gml_raw(m, crs)? {
                    ls.push(c);
                }
            }
            Geometry::MultiLineString(ls)
        }
        "MultiPolygon" | "MultiSurface" => {
            let mut ps = Vec::new();
            for m in members(el, &["polygonMember", "surfaceMember", "surfaceMembers"]) {
                if let Geometry::Polygon(r) = parse_gml_raw(m, crs)? {
                    ps.push(r);
                }
            }
            Geometry::MultiPolygon(ps)
        }
        "Literal" => {
            let c = el
                .children
                .first()
                .ok_or_else(|| bad("Literal without geometry"))?;
            parse_gml_raw(c, crs)?
        }
        other => return Err(bad(format!("unsupported geometry '{other}'"))),
    })
}

fn members<'a>(el: &'a Element, names: &[&str]) -> Vec<&'a Element> {
    el.children
        .iter()
        .filter(|c| names.contains(&c.name.as_str()))
        .flat_map(|m| m.children.iter())
        .collect()
}

/// Parse `SortBy` (ogc:/fes:).
pub fn parse_sort_by(el: &Element) -> Result<Vec<SortBy>, WfsError> {
    let mut v = Vec::new();
    for sp in el.children_named("SortProperty") {
        let prop = value_ref(sp)
            .ok_or_else(|| WfsError::invalid("sortBy", "SortProperty without property"))?;
        let order = sp
            .child("SortOrder")
            .map(|o| o.deep_text().to_ascii_uppercase())
            .unwrap_or_else(|| "ASC".into());
        let descending = match order.as_str() {
            "ASC" | "A" => false,
            "DESC" | "D" => true,
            o => {
                return Err(WfsError::invalid(
                    "sortBy",
                    format!("invalid SortOrder '{o}'"),
                ));
            }
        };
        v.push(SortBy {
            property: prop,
            descending,
        });
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml::parse;

    fn f(x: &str) -> Result<Filter, WfsError> {
        parse_filter(&parse(x.as_bytes()).unwrap(), &Crs::wgs84_lonlat())
    }

    #[test]
    fn fes2_comparisons_and_logic() {
        let x = r#"<fes:Filter xmlns:fes="http://www.opengis.net/fes/2.0"><fes:And>
            <fes:PropertyIsGreaterThan><fes:ValueReference>speed</fes:ValueReference><fes:Literal>10</fes:Literal></fes:PropertyIsGreaterThan>
            <fes:PropertyIsLessThan><fes:Literal>20</fes:Literal><fes:ValueReference>speed</fes:ValueReference></fes:PropertyIsLessThan>
            <fes:Not><fes:PropertyIsNull><fes:ValueReference>name</fes:ValueReference></fes:PropertyIsNull></fes:Not>
            <fes:PropertyIsLike wildCard="%" singleChar="_" escapeChar="\" matchCase="false"><fes:ValueReference>name</fes:ValueReference><fes:Literal>ab%</fes:Literal></fes:PropertyIsLike>
            <fes:PropertyIsBetween><fes:ValueReference>n</fes:ValueReference><fes:LowerBoundary><fes:Literal>1</fes:Literal></fes:LowerBoundary><fes:UpperBoundary><fes:Literal>5</fes:Literal></fes:UpperBoundary></fes:PropertyIsBetween>
        </fes:And></fes:Filter>"#;
        let Filter::And(v) = f(x).unwrap() else {
            panic!()
        };
        assert_eq!(v.len(), 5);
        assert!(
            matches!(&v[1], Filter::Compare { op: CmpOp::Gt, .. }),
            "flipped operand order"
        );
        assert!(matches!(
            &v[3],
            Filter::Like {
                wildcard: '%',
                match_case: false,
                ..
            }
        ));
    }

    #[test]
    fn spatial_and_axis_order() {
        let x = r#"<ogc:Filter xmlns:ogc="http://www.opengis.net/ogc" xmlns:gml="http://www.opengis.net/gml">
          <ogc:BBOX><ogc:PropertyName>geom</ogc:PropertyName>
          <gml:Envelope srsName="urn:ogc:def:crs:EPSG::4326"><gml:lowerCorner>10 20</gml:lowerCorner><gml:upperCorner>11 21</gml:upperCorner></gml:Envelope>
          </ogc:BBOX></ogc:Filter>"#;
        let Filter::Spatial { op, geometry, .. } = f(x).unwrap() else {
            panic!()
        };
        assert_eq!(op, SpatialOp::BBox);
        let e = geometry.envelope();
        assert_eq!(
            (e.min_x, e.min_y, e.max_x, e.max_y),
            (20.0, 10.0, 21.0, 11.0)
        );

        let x = r#"<Filter><DWithin><PropertyName>g</PropertyName><Point xmlns="http://www.opengis.net/gml"><coordinates>1,2</coordinates></Point><Distance units="km">5</Distance></DWithin></Filter>"#;
        let Filter::Spatial {
            distance, geometry, ..
        } = f(x).unwrap()
        else {
            panic!()
        };
        assert_eq!(distance, Some(5000.0));
        assert_eq!(geometry, Geometry::Point(Coord::new(1.0, 2.0)));

        let x = r#"<Filter><Intersects><ValueReference>g</ValueReference><Polygon><exterior><LinearRing><posList>0 0 0 10 10 10 0 0</posList></LinearRing></exterior></Polygon></Intersects></Filter>"#;
        assert!(matches!(
            f(x).unwrap(),
            Filter::Spatial {
                op: SpatialOp::Intersects,
                geometry: Geometry::Polygon(_),
                ..
            }
        ));
    }

    #[test]
    fn temporal_and_ids() {
        let x = r#"<Filter><During><ValueReference>t</ValueReference><TimePeriod><beginPosition>2024-01-01T00:00:00Z</beginPosition><endPosition>2024-01-02T00:00:00Z</endPosition></TimePeriod></During></Filter>"#;
        assert!(matches!(
            f(x).unwrap(),
            Filter::Temporal {
                op: TemporalOp::During,
                value: TemporalValue::Period(_, _),
                ..
            }
        ));
        let x = r#"<Filter><ResourceId rid="obs.1"/><ResourceId rid="obs.2"/></Filter>"#;
        assert_eq!(
            f(x).unwrap(),
            Filter::ResourceId(vec!["obs.1".into(), "obs.2".into()])
        );
        let x = r#"<Filter><FeatureId fid="obs.3"/></Filter>"#;
        assert_eq!(f(x).unwrap(), Filter::ResourceId(vec!["obs.3".into()]));
        assert!(f("<Filter><Foo/></Filter>").is_err());
    }

    #[test]
    fn time_with_decoded_plus() {
        assert_eq!(parse_time("1970-01-01T01:00:00 01:00"), Some(0));
    }
}
