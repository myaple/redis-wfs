//! 2D geometries in WGS84 longitude/latitude order, with the spatial predicates
//! needed by OGC filters and decoders for WKT, WKB and GeoJSON.

use serde::{Deserialize, Serialize};

/// A longitude/latitude (x/y) coordinate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Coord {
    pub x: f64,
    pub y: f64,
}

impl Coord {
    pub const fn new(x: f64, y: f64) -> Self {
        Coord { x, y }
    }
}

/// Axis-aligned bounding box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Envelope {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl Envelope {
    pub fn new(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Self {
        Envelope {
            min_x: min_x.min(max_x),
            min_y: min_y.min(max_y),
            max_x: max_x.max(min_x),
            max_y: max_y.max(min_y),
        }
    }

    pub fn empty() -> Self {
        Envelope {
            min_x: f64::INFINITY,
            min_y: f64::INFINITY,
            max_x: f64::NEG_INFINITY,
            max_y: f64::NEG_INFINITY,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.min_x > self.max_x || self.min_y > self.max_y
    }

    pub fn expand(&mut self, c: Coord) {
        self.min_x = self.min_x.min(c.x);
        self.min_y = self.min_y.min(c.y);
        self.max_x = self.max_x.max(c.x);
        self.max_y = self.max_y.max(c.y);
    }

    pub fn merge(&mut self, o: &Envelope) {
        if o.is_empty() {
            return;
        }
        self.min_x = self.min_x.min(o.min_x);
        self.min_y = self.min_y.min(o.min_y);
        self.max_x = self.max_x.max(o.max_x);
        self.max_y = self.max_y.max(o.max_y);
    }

    pub fn intersects(&self, o: &Envelope) -> bool {
        !(o.min_x > self.max_x
            || o.max_x < self.min_x
            || o.min_y > self.max_y
            || o.max_y < self.min_y)
    }

    pub fn contains_coord(&self, c: Coord) -> bool {
        c.x >= self.min_x && c.x <= self.max_x && c.y >= self.min_y && c.y <= self.max_y
    }

    pub fn contains(&self, o: &Envelope) -> bool {
        o.min_x >= self.min_x
            && o.max_x <= self.max_x
            && o.min_y >= self.min_y
            && o.max_y <= self.max_y
    }

    pub fn buffered(&self, dx: f64, dy: f64) -> Envelope {
        Envelope {
            min_x: self.min_x - dx,
            min_y: self.min_y - dy,
            max_x: self.max_x + dx,
            max_y: self.max_y + dy,
        }
    }

    pub fn center(&self) -> Coord {
        Coord::new(
            (self.min_x + self.max_x) / 2.0,
            (self.min_y + self.max_y) / 2.0,
        )
    }

    pub fn to_polygon(&self) -> Geometry {
        Geometry::Polygon(vec![vec![
            Coord::new(self.min_x, self.min_y),
            Coord::new(self.max_x, self.min_y),
            Coord::new(self.max_x, self.max_y),
            Coord::new(self.min_x, self.max_y),
            Coord::new(self.min_x, self.min_y),
        ]])
    }
}

/// Declared geometry type of a feature type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum GeometryKind {
    #[default]
    #[serde(alias = "point")]
    Point,
    #[serde(alias = "linestring")]
    LineString,
    #[serde(alias = "polygon")]
    Polygon,
    #[serde(alias = "multipoint")]
    MultiPoint,
    #[serde(alias = "multilinestring")]
    MultiLineString,
    #[serde(alias = "multipolygon")]
    MultiPolygon,
    /// Any geometry type.
    #[serde(alias = "geometry")]
    Geometry,
}

impl GeometryKind {
    /// GML property type used in application schemas.
    pub fn gml_property_type(self) -> &'static str {
        match self {
            GeometryKind::Point => "gml:PointPropertyType",
            GeometryKind::LineString => "gml:CurvePropertyType",
            GeometryKind::Polygon => "gml:SurfacePropertyType",
            GeometryKind::MultiPoint => "gml:MultiPointPropertyType",
            GeometryKind::MultiLineString => "gml:MultiCurvePropertyType",
            GeometryKind::MultiPolygon => "gml:MultiSurfacePropertyType",
            GeometryKind::Geometry => "gml:GeometryPropertyType",
        }
    }
}

/// A 2D geometry. Polygons are lists of rings, the first being the exterior.
#[derive(Debug, Clone, PartialEq)]
pub enum Geometry {
    Point(Coord),
    LineString(Vec<Coord>),
    Polygon(Vec<Vec<Coord>>),
    MultiPoint(Vec<Coord>),
    MultiLineString(Vec<Vec<Coord>>),
    MultiPolygon(Vec<Vec<Vec<Coord>>>),
}

impl Geometry {
    pub fn kind(&self) -> GeometryKind {
        match self {
            Geometry::Point(_) => GeometryKind::Point,
            Geometry::LineString(_) => GeometryKind::LineString,
            Geometry::Polygon(_) => GeometryKind::Polygon,
            Geometry::MultiPoint(_) => GeometryKind::MultiPoint,
            Geometry::MultiLineString(_) => GeometryKind::MultiLineString,
            Geometry::MultiPolygon(_) => GeometryKind::MultiPolygon,
        }
    }

    pub fn envelope(&self) -> Envelope {
        let mut e = Envelope::empty();
        self.for_each_coord(&mut |c| e.expand(c));
        e
    }

    pub fn for_each_coord(&self, f: &mut impl FnMut(Coord)) {
        match self {
            Geometry::Point(c) => f(*c),
            Geometry::LineString(cs) | Geometry::MultiPoint(cs) => cs.iter().copied().for_each(f),
            Geometry::Polygon(rs) | Geometry::MultiLineString(rs) => {
                rs.iter().flatten().copied().for_each(f)
            }
            Geometry::MultiPolygon(ps) => ps.iter().flatten().flatten().copied().for_each(f),
        }
    }

    /// Apply a coordinate transformation in place.
    pub fn map_coords(&mut self, f: &impl Fn(Coord) -> Coord) {
        match self {
            Geometry::Point(c) => *c = f(*c),
            Geometry::LineString(cs) | Geometry::MultiPoint(cs) => {
                cs.iter_mut().for_each(|c| *c = f(*c))
            }
            Geometry::Polygon(rs) | Geometry::MultiLineString(rs) => {
                rs.iter_mut().flatten().for_each(|c| *c = f(*c))
            }
            Geometry::MultiPolygon(ps) => {
                ps.iter_mut().flatten().flatten().for_each(|c| *c = f(*c))
            }
        }
    }

    /// A representative point used for spatial indexing (point itself or envelope center).
    pub fn representative_point(&self) -> Coord {
        match self {
            Geometry::Point(c) => *c,
            other => other.envelope().center(),
        }
    }

    // ---- decomposition helpers --------------------------------------------------------

    fn points(&self) -> Vec<Coord> {
        match self {
            Geometry::Point(c) => vec![*c],
            Geometry::MultiPoint(cs) => cs.clone(),
            _ => vec![],
        }
    }

    fn lines(&self) -> Vec<&[Coord]> {
        match self {
            Geometry::LineString(cs) => vec![cs.as_slice()],
            Geometry::MultiLineString(ls) => ls.iter().map(|l| l.as_slice()).collect(),
            _ => vec![],
        }
    }

    fn polygons(&self) -> Vec<&[Vec<Coord>]> {
        match self {
            Geometry::Polygon(rs) => vec![rs.as_slice()],
            Geometry::MultiPolygon(ps) => ps.iter().map(|p| p.as_slice()).collect(),
            _ => vec![],
        }
    }

    /// All boundary/line segments of the geometry.
    fn segments(&self) -> Vec<(Coord, Coord)> {
        let mut out = Vec::new();
        for l in self.lines() {
            out.extend(l.windows(2).map(|w| (w[0], w[1])));
        }
        for p in self.polygons() {
            for r in p {
                out.extend(r.windows(2).map(|w| (w[0], w[1])));
                if let (Some(a), Some(b)) = (r.last(), r.first())
                    && a != b
                {
                    out.push((*a, *b));
                }
            }
        }
        out
    }

    /// Location of a coordinate relative to this geometry: true if it lies in the
    /// interior or on the boundary.
    fn covers_coord(&self, c: Coord) -> bool {
        match self {
            Geometry::Point(p) => *p == c,
            Geometry::MultiPoint(ps) => ps.contains(&c),
            Geometry::LineString(_) | Geometry::MultiLineString(_) => {
                self.segments().iter().any(|(a, b)| on_segment(*a, *b, c))
            }
            Geometry::Polygon(_) | Geometry::MultiPolygon(_) => {
                self.polygons().iter().any(|p| polygon_covers(p, c))
            }
        }
    }

    /// OGC `Intersects` (equivalently, not `Disjoint`).
    pub fn intersects(&self, other: &Geometry) -> bool {
        if !self.envelope().intersects(&other.envelope()) {
            return false;
        }
        // Fast path for the most common case.
        if let Geometry::Point(c) = self {
            return other.covers_coord(*c);
        }
        if let Geometry::Point(c) = other {
            return self.covers_coord(*c);
        }
        let (pa, pb) = (self.points(), other.points());
        if pa.iter().any(|c| other.covers_coord(*c)) || pb.iter().any(|c| self.covers_coord(*c)) {
            return true;
        }
        let (sa, sb) = (self.segments(), other.segments());
        for (a1, a2) in &sa {
            for (b1, b2) in &sb {
                if segments_intersect(*a1, *a2, *b1, *b2) {
                    return true;
                }
            }
        }
        // Containment without boundary crossings: any vertex of one inside an areal other.
        let any_vertex_inside = |g: &Geometry, h: &Geometry| {
            let mut first = None;
            g.for_each_coord(&mut |c| {
                if first.is_none() {
                    first = Some(c)
                }
            });
            first.is_some_and(|c| h.covers_coord(c))
        };
        any_vertex_inside(self, other) || any_vertex_inside(other, self)
    }

    /// OGC `Within`: every point of `self` lies in `other` (interior or boundary)
    /// and `self`'s boundary never crosses `other`'s boundary.
    pub fn within(&self, other: &Geometry) -> bool {
        if !other.envelope().contains(&self.envelope()) {
            return false;
        }
        let mut all_inside = true;
        self.for_each_coord(&mut |c| {
            if all_inside && !other.covers_coord(c) {
                all_inside = false;
            }
        });
        if !all_inside {
            return false;
        }
        let (sa, sb) = (self.segments(), other.segments());
        for (a1, a2) in &sa {
            // Midpoints must also be covered (catches concave-polygon edges leaving the shape).
            let mid = Coord::new((a1.x + a2.x) / 2.0, (a1.y + a2.y) / 2.0);
            if !other.covers_coord(mid) {
                return false;
            }
            for (b1, b2) in &sb {
                if segments_cross_properly(*a1, *a2, *b1, *b2) {
                    return false;
                }
            }
        }
        true
    }

    /// OGC `Contains`.
    pub fn contains(&self, other: &Geometry) -> bool {
        other.within(self)
    }

    /// Minimum geodesic-ish distance in metres (equirectangular approximation around
    /// the closest pair, haversine for the final distance).
    pub fn distance_m(&self, other: &Geometry) -> f64 {
        if self.intersects(other) {
            return 0.0;
        }
        let mut best = f64::INFINITY;
        let mut consider = |a: Coord, b: Coord| {
            let d = haversine_m(a, b);
            if d < best {
                best = d;
            }
        };
        let (va, vb) = (collect_coords(self), collect_coords(other));
        let (sa, sb) = (self.segments(), other.segments());
        for p in &va {
            for (s1, s2) in &sb {
                consider(*p, closest_on_segment(*s1, *s2, *p));
            }
            if sb.is_empty() {
                for q in &vb {
                    consider(*p, *q);
                }
            }
        }
        for p in &vb {
            for (s1, s2) in &sa {
                consider(*p, closest_on_segment(*s1, *s2, *p));
            }
        }
        best
    }
}

fn collect_coords(g: &Geometry) -> Vec<Coord> {
    let mut v = Vec::new();
    g.for_each_coord(&mut |c| v.push(c));
    v
}

const EPS: f64 = 1e-12;

fn orient(a: Coord, b: Coord, c: Coord) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

fn on_segment(a: Coord, b: Coord, p: Coord) -> bool {
    orient(a, b, p).abs() <= EPS * (1.0 + (b.x - a.x).abs() + (b.y - a.y).abs())
        && p.x >= a.x.min(b.x) - EPS
        && p.x <= a.x.max(b.x) + EPS
        && p.y >= a.y.min(b.y) - EPS
        && p.y <= a.y.max(b.y) + EPS
}

fn segments_intersect(p1: Coord, p2: Coord, q1: Coord, q2: Coord) -> bool {
    let d1 = orient(q1, q2, p1);
    let d2 = orient(q1, q2, p2);
    let d3 = orient(p1, p2, q1);
    let d4 = orient(p1, p2, q2);
    if ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0))
        && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0))
    {
        return true;
    }
    on_segment(q1, q2, p1)
        || on_segment(q1, q2, p2)
        || on_segment(p1, p2, q1)
        || on_segment(p1, p2, q2)
}

fn segments_cross_properly(p1: Coord, p2: Coord, q1: Coord, q2: Coord) -> bool {
    let d1 = orient(q1, q2, p1);
    let d2 = orient(q1, q2, p2);
    let d3 = orient(p1, p2, q1);
    let d4 = orient(p1, p2, q2);
    ((d1 > EPS && d2 < -EPS) || (d1 < -EPS && d2 > EPS))
        && ((d3 > EPS && d4 < -EPS) || (d3 < -EPS && d4 > EPS))
}

/// Even-odd point-in-ring test (boundary excluded).
fn ring_contains(ring: &[Coord], p: Coord) -> bool {
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (a, b) = (ring[i], ring[j]);
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn ring_on_boundary(ring: &[Coord], p: Coord) -> bool {
    if ring.len() < 2 {
        return false;
    }
    ring.windows(2).any(|w| on_segment(w[0], w[1], p))
        || on_segment(ring[ring.len() - 1], ring[0], p)
}

fn polygon_covers(rings: &[Vec<Coord>], p: Coord) -> bool {
    let Some(exterior) = rings.first() else {
        return false;
    };
    if ring_on_boundary(exterior, p) {
        return true;
    }
    if !ring_contains(exterior, p) {
        return false;
    }
    for hole in &rings[1..] {
        if ring_on_boundary(hole, p) {
            return true;
        }
        if ring_contains(hole, p) {
            return false;
        }
    }
    true
}

fn closest_on_segment(a: Coord, b: Coord, p: Coord) -> Coord {
    let k = p.y.to_radians().cos().max(1e-6);
    let (ax, bx, px) = (a.x * k, b.x * k, p.x * k);
    let (dx, dy) = (bx - ax, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    if len2 == 0.0 {
        return a;
    }
    let t = (((px - ax) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0);
    Coord::new(a.x + t * (b.x - a.x), a.y + t * (b.y - a.y))
}

/// Great-circle distance in metres.
pub fn haversine_m(a: Coord, b: Coord) -> f64 {
    const R: f64 = 6_371_008.8;
    let (la1, la2) = (a.y.to_radians(), b.y.to_radians());
    let dlat = la2 - la1;
    let dlon = (b.x - a.x).to_radians();
    let h = (dlat / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlon / 2.0).sin().powi(2);
    2.0 * R * h.sqrt().min(1.0).asin()
}

// ======================================================================================
// Decoders
// ======================================================================================

/// Parse Well-Known Text (2D; Z/M ordinates are ignored; EWKT `SRID=..;` prefix allowed).
pub fn parse_wkt(s: &str) -> Result<Geometry, String> {
    let s = s.trim();
    let s = match s.split_once(';') {
        Some((pre, rest)) if pre.trim().to_ascii_uppercase().starts_with("SRID=") => rest,
        _ => s,
    };
    let mut p = WktParser {
        s: s.as_bytes(),
        i: 0,
    };
    let g = p.geometry()?;
    p.ws();
    if p.i != p.s.len() {
        return Err("trailing characters in WKT".into());
    }
    Ok(g)
}

struct WktParser<'a> {
    s: &'a [u8],
    i: usize,
}

impl WktParser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn word(&mut self) -> String {
        self.ws();
        let st = self.i;
        while self.i < self.s.len() && self.s[self.i].is_ascii_alphabetic() {
            self.i += 1;
        }
        String::from_utf8_lossy(&self.s[st..self.i]).to_ascii_uppercase()
    }
    fn expect(&mut self, c: u8) -> Result<(), String> {
        self.ws();
        if self.s.get(self.i) == Some(&c) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("expected '{}' at offset {}", c as char, self.i))
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }
    fn number(&mut self) -> Result<f64, String> {
        self.ws();
        let st = self.i;
        while self.i < self.s.len()
            && matches!(
                self.s[self.i],
                b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'
            )
        {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[st..self.i])
            .ok()
            .and_then(|t| t.parse().ok())
            .ok_or_else(|| format!("invalid number at offset {st}"))
    }
    fn coord(&mut self) -> Result<Coord, String> {
        let x = self.number()?;
        let y = self.number()?;
        // Skip optional Z / M.
        while matches!(self.peek(), Some(b'0'..=b'9' | b'-' | b'+' | b'.')) {
            self.number()?;
        }
        Ok(Coord::new(x, y))
    }
    fn coords(&mut self) -> Result<Vec<Coord>, String> {
        self.expect(b'(')?;
        let mut v = vec![];
        loop {
            // MULTIPOINT may wrap each point in parentheses.
            if self.peek() == Some(b'(') {
                self.i += 1;
                v.push(self.coord()?);
                self.expect(b')')?;
            } else {
                v.push(self.coord()?);
            }
            match self.peek() {
                Some(b',') => self.i += 1,
                _ => break,
            }
        }
        self.expect(b')')?;
        Ok(v)
    }
    fn rings(&mut self) -> Result<Vec<Vec<Coord>>, String> {
        self.expect(b'(')?;
        let mut v = vec![self.coords()?];
        while self.peek() == Some(b',') {
            self.i += 1;
            v.push(self.coords()?);
        }
        self.expect(b')')?;
        Ok(v)
    }
    fn geometry(&mut self) -> Result<Geometry, String> {
        let mut w = self.word();
        // Skip dimension markers: "POINT Z (..)", "POINTZ", "POINT ZM".
        let tag = self.word();
        if !tag.is_empty() && !matches!(tag.as_str(), "Z" | "M" | "ZM") {
            return Err(format!("unexpected token '{tag}'"));
        }
        for suffix in ["ZM", "Z", "M"] {
            if w.len() > suffix.len() + 4 && w.ends_with(suffix) && !w.ends_with("POLYGON") {
                w.truncate(w.len() - suffix.len());
                break;
            }
        }
        Ok(match w.as_str() {
            "POINT" => {
                self.expect(b'(')?;
                let c = self.coord()?;
                self.expect(b')')?;
                Geometry::Point(c)
            }
            "LINESTRING" => Geometry::LineString(self.coords()?),
            "POLYGON" => Geometry::Polygon(self.rings()?),
            "MULTIPOINT" => Geometry::MultiPoint(self.coords()?),
            "MULTILINESTRING" => Geometry::MultiLineString(self.rings()?),
            "MULTIPOLYGON" => {
                self.expect(b'(')?;
                let mut v = vec![self.rings()?];
                while self.peek() == Some(b',') {
                    self.i += 1;
                    v.push(self.rings()?);
                }
                self.expect(b')')?;
                Geometry::MultiPolygon(v)
            }
            other => return Err(format!("unsupported WKT geometry '{other}'")),
        })
    }
}

/// Parse (E)WKB, in binary or hex-encoded form.
pub fn parse_wkb(bytes: &[u8]) -> Result<Geometry, String> {
    let owned;
    let data = if bytes.len() >= 2 && bytes.iter().all(|b| b.is_ascii_hexdigit()) {
        owned = decode_hex(bytes)?;
        &owned[..]
    } else {
        bytes
    };
    let mut r = WkbReader { b: data, i: 0 };
    r.geometry()
}

fn decode_hex(h: &[u8]) -> Result<Vec<u8>, String> {
    if !h.len().is_multiple_of(2) {
        return Err("odd-length hex".into());
    }
    let val = |c: u8| -> Result<u8, String> {
        match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            b'A'..=b'F' => Ok(c - b'A' + 10),
            _ => Err("invalid hex".into()),
        }
    };
    h.chunks(2)
        .map(|p| Ok(val(p[0])? << 4 | val(p[1])?))
        .collect()
}

struct WkbReader<'a> {
    b: &'a [u8],
    i: usize,
}

impl WkbReader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let s = self.b.get(self.i..self.i + N).ok_or("truncated WKB")?;
        self.i += N;
        let mut a = [0u8; N];
        a.copy_from_slice(s);
        Ok(a)
    }
    fn u32(&mut self, le: bool) -> Result<u32, String> {
        let a = self.take::<4>()?;
        Ok(if le {
            u32::from_le_bytes(a)
        } else {
            u32::from_be_bytes(a)
        })
    }
    fn f64(&mut self, le: bool) -> Result<f64, String> {
        let a = self.take::<8>()?;
        Ok(if le {
            f64::from_le_bytes(a)
        } else {
            f64::from_be_bytes(a)
        })
    }
    fn coords(&mut self, le: bool, dims: usize, n: usize) -> Result<Vec<Coord>, String> {
        if n > self.b.len() / 16 + 1 {
            return Err("WKB coordinate count exceeds buffer".into());
        }
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            let x = self.f64(le)?;
            let y = self.f64(le)?;
            for _ in 2..dims {
                self.f64(le)?;
            }
            v.push(Coord::new(x, y));
        }
        Ok(v)
    }
    fn geometry(&mut self) -> Result<Geometry, String> {
        let le = self.take::<1>()?[0] == 1;
        let raw = self.u32(le)?;
        let mut dims = 2;
        if raw & 0x8000_0000 != 0 {
            dims += 1;
        }
        if raw & 0x4000_0000 != 0 {
            dims += 1;
        }
        if raw & 0x2000_0000 != 0 {
            self.u32(le)?; // EWKB SRID
        }
        let mut ty = raw & 0x0FFF_FFFF;
        // ISO WKB dimension codes (1000 = Z, 2000 = M, 3000 = ZM).
        match ty / 1000 {
            1 | 2 => dims += 1,
            3 => dims += 2,
            _ => {}
        }
        ty %= 1000;
        Ok(match ty {
            1 => Geometry::Point(self.coords(le, dims, 1)?[0]),
            2 => {
                let n = self.u32(le)? as usize;
                Geometry::LineString(self.coords(le, dims, n)?)
            }
            3 => {
                let nr = self.u32(le)? as usize;
                let mut rings = Vec::with_capacity(nr.min(1024));
                for _ in 0..nr {
                    let n = self.u32(le)? as usize;
                    rings.push(self.coords(le, dims, n)?);
                }
                Geometry::Polygon(rings)
            }
            4..=6 => {
                let n = self.u32(le)? as usize;
                let mut parts = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    parts.push(self.geometry()?);
                }
                match ty {
                    4 => Geometry::MultiPoint(
                        parts
                            .into_iter()
                            .filter_map(|g| {
                                if let Geometry::Point(c) = g {
                                    Some(c)
                                } else {
                                    None
                                }
                            })
                            .collect(),
                    ),
                    5 => Geometry::MultiLineString(
                        parts
                            .into_iter()
                            .filter_map(|g| {
                                if let Geometry::LineString(c) = g {
                                    Some(c)
                                } else {
                                    None
                                }
                            })
                            .collect(),
                    ),
                    _ => Geometry::MultiPolygon(
                        parts
                            .into_iter()
                            .filter_map(|g| {
                                if let Geometry::Polygon(c) = g {
                                    Some(c)
                                } else {
                                    None
                                }
                            })
                            .collect(),
                    ),
                }
            }
            other => return Err(format!("unsupported WKB geometry type {other}")),
        })
    }
}

/// Parse a GeoJSON geometry object.
pub fn parse_geojson(v: &serde_json::Value) -> Result<Geometry, String> {
    let ty = v
        .get("type")
        .and_then(|t| t.as_str())
        .ok_or("GeoJSON geometry without type")?;
    let coords = v
        .get("coordinates")
        .ok_or("GeoJSON geometry without coordinates")?;
    fn c(v: &serde_json::Value) -> Result<Coord, String> {
        let a = v.as_array().ok_or("expected position")?;
        let x = a.first().and_then(|x| x.as_f64()).ok_or("bad x")?;
        let y = a.get(1).and_then(|x| x.as_f64()).ok_or("bad y")?;
        Ok(Coord::new(x, y))
    }
    fn l(v: &serde_json::Value) -> Result<Vec<Coord>, String> {
        v.as_array()
            .ok_or("expected array")?
            .iter()
            .map(c)
            .collect()
    }
    fn ll(v: &serde_json::Value) -> Result<Vec<Vec<Coord>>, String> {
        v.as_array()
            .ok_or("expected array")?
            .iter()
            .map(l)
            .collect()
    }
    Ok(match ty {
        "Point" => Geometry::Point(c(coords)?),
        "LineString" => Geometry::LineString(l(coords)?),
        "Polygon" => Geometry::Polygon(ll(coords)?),
        "MultiPoint" => Geometry::MultiPoint(l(coords)?),
        "MultiLineString" => Geometry::MultiLineString(ll(coords)?),
        "MultiPolygon" => Geometry::MultiPolygon(
            coords
                .as_array()
                .ok_or("expected array")?
                .iter()
                .map(ll)
                .collect::<Result<_, _>>()?,
        ),
        other => return Err(format!("unsupported GeoJSON geometry '{other}'")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x0: f64, y0: f64, x1: f64, y1: f64) -> Geometry {
        Envelope::new(x0, y0, x1, y1).to_polygon()
    }

    #[test]
    fn point_in_polygon() {
        let sq = square(0.0, 0.0, 10.0, 10.0);
        assert!(Geometry::Point(Coord::new(5.0, 5.0)).intersects(&sq));
        assert!(Geometry::Point(Coord::new(10.0, 5.0)).intersects(&sq)); // boundary
        assert!(!Geometry::Point(Coord::new(11.0, 5.0)).intersects(&sq));
        let holed = Geometry::Polygon(vec![
            match &sq {
                Geometry::Polygon(r) => r[0].clone(),
                _ => unreachable!(),
            },
            match square(2.0, 2.0, 8.0, 8.0) {
                Geometry::Polygon(r) => r[0].clone(),
                _ => unreachable!(),
            },
        ]);
        assert!(!Geometry::Point(Coord::new(5.0, 5.0)).intersects(&holed));
        assert!(Geometry::Point(Coord::new(1.0, 1.0)).intersects(&holed));
    }

    #[test]
    fn line_polygon_relations() {
        let sq = square(0.0, 0.0, 10.0, 10.0);
        let crossing = Geometry::LineString(vec![Coord::new(-5.0, 5.0), Coord::new(15.0, 5.0)]);
        let inside = Geometry::LineString(vec![Coord::new(1.0, 1.0), Coord::new(2.0, 2.0)]);
        let outside = Geometry::LineString(vec![Coord::new(11.0, 1.0), Coord::new(12.0, 2.0)]);
        assert!(crossing.intersects(&sq));
        assert!(inside.intersects(&sq));
        assert!(!outside.intersects(&sq));
        assert!(inside.within(&sq));
        assert!(!crossing.within(&sq));
        assert!(sq.contains(&inside));
        assert!(square(1.0, 1.0, 2.0, 2.0).within(&sq));
        assert!(square(-1.0, -1.0, 20.0, 20.0).intersects(&sq));
    }

    #[test]
    fn wkt_roundtrip_shapes() {
        assert_eq!(
            parse_wkt("POINT (1 2)").unwrap(),
            Geometry::Point(Coord::new(1.0, 2.0))
        );
        assert_eq!(
            parse_wkt("SRID=4326;POINT Z (1 2 3)").unwrap(),
            Geometry::Point(Coord::new(1.0, 2.0))
        );
        assert!(
            matches!(parse_wkt("POLYGON((0 0,1 0,1 1,0 0),(0.1 0.1,0.2 0.1,0.2 0.2,0.1 0.1))").unwrap(), Geometry::Polygon(r) if r.len() == 2)
        );
        assert!(
            matches!(parse_wkt("MULTIPOINT((1 2),(3 4))").unwrap(), Geometry::MultiPoint(p) if p.len() == 2)
        );
        assert!(
            matches!(parse_wkt("MULTIPOLYGON(((0 0,1 0,1 1,0 0)),((5 5,6 5,6 6,5 5)))").unwrap(), Geometry::MultiPolygon(p) if p.len() == 2)
        );
        assert!(parse_wkt("POINT (1)").is_err());
    }

    #[test]
    fn wkb_point() {
        // POINT(1 2) little-endian
        let hex = b"0101000000000000000000F03F0000000000000040";
        assert_eq!(
            parse_wkb(hex).unwrap(),
            Geometry::Point(Coord::new(1.0, 2.0))
        );
        let bin = decode_hex(hex).unwrap();
        assert_eq!(
            parse_wkb(&bin).unwrap(),
            Geometry::Point(Coord::new(1.0, 2.0))
        );
    }

    #[test]
    fn geojson() {
        let v: serde_json::Value =
            serde_json::from_str(r#"{"type":"LineString","coordinates":[[0,0],[1,1]]}"#).unwrap();
        assert!(matches!(parse_geojson(&v).unwrap(), Geometry::LineString(c) if c.len() == 2));
    }

    #[test]
    fn distances() {
        let a = Geometry::Point(Coord::new(0.0, 0.0));
        let b = Geometry::Point(Coord::new(0.0, 1.0));
        let d = a.distance_m(&b);
        assert!((d - 111_195.0).abs() < 100.0, "{d}");
        let line = Geometry::LineString(vec![Coord::new(-1.0, 1.0), Coord::new(1.0, 1.0)]);
        assert!((a.distance_m(&line) - 111_195.0).abs() < 200.0);
    }
}
