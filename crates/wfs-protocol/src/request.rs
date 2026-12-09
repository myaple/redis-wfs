//! Parsed WFS requests and the KVP (GET / form) parser.

use percent_encoding::percent_decode_str;
use wfs_core::filter::TemporalValue;
use wfs_core::{Crs, Envelope, Filter, SortBy, SpatialOp};

use crate::error::{ExceptionCode, WfsError};
use crate::fes;

/// Supported protocol versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Version {
    V110,
    V200,
}

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        match s.trim() {
            "1.1.0" | "1.1" => Some(Version::V110),
            "2.0.0" | "2.0.2" | "2.0" => Some(Version::V200),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Version::V110 => "1.1.0",
            Version::V200 => "2.0.0",
        }
    }
    /// Default CRS (and axis order) for geometries without an explicit srsName.
    pub fn default_crs(self) -> Crs {
        match self {
            Version::V110 => Crs::wgs84_urn(),
            Version::V200 => Crs::wgs84_uri(),
        }
    }
}

/// Output encodings for features.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Gml311,
    Gml32,
    GeoJson,
    /// FlatGeobuf (binary, <https://flatgeobuf.org>).
    FlatGeobuf,
}

impl OutputFormat {
    pub fn parse(s: &str) -> Option<OutputFormat> {
        let n: String = s
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        let n = n.replace('"', "");
        match n.as_str() {
            "text/xml;subtype=gml/3.1.1"
            | "gml3"
            | "gml311"
            | "application/gml+xml;version=3.1"
            | "text/xml;subtype=gml/3.1.1/profiles/gmlsf/1.0.0/0" => Some(OutputFormat::Gml311),
            "application/gml+xml;version=3.2"
            | "text/xml;subtype=gml/3.2"
            | "gml32"
            | "application/gml+xml"
            | "text/xml;subtype=gml/3.2.1" => Some(OutputFormat::Gml32),
            "application/json"
            | "json"
            | "geojson"
            | "application/geo+json"
            | "application/vnd.geo+json" => Some(OutputFormat::GeoJson),
            "application/flatgeobuf" | "application/x-flatgeobuf" | "flatgeobuf" | "fgb" => {
                Some(OutputFormat::FlatGeobuf)
            }
            "text/xml" => None, // resolved per version by the caller
            _ => None,
        }
    }

    /// Default for a protocol version.
    pub fn default_for(v: Version) -> OutputFormat {
        match v {
            Version::V110 => OutputFormat::Gml311,
            Version::V200 => OutputFormat::Gml32,
        }
    }

    /// Resolve a requested format for `v`.
    pub fn resolve(requested: Option<&str>, v: Version) -> Result<OutputFormat, WfsError> {
        let Some(r) = requested.filter(|s| !s.trim().is_empty()) else {
            return Ok(Self::default_for(v));
        };
        if r.trim().eq_ignore_ascii_case("text/xml") {
            return Ok(Self::default_for(v));
        }
        match (Self::parse(r), v) {
            (Some(OutputFormat::Gml32), Version::V110)
            | (Some(OutputFormat::Gml311), Version::V200)
            | (None, _) => Err(WfsError::invalid(
                "outputFormat",
                format!("unsupported output format '{r}' for WFS {}", v.as_str()),
            )),
            (Some(f), _) => Ok(f),
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            OutputFormat::Gml311 => "text/xml; subtype=gml/3.1.1",
            OutputFormat::Gml32 => "application/gml+xml; version=3.2",
            OutputFormat::GeoJson => "application/json",
            OutputFormat::FlatGeobuf => "application/flatgeobuf",
        }
    }

    /// Advertised identifier.
    pub fn mime(self) -> &'static str {
        self.content_type()
    }
}

/// One `wfs:Query`.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryReq {
    /// Raw (possibly prefixed) type names. Empty = infer (resource-id-only requests).
    pub type_names: Vec<String>,
    pub filter: Filter,
    pub sort_by: Vec<SortBy>,
    pub property_names: Option<Vec<String>>,
    /// Output CRS.
    pub srs_name: Option<Crs>,
    /// Vendor `TIME` parameter applied to the type's time field.
    pub time: Option<TemporalValue>,
}

impl QueryReq {
    pub fn new(type_names: Vec<String>) -> Self {
        QueryReq {
            type_names,
            filter: Filter::Include,
            sort_by: vec![],
            property_names: None,
            srs_name: None,
            time: None,
        }
    }
}

/// A stored query invocation.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredQueryReq {
    pub id: String,
    /// `(name, value)`; names compared case-insensitively.
    pub params: Vec<(String, String)>,
}

impl StoredQueryReq {
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// GetFeature / GetPropertyValue.
#[derive(Debug, Clone, PartialEq)]
pub struct GetFeatureReq {
    pub version: Version,
    pub queries: Vec<QueryReq>,
    pub stored_query: Option<StoredQueryReq>,
    pub count: Option<u64>,
    pub start_index: u64,
    pub hits: bool,
    pub output_format: OutputFormat,
    /// Present for GetPropertyValue.
    pub value_reference: Option<String>,
}

/// A parsed request.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    GetCapabilities {
        version: Version,
        sections: Option<Vec<String>>,
    },
    DescribeFeatureType {
        version: Version,
        type_names: Vec<String>,
        output_format: OutputFormat,
    },
    GetFeature(GetFeatureReq),
    GetPropertyValue(GetFeatureReq),
    ListStoredQueries {
        version: Version,
    },
    DescribeStoredQueries {
        version: Version,
        ids: Vec<String>,
    },
}

impl Request {
    pub fn version(&self) -> Version {
        match self {
            Request::GetCapabilities { version, .. }
            | Request::DescribeFeatureType { version, .. }
            | Request::ListStoredQueries { version }
            | Request::DescribeStoredQueries { version, .. } => *version,
            Request::GetFeature(g) | Request::GetPropertyValue(g) => g.version,
        }
    }
}

pub const GET_FEATURE_BY_ID: &str = "urn:ogc:def:query:OGC-WFS::GetFeatureById";

/// Decoded KVP parameters (keys upper-cased).
#[derive(Debug, Clone, Default)]
pub struct Kvp {
    pairs: Vec<(String, String)>,
}

impl Kvp {
    /// Parse a query string / form body.
    pub fn parse(qs: &str) -> Kvp {
        let mut pairs = Vec::new();
        for part in qs.split('&') {
            if part.is_empty() {
                continue;
            }
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            let dec = |s: &str| {
                percent_decode_str(&s.replace('+', " "))
                    .decode_utf8_lossy()
                    .into_owned()
            };
            pairs.push((dec(k).trim().to_ascii_uppercase(), dec(v)));
        }
        Kvp { pairs }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// First present key among `keys`.
    pub fn any(&self, keys: &[&str]) -> Option<&str> {
        keys.iter().find_map(|k| self.get(k))
    }

    pub fn pairs(&self) -> &[(String, String)] {
        &self.pairs
    }

    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }
}

/// Split `(a)(b)` into `["a","b"]`; a value without parentheses is one group.
pub fn paren_groups(s: &str) -> Vec<String> {
    let t = s.trim();
    if !t.starts_with('(') || !t.ends_with(')') {
        return vec![t.to_string()];
    }
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    let mut in_xml = 0i32;
    for c in t.chars() {
        match c {
            '<' => {
                in_xml += 1;
                cur.push(c)
            }
            '>' => {
                in_xml -= 1;
                cur.push(c)
            }
            '(' if depth == 0 => depth = 1,
            '(' => {
                if in_xml == 0 {
                    depth += 1;
                }
                cur.push(c);
            }
            ')' if depth == 1 && in_xml <= 0 => {
                depth = 0;
                out.push(std::mem::take(&mut cur));
            }
            ')' => {
                if in_xml == 0 {
                    depth -= 1;
                }
                cur.push(c);
            }
            _ if depth == 0 => {}
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn split_list(s: &str) -> Vec<String> {
    s.split(',')
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

/// Parse a SORTBY value: `a A,b D` / `a ASC,b DESC` / `a`.
pub fn parse_sort_by(s: &str) -> Result<Vec<SortBy>, WfsError> {
    let mut v = Vec::new();
    for item in split_list(s) {
        let mut parts = item.split_whitespace();
        let prop = parts
            .next()
            .ok_or_else(|| WfsError::invalid("sortBy", "empty sort key"))?;
        let descending = match parts.next().map(|d| d.to_ascii_uppercase()) {
            None => false,
            Some(d) if d == "A" || d == "ASC" => false,
            Some(d) if d == "D" || d == "DESC" => true,
            Some(d) => {
                return Err(WfsError::invalid(
                    "sortBy",
                    format!("invalid sort order '{d}'"),
                ));
            }
        };
        v.push(SortBy {
            property: prop.to_string(),
            descending,
        });
    }
    Ok(v)
}

/// Parse a KVP BBOX value (`a,b,c,d[,crs]`) into a spatial filter.
pub fn parse_bbox(s: &str, default_crs: &Crs) -> Result<Filter, WfsError> {
    let parts: Vec<&str> = s.split(',').map(str::trim).collect();
    if parts.len() != 4 && parts.len() != 5 {
        return Err(WfsError::invalid(
            "bbox",
            "BBOX must have 4 coordinates and an optional CRS",
        ));
    }
    let nums: Result<Vec<f64>, _> = parts[..4].iter().map(|p| p.parse::<f64>()).collect();
    let n = nums.map_err(|_| WfsError::invalid("bbox", "BBOX coordinates must be numbers"))?;
    let crs = match parts.get(4) {
        Some(c) => Crs::parse(c)
            .ok_or_else(|| WfsError::invalid("bbox", format!("unsupported CRS '{c}'")))?,
        None => default_crs.clone(),
    };
    let env = crs.envelope_to_wgs84(&Envelope::new(n[0], n[1], n[2], n[3]));
    Ok(Filter::Spatial {
        op: SpatialOp::BBox,
        property: None,
        geometry: env.to_polygon(),
        distance: None,
    })
}

/// Parse the vendor TIME parameter: `instant` or `start/end` (open ends allowed).
pub fn parse_time_param(s: &str) -> Result<TemporalValue, WfsError> {
    let p = |x: &str| -> Result<Option<i64>, WfsError> {
        let x = x.trim();
        if x.is_empty() || x == ".." {
            return Ok(None);
        }
        fes::parse_time(x)
            .map(Some)
            .ok_or_else(|| WfsError::invalid("time", format!("invalid time '{x}'")))
    };
    match s.split_once('/') {
        Some((a, b)) => {
            let a = p(a)?.unwrap_or(i64::MIN / 2);
            let b = p(b)?.unwrap_or(i64::MAX / 2);
            Ok(TemporalValue::Period(a, b))
        }
        None => p(s)?
            .map(TemporalValue::Instant)
            .ok_or_else(|| WfsError::invalid("time", "empty time")),
    }
}

/// Parse a KVP request.
pub fn parse_kvp(kvp: &Kvp) -> Result<Request, WfsError> {
    let request = kvp
        .get("REQUEST")
        .ok_or_else(|| WfsError::missing("request"))?
        .trim()
        .to_string();
    match kvp.get("SERVICE") {
        None => return Err(WfsError::missing("service")),
        Some(s) if !s.trim().eq_ignore_ascii_case("WFS") => {
            return Err(WfsError::invalid(
                "service",
                format!("unsupported service '{s}'"),
            ));
        }
        _ => {}
    }
    let req_lc = request.to_ascii_lowercase();
    if req_lc == "getcapabilities" {
        let version = negotiate(kvp.get("ACCEPTVERSIONS"), kvp.get("VERSION"))?;
        let sections = kvp.get("SECTIONS").map(split_list);
        return Ok(Request::GetCapabilities { version, sections });
    }
    let version = match kvp.get("VERSION") {
        None => Version::V200,
        Some(v) => Version::parse(v)
            .ok_or_else(|| WfsError::invalid("version", format!("unsupported version '{v}'")))?,
    };
    match req_lc.as_str() {
        "describefeaturetype" => {
            let type_names = kvp
                .any(&["TYPENAMES", "TYPENAME"])
                .map(split_list)
                .unwrap_or_default();
            let output_format = resolve_dft_format(kvp.get("OUTPUTFORMAT"), version)?;
            Ok(Request::DescribeFeatureType {
                version,
                type_names,
                output_format,
            })
        }
        "getfeature" => Ok(Request::GetFeature(parse_get_feature_kvp(
            kvp, version, false,
        )?)),
        "getpropertyvalue" => {
            if version == Version::V110 {
                return Err(WfsError::new(
                    ExceptionCode::OperationNotSupported,
                    Some("request"),
                    "GetPropertyValue requires WFS 2.0",
                ));
            }
            Ok(Request::GetPropertyValue(parse_get_feature_kvp(
                kvp, version, true,
            )?))
        }
        "liststoredqueries" => Ok(Request::ListStoredQueries { version }),
        "describestoredqueries" => Ok(Request::DescribeStoredQueries {
            version,
            ids: kvp
                .any(&["STOREDQUERY_ID", "STOREDQUERYID"])
                .map(split_list)
                .unwrap_or_default(),
        }),
        "transaction" | "lockfeature" | "getfeaturewithlock" | "creatstoredquery"
        | "createstoredquery" | "dropstoredquery" | "getgmlobject" => Err(WfsError::new(
            ExceptionCode::OperationNotSupported,
            Some(&request),
            format!("operation '{request}' is not supported by this read-only service"),
        )),
        _ => Err(WfsError::new(
            ExceptionCode::OperationNotSupported,
            Some(&request),
            format!("unknown operation '{request}'"),
        )),
    }
}

/// DescribeFeatureType output format resolution.
pub fn resolve_dft_format(requested: Option<&str>, v: Version) -> Result<OutputFormat, WfsError> {
    match requested.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(OutputFormat::default_for(v)),
        Some(r) if r.eq_ignore_ascii_case("text/xml") || r.eq_ignore_ascii_case("XMLSCHEMA") => {
            Ok(OutputFormat::default_for(v))
        }
        Some(r) => match OutputFormat::parse(r) {
            Some(OutputFormat::GeoJson | OutputFormat::FlatGeobuf) | None => Err(
                WfsError::invalid("outputFormat", format!("unsupported schema format '{r}'")),
            ),
            Some(f) => Ok(f),
        },
    }
}

/// Version negotiation for GetCapabilities.
pub fn negotiate(accept: Option<&str>, version: Option<&str>) -> Result<Version, WfsError> {
    if let Some(a) = accept.filter(|a| !a.trim().is_empty()) {
        let listed: Vec<&str> = a.split(',').map(str::trim).collect();
        // Highest supported version among those listed.
        let best = listed.iter().filter_map(|v| Version::parse(v)).max();
        return best.ok_or_else(|| {
            WfsError::new(
                ExceptionCode::VersionNegotiationFailed,
                Some("AcceptVersions"),
                format!("none of the versions '{a}' is supported"),
            )
        });
    }
    Ok(version.and_then(Version::parse).unwrap_or(Version::V200))
}

fn parse_get_feature_kvp(
    kvp: &Kvp,
    version: Version,
    gpv: bool,
) -> Result<GetFeatureReq, WfsError> {
    let default_crs = version.default_crs();
    let output_format = OutputFormat::resolve(kvp.get("OUTPUTFORMAT"), version)?;
    let count = match kvp.any(&["COUNT", "MAXFEATURES"]) {
        Some(c) if !c.trim().is_empty() => Some(
            c.trim()
                .parse::<u64>()
                .map_err(|_| WfsError::invalid("count", "COUNT must be a non-negative integer"))?,
        ),
        _ => None,
    };
    let start_index = match kvp.get("STARTINDEX") {
        Some(s) if !s.trim().is_empty() => s.trim().parse::<u64>().map_err(|_| {
            WfsError::invalid("startIndex", "STARTINDEX must be a non-negative integer")
        })?,
        _ => 0,
    };
    let hits = match kvp.get("RESULTTYPE").map(|s| s.trim().to_ascii_lowercase()) {
        None => false,
        Some(r) if r == "results" || r.is_empty() => false,
        Some(r) if r == "hits" => true,
        Some(r) => {
            return Err(WfsError::invalid(
                "resultType",
                format!("invalid resultType '{r}'"),
            ));
        }
    };
    let value_reference = if gpv {
        Some(
            kvp.get("VALUEREFERENCE")
                .ok_or_else(|| WfsError::missing("valueReference"))?
                .trim()
                .to_string(),
        )
    } else {
        None
    };

    if let Some(sq) = kvp.any(&["STOREDQUERY_ID", "STOREDQUERYID"]) {
        let skip = [
            "SERVICE",
            "VERSION",
            "REQUEST",
            "STOREDQUERY_ID",
            "STOREDQUERYID",
            "OUTPUTFORMAT",
            "COUNT",
            "MAXFEATURES",
            "STARTINDEX",
            "RESULTTYPE",
            "SRSNAME",
            "VALUEREFERENCE",
            "NAMESPACES",
            "NAMESPACE",
        ];
        let params = kvp
            .pairs()
            .iter()
            .filter(|(k, _)| !skip.contains(&k.as_str()))
            .cloned()
            .collect();
        let mut q = QueryReq::new(vec![]);
        q.srs_name = parse_srs(kvp.get("SRSNAME"))?;
        return Ok(GetFeatureReq {
            version,
            queries: vec![q],
            stored_query: Some(StoredQueryReq {
                id: sq.trim().to_string(),
                params,
            }),
            count,
            start_index,
            hits,
            output_format,
            value_reference,
        });
    }

    let type_groups: Vec<String> = kvp
        .any(&["TYPENAMES", "TYPENAME"])
        .map(paren_groups)
        .unwrap_or_default();
    let filters = kvp.get("FILTER").map(paren_groups);
    let bbox = kvp.get("BBOX").filter(|b| !b.trim().is_empty());
    let rids = kvp
        .any(&["RESOURCEID", "FEATUREID"])
        .filter(|r| !r.trim().is_empty());
    let exclusive = [filters.is_some(), bbox.is_some(), rids.is_some()]
        .iter()
        .filter(|x| **x)
        .count();
    if exclusive > 1 {
        return Err(WfsError::invalid(
            "filter",
            "FILTER, BBOX and RESOURCEID are mutually exclusive",
        ));
    }
    if type_groups.is_empty() && rids.is_none() {
        return Err(WfsError::missing(if version == Version::V200 {
            "typeNames"
        } else {
            "typeName"
        }));
    }
    let props = kvp.get("PROPERTYNAME").map(paren_groups);
    let sorts = kvp.get("SORTBY").map(paren_groups);
    let srs = parse_srs(kvp.get("SRSNAME"))?;
    let time = kvp
        .get("TIME")
        .filter(|t| !t.trim().is_empty())
        .map(parse_time_param)
        .transpose()?;

    // Build one query per type group. A comma-separated list without parentheses is
    // treated as one query per type (joins are not supported).
    let groups: Vec<Vec<String>> = if type_groups.is_empty() {
        vec![vec![]]
    } else if type_groups.len() == 1 {
        split_list(&type_groups[0])
            .into_iter()
            .map(|t| vec![t])
            .collect()
    } else {
        type_groups.iter().map(|g| split_list(g)).collect()
    };
    let n = groups.len();
    let pick = |v: &Option<Vec<String>>, i: usize| -> Option<String> {
        v.as_ref().and_then(|g| {
            if g.len() == n {
                g.get(i).cloned()
            } else {
                g.first().cloned()
            }
        })
    };
    let mut queries = Vec::with_capacity(n);
    for (i, tn) in groups.into_iter().enumerate() {
        let mut q = QueryReq::new(tn);
        if let Some(f) = pick(&filters, i) {
            let el = crate::xml::parse(f.as_bytes()).map_err(|e| WfsError::invalid("filter", e))?;
            q.filter = fes::parse_filter(&el, &default_crs)?;
        }
        if let Some(b) = bbox {
            q.filter = parse_bbox(b, &default_crs)?;
        }
        if let Some(r) = rids {
            q.filter = Filter::ResourceId(split_list(r));
        }
        if let Some(p) = pick(&props, i) {
            let list = split_list(&p);
            if !list.is_empty() && list != ["*"] {
                q.property_names = Some(list);
            }
        }
        if let Some(s) = pick(&sorts, i) {
            q.sort_by = parse_sort_by(&s)?;
        }
        q.srs_name = srs.clone();
        q.time = time;
        queries.push(q);
    }
    Ok(GetFeatureReq {
        version,
        queries,
        stored_query: None,
        count,
        start_index,
        hits,
        output_format,
        value_reference,
    })
}

pub fn parse_srs(s: Option<&str>) -> Result<Option<Crs>, WfsError> {
    match s.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => Crs::parse(s)
            .map(Some)
            .ok_or_else(|| WfsError::invalid("srsName", format!("unsupported CRS '{s}'"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kvp_case_insensitive_and_decoding() {
        let k = Kvp::parse(
            "service=WFS&Request=GetFeature&typeNames=ns%3Aobs&SORTBY=speed+D,name&count=5",
        );
        let r = parse_kvp(&k).unwrap();
        let Request::GetFeature(g) = r else { panic!() };
        assert_eq!(g.version, Version::V200);
        assert_eq!(g.count, Some(5));
        assert_eq!(g.queries[0].type_names, vec!["ns:obs"]);
        assert_eq!(g.queries[0].sort_by.len(), 2);
        assert!(g.queries[0].sort_by[0].descending);
    }

    #[test]
    fn missing_and_invalid() {
        assert_eq!(
            parse_kvp(&Kvp::parse("request=GetCapabilities"))
                .unwrap_err()
                .code,
            ExceptionCode::MissingParameterValue
        );
        assert_eq!(
            parse_kvp(&Kvp::parse("service=WMS&request=GetCapabilities"))
                .unwrap_err()
                .code,
            ExceptionCode::InvalidParameterValue
        );
        assert_eq!(
            parse_kvp(&Kvp::parse("service=WFS&request=Foo"))
                .unwrap_err()
                .code,
            ExceptionCode::OperationNotSupported
        );
        assert_eq!(
            parse_kvp(&Kvp::parse(
                "service=WFS&request=GetCapabilities&acceptversions=3.0.0"
            ))
            .unwrap_err()
            .code,
            ExceptionCode::VersionNegotiationFailed
        );
        let r = parse_kvp(&Kvp::parse(
            "service=WFS&request=GetCapabilities&acceptversions=1.1.0,2.0.0",
        ))
        .unwrap();
        assert_eq!(r.version(), Version::V200);
    }

    #[test]
    fn bbox_axis_order() {
        // WFS 2.0 default (EPSG URI) is lat/lon
        let f = parse_bbox("10,20,11,21", &Version::V200.default_crs()).unwrap();
        let Filter::Spatial { geometry, .. } = f else {
            panic!()
        };
        let e = geometry.envelope();
        assert_eq!((e.min_x, e.min_y), (20.0, 10.0));
        // explicit EPSG:4326 short form is lon/lat
        let f = parse_bbox("10,20,11,21,EPSG:4326", &Version::V200.default_crs()).unwrap();
        let Filter::Spatial { geometry, .. } = f else {
            panic!()
        };
        assert_eq!(geometry.envelope().min_x, 10.0);
    }

    #[test]
    fn multi_query_groups() {
        assert_eq!(paren_groups("(a,b)(c)"), vec!["a,b", "c"]);
        assert_eq!(paren_groups("a,b"), vec!["a,b"]);
        let g = paren_groups("(<Filter><A>x (y)</A></Filter>)(<Filter/>)");
        assert_eq!(g.len(), 2);
        assert_eq!(g[0], "<Filter><A>x (y)</A></Filter>");
    }

    #[test]
    fn time_param() {
        assert!(
            matches!(parse_time_param("2024-01-01T00:00:00Z/2024-01-02T00:00:00Z").unwrap(), TemporalValue::Period(a, b) if b - a == 86_400_000)
        );
        assert!(matches!(
            parse_time_param("2024-01-01/").unwrap(),
            TemporalValue::Period(_, _)
        ));
        assert!(parse_time_param("nope").is_err());
    }
}
