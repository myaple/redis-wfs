//! Framework-agnostic WFS request handling on top of any [`FeatureStore`].

use std::sync::Arc;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use wfs_core::filter::TemporalValue;
use wfs_core::schema::normalize_property_name;
use wfs_core::time::format_timestamp;
use wfs_core::{Crs, FeatureStore, FeatureTypeDef, Filter, Query, QueryResult, TemporalOp};

use crate::docs;
use crate::encode::{self, Block, CollectionInfo, Gml};
use crate::error::{ExceptionCode, WfsError};
use crate::meta::ServiceMetadata;
use crate::request::{
    GET_FEATURE_BY_ID, GetFeatureReq, Kvp, OutputFormat, QueryReq, Request, Version, parse_kvp,
};
use crate::xml::{escape_into, local_part};
use crate::xmlreq::parse_xml_request;

/// HTTP-independent request.
#[derive(Debug, Clone, Default)]
pub struct RawRequest<'a> {
    pub post: bool,
    /// Raw (still percent-encoded) query string.
    pub query: &'a str,
    pub body: &'a [u8],
    pub content_type: Option<&'a str>,
    /// Externally visible URL of the WFS endpoint, without query string.
    pub base_url: String,
}

/// HTTP-independent response.
#[derive(Debug, Clone)]
pub struct WfsResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    /// Short operation name for logging/metrics.
    pub operation: &'static str,
    pub features: usize,
}

impl WfsResponse {
    /// Body as text (lossy for binary formats); mainly for tests and logs.
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }
}

/// Limits applied by the protocol layer.
#[derive(Debug, Clone)]
pub struct Limits {
    pub default_count: u64,
    pub max_count: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            default_count: 1000,
            max_count: 1_000_000,
        }
    }
}

/// The WFS service.
pub struct WfsService {
    store: Arc<dyn FeatureStore>,
    meta: ServiceMetadata,
    limits: Limits,
}

const QUERY_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b':')
    .remove(b',');

fn xml_ct(v: Version) -> &'static str {
    match v {
        Version::V110 => "text/xml; charset=UTF-8",
        Version::V200 => "application/xml; charset=UTF-8",
    }
}

impl WfsService {
    pub fn new(store: Arc<dyn FeatureStore>, meta: ServiceMetadata, limits: Limits) -> Self {
        WfsService {
            store,
            meta,
            limits,
        }
    }

    pub fn store(&self) -> &Arc<dyn FeatureStore> {
        &self.store
    }

    pub fn metadata(&self) -> &ServiceMetadata {
        &self.meta
    }

    /// Handle one request; never fails (errors become exception reports).
    pub async fn handle(&self, raw: RawRequest<'_>) -> WfsResponse {
        let (parsed, kvp) = self.parse(&raw);
        let version_hint = match &parsed {
            Ok(r) => r.version(),
            Err(_) => kvp
                .as_ref()
                .and_then(|k| k.get("VERSION").and_then(Version::parse))
                .unwrap_or(Version::V200),
        };
        let result = match parsed {
            Ok(req) => self.dispatch(req, &raw, kvp.as_ref()).await,
            Err(e) => Err(e),
        };
        match result {
            Ok(r) => r,
            Err(e) => {
                if e.code == ExceptionCode::NoApplicableCode {
                    tracing::error!(error = %e, "request failed");
                } else {
                    tracing::debug!(error = %e, "client error");
                }
                WfsResponse {
                    status: e.code.http_status(),
                    content_type: xml_ct(version_hint),
                    body: e.to_xml(version_hint).into_bytes(),
                    operation: "Exception",
                    features: 0,
                }
            }
        }
    }

    fn parse(&self, raw: &RawRequest) -> (Result<Request, WfsError>, Option<Kvp>) {
        // A body that starts with '<' is XML whatever the declared content type
        // (`curl --data` and some clients label XML as form data).
        let looks_xml = raw.body.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'<');
        let form = !looks_xml
            && raw.content_type.is_some_and(|c| {
                c.to_ascii_lowercase()
                    .starts_with("application/x-www-form-urlencoded")
            });
        if raw.post && !form && !raw.body.iter().all(|b| b.is_ascii_whitespace()) {
            return (parse_xml_request(raw.body), None);
        }
        let kvp = if raw.post && form {
            Kvp::parse(&String::from_utf8_lossy(raw.body))
        } else {
            Kvp::parse(raw.query)
        };
        if kvp.is_empty() {
            return (Err(WfsError::missing("request")), Some(kvp));
        }
        (parse_kvp(&kvp), Some(kvp))
    }

    async fn dispatch(
        &self,
        req: Request,
        raw: &RawRequest<'_>,
        kvp: Option<&Kvp>,
    ) -> Result<WfsResponse, WfsError> {
        let types = self.store.feature_types();
        match req {
            Request::GetCapabilities { version, sections } => Ok(WfsResponse {
                status: 200,
                content_type: xml_ct(version),
                body: docs::capabilities(
                    &self.meta,
                    &types,
                    &raw.base_url,
                    version,
                    &sections,
                    self.limits.default_count,
                )
                .into_bytes(),
                operation: "GetCapabilities",
                features: 0,
            }),
            Request::DescribeFeatureType {
                version,
                type_names,
                output_format,
            } => {
                let defs: Vec<Arc<FeatureTypeDef>> = if type_names.is_empty() {
                    types.clone()
                } else {
                    type_names
                        .iter()
                        .map(|t| self.resolve_type(t, version))
                        .collect::<Result<_, _>>()?
                };
                let refs: Vec<&FeatureTypeDef> = defs.iter().map(|d| d.as_ref()).collect();
                Ok(WfsResponse {
                    status: 200,
                    content_type: match output_format {
                        OutputFormat::Gml32 => "application/gml+xml; version=3.2",
                        _ => "text/xml; subtype=gml/3.1.1",
                    },
                    body: docs::describe_feature_type(&self.meta, &refs, output_format)
                        .into_bytes(),
                    operation: "DescribeFeatureType",
                    features: 0,
                })
            }
            Request::ListStoredQueries { version } => {
                require_v2(version)?;
                Ok(WfsResponse {
                    status: 200,
                    content_type: xml_ct(version),
                    body: docs::list_stored_queries(&self.meta, &types).into_bytes(),
                    operation: "ListStoredQueries",
                    features: 0,
                })
            }
            Request::DescribeStoredQueries { version, ids } => {
                require_v2(version)?;
                if let Some(bad) = ids.iter().find(|i| i.as_str() != GET_FEATURE_BY_ID) {
                    return Err(WfsError::invalid(
                        "storedQuery_Id",
                        format!("unknown stored query '{bad}'"),
                    ));
                }
                Ok(WfsResponse {
                    status: 200,
                    content_type: xml_ct(version),
                    body: docs::describe_stored_queries(&self.meta, &types).into_bytes(),
                    operation: "DescribeStoredQueries",
                    features: 0,
                })
            }
            Request::GetFeature(gf) => {
                if let Some(sq) = &gf.stored_query {
                    if sq.id != GET_FEATURE_BY_ID {
                        return Err(WfsError::invalid(
                            "storedQuery_Id",
                            format!("unknown stored query '{}'", sq.id),
                        ));
                    }
                    return self.get_feature_by_id(&gf).await;
                }
                self.get_feature(gf, raw, kvp).await
            }
            Request::GetPropertyValue(gf) => self.get_property_value(gf).await,
        }
    }

    fn resolve_type(&self, name: &str, v: Version) -> Result<Arc<FeatureTypeDef>, WfsError> {
        let local = local_part(name);
        self.store.feature_type(local).ok_or_else(|| {
            WfsError::invalid(
                if v == Version::V200 {
                    "typeNames"
                } else {
                    "typeName"
                },
                format!("unknown feature type '{name}'"),
            )
        })
    }

    fn time_now() -> String {
        format_timestamp(wfs_core::time::now_millis() / 1000 * 1000)
    }

    fn schema_location(&self, base_url: &str, v: Version, defs: &[&FeatureTypeDef]) -> String {
        let names: Vec<String> = defs
            .iter()
            .map(|d| format!("{}:{}", self.meta.namespace_prefix, d.name))
            .collect();
        let names = names.join(",");
        match v {
            Version::V110 => format!(
                "{} {base_url}?service=WFS&version=1.1.0&request=DescribeFeatureType&typeName={names} http://www.opengis.net/wfs http://schemas.opengis.net/wfs/1.1.0/wfs.xsd",
                self.meta.namespace_uri
            ),
            Version::V200 => format!(
                "{} {base_url}?service=WFS&version=2.0.0&request=DescribeFeatureType&typeNames={names} http://www.opengis.net/wfs/2.0 http://schemas.opengis.net/wfs/2.0/wfs.xsd http://www.opengis.net/gml/3.2 http://schemas.opengis.net/gml/3.2.1/gml.xsd",
                self.meta.namespace_uri
            ),
        }
    }

    /// Build the store query for one `wfs:Query` and type.
    fn build_query(
        &self,
        q: &QueryReq,
        def: &FeatureTypeDef,
        gf: &GetFeatureReq,
    ) -> Result<Query, WfsError> {
        let mut filter = q.filter.clone();
        if let Some(t) = q.time {
            let tf = def.time_field.clone().ok_or_else(|| {
                WfsError::invalid(
                    "time",
                    format!("feature type '{}' has no time field", def.name),
                )
            })?;
            let tv = match t {
                TemporalValue::Instant(i) => TemporalValue::Period(i, i),
                p => p,
            };
            filter = Filter::and(vec![
                filter,
                Filter::Temporal {
                    op: TemporalOp::AnyInteracts,
                    property: tf,
                    value: tv,
                },
            ]);
        }
        Ok(Query {
            type_name: def.name.clone(),
            filter,
            sort_by: q.sort_by.clone(),
            start_index: gf.start_index,
            count: Some(
                gf.count
                    .unwrap_or(self.limits.default_count)
                    .min(self.limits.max_count),
            ),
            properties: q.property_names.clone(),
            hits_only: gf.hits,
        })
    }

    fn infer_types(&self, q: &QueryReq) -> Vec<Arc<FeatureTypeDef>> {
        let all = self.store.feature_types();
        if let Filter::ResourceId(ids) = &q.filter {
            let mut out: Vec<Arc<FeatureTypeDef>> = Vec::new();
            for id in ids {
                let prefix = local_part(id.split('.').next().unwrap_or(""));
                if let Some(d) = all.iter().find(|d| d.name == prefix)
                    && !out.iter().any(|o| o.name == d.name)
                {
                    out.push(d.clone());
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
        all
    }

    async fn run_queries(
        &self,
        gf: &GetFeatureReq,
    ) -> Result<Vec<(Arc<FeatureTypeDef>, QueryResult, Crs)>, WfsError> {
        let mut jobs: Vec<(Arc<FeatureTypeDef>, &QueryReq)> = Vec::new();
        for q in &gf.queries {
            if q.type_names.is_empty() {
                for d in self.infer_types(q) {
                    jobs.push((d, q));
                }
            } else {
                for t in &q.type_names {
                    jobs.push((self.resolve_type(t, gf.version)?, q));
                }
            }
        }
        let mut remaining_start = gf.start_index;
        let mut remaining = gf
            .count
            .unwrap_or(self.limits.default_count)
            .min(self.limits.max_count);
        let mut out = Vec::with_capacity(jobs.len());
        for (def, q) in jobs {
            let crs = q.srs_name.clone().unwrap_or_else(Crs::wgs84_urn);
            let mut sq = self.build_query(q, &def, gf)?;
            if jobs_len_gt1(&gf.queries) {
                sq.start_index = remaining_start;
                sq.count = Some(remaining);
            }
            let r = self.store.query(&sq).await?;
            let returned = r.features.len() as u64;
            remaining = remaining.saturating_sub(returned);
            remaining_start = match r.number_matched {
                Some(m) => remaining_start.saturating_sub(m),
                None => 0,
            };
            out.push((def, r, crs));
        }
        Ok(out)
    }

    async fn get_feature(
        &self,
        gf: GetFeatureReq,
        raw: &RawRequest<'_>,
        kvp: Option<&Kvp>,
    ) -> Result<WfsResponse, WfsError> {
        let results = self.run_queries(&gf).await?;
        let number_matched = results
            .iter()
            .try_fold(0u64, |acc, (_, r, _)| r.number_matched.map(|m| acc + m));
        let number_returned: u64 = results
            .iter()
            .map(|(_, r, _)| r.features.len() as u64)
            .sum();
        let count = gf
            .count
            .unwrap_or(self.limits.default_count)
            .min(self.limits.max_count);
        let ts = Self::time_now();
        let (next, previous) = match kvp {
            Some(k)
                if !gf.hits
                    && (gf.version == Version::V200
                        || matches!(
                            gf.output_format,
                            OutputFormat::GeoJson | OutputFormat::FlatGeobuf
                        )) =>
            {
                let more = match number_matched {
                    Some(m) => gf.start_index + number_returned < m,
                    None => number_returned >= count && count > 0,
                };
                let next =
                    more.then(|| paging_url(&raw.base_url, k, gf.start_index + count, count));
                let prev = (gf.start_index > 0).then(|| {
                    paging_url(
                        &raw.base_url,
                        k,
                        gf.start_index.saturating_sub(count),
                        count,
                    )
                });
                (next, prev)
            }
            _ => (None, None),
        };
        let defs: Vec<&FeatureTypeDef> = results.iter().map(|(d, _, _)| d.as_ref()).collect();
        let schema_location = self.schema_location(&raw.base_url, gf.version, &defs);
        let blocks: Vec<Block> = results
            .iter()
            .map(|(d, r, c)| Block {
                def: d,
                result: r,
                crs: c.clone(),
            })
            .collect();
        let info = CollectionInfo {
            number_matched,
            number_returned,
            time_stamp: &ts,
            next: next.as_deref(),
            previous: previous.as_deref(),
            schema_location: &schema_location,
        };
        let p = &self.meta.namespace_prefix;
        let uri = &self.meta.namespace_uri;
        let body = match gf.output_format {
            OutputFormat::Gml311 => {
                encode::gml311_collection(p, uri, &blocks, &info, gf.hits).into_bytes()
            }
            OutputFormat::Gml32 => {
                encode::gml32_collection(p, uri, &blocks, &info, gf.hits).into_bytes()
            }
            OutputFormat::GeoJson => {
                encode::geojson_collection(&blocks, &info, gf.hits).into_bytes()
            }
            OutputFormat::FlatGeobuf => crate::fgb::flatgeobuf_collection(&blocks, &info, gf.hits),
        };
        Ok(WfsResponse {
            status: 200,
            content_type: gf.output_format.content_type(),
            body,
            operation: "GetFeature",
            features: number_returned as usize,
        })
    }

    async fn get_feature_by_id(&self, gf: &GetFeatureReq) -> Result<WfsResponse, WfsError> {
        let sq = gf
            .stored_query
            .as_ref()
            .ok_or_else(|| WfsError::internal("missing stored query"))?;
        let id = sq
            .param("ID")
            .ok_or_else(|| WfsError::missing("ID"))?
            .trim()
            .to_string();
        let crs = gf
            .queries
            .first()
            .and_then(|q| q.srs_name.clone())
            .unwrap_or_else(Crs::wgs84_urn);
        let mut probe = QueryReq::new(vec![]);
        probe.filter = Filter::ResourceId(vec![id.clone()]);
        for def in self.infer_types(&probe) {
            let mut q = Query::new(def.name.clone());
            q.filter = Filter::ResourceId(vec![id.clone()]);
            q.count = Some(1);
            let r = self.store.query(&q).await?;
            if r.features.is_empty() {
                continue;
            }
            let block = Block {
                def: &def,
                result: &r,
                crs: crs.clone(),
            };
            let body = match gf.output_format {
                OutputFormat::GeoJson => {
                    let mut s = String::new();
                    let f = &r.features[0];
                    encode::write_geojson_feature(
                        &mut s,
                        &def,
                        f,
                        &r.selected_fields,
                        r.include_geometry,
                        &crs,
                    );
                    s.push('\n');
                    s.into_bytes()
                }
                OutputFormat::FlatGeobuf => {
                    let ts = Self::time_now();
                    let info = CollectionInfo {
                        number_matched: Some(1),
                        number_returned: 1,
                        time_stamp: &ts,
                        next: None,
                        previous: None,
                        schema_location: "",
                    };
                    crate::fgb::flatgeobuf_collection(std::slice::from_ref(&block), &info, false)
                }
                OutputFormat::Gml311 => encode::gml_standalone_feature(
                    &self.meta.namespace_prefix,
                    &self.meta.namespace_uri,
                    &block,
                    Gml::V311,
                )
                .into_bytes(),
                OutputFormat::Gml32 => encode::gml_standalone_feature(
                    &self.meta.namespace_prefix,
                    &self.meta.namespace_uri,
                    &block,
                    Gml::V32,
                )
                .into_bytes(),
            };
            return Ok(WfsResponse {
                status: 200,
                content_type: gf.output_format.content_type(),
                body,
                operation: "GetFeatureById",
                features: 1,
            });
        }
        Err(WfsError::new(
            ExceptionCode::NotFound,
            Some("ID"),
            format!("no feature with identifier '{id}'"),
        ))
    }

    async fn get_property_value(&self, mut gf: GetFeatureReq) -> Result<WfsResponse, WfsError> {
        require_v2(gf.version)?;
        let vr = gf
            .value_reference
            .clone()
            .ok_or_else(|| WfsError::missing("valueReference"))?;
        let prop = normalize_property_name(&vr).to_string();
        let is_id = matches!(prop.as_str(), "@gml:id" | "@id");
        if gf.stored_query.is_some() {
            return Err(WfsError::new(
                ExceptionCode::OptionNotSupported,
                Some("storedQuery"),
                "stored queries are not supported with GetPropertyValue",
            ));
        }
        for q in &mut gf.queries {
            q.property_names = if is_id {
                Some(vec![])
            } else {
                Some(vec![prop.clone()])
            };
        }
        // Validate the reference against each type.
        let results = self.run_queries(&gf).await.map_err(|e| {
            if e.code == ExceptionCode::InvalidParameterValue
                && e.locator.as_deref() == Some("filter")
                && e.message.contains(&vr)
            {
                WfsError::invalid("valueReference", e.message)
            } else {
                e
            }
        })?;
        let number_matched = results
            .iter()
            .try_fold(0u64, |acc, (_, r, _)| r.number_matched.map(|m| acc + m));
        let mut out = String::with_capacity(4096);
        let p = &self.meta.namespace_prefix;
        out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<wfs:ValueCollection xmlns:wfs=\"http://www.opengis.net/wfs/2.0\" xmlns:gml=\"http://www.opengis.net/gml/3.2\" xmlns:");
        out.push_str(p);
        out.push_str("=\"");
        escape_into(&mut out, &self.meta.namespace_uri);
        out.push_str("\" numberMatched=\"");
        match number_matched {
            Some(n) => out.push_str(&n.to_string()),
            None => out.push_str("unknown"),
        }
        let mut members = String::new();
        let mut returned = 0u64;
        for (def, r, crs) in &results {
            let geom = def.is_geometry_property(&prop);
            let field = def.field_index(&prop);
            if !is_id && !geom && field.is_none() {
                return Err(WfsError::invalid(
                    "valueReference",
                    format!("unknown property '{vr}'"),
                ));
            }
            for f in &r.features {
                if is_id {
                    members.push_str("<wfs:member>");
                    escape_into(&mut members, &def.name);
                    members.push('.');
                    escape_into(&mut members, &f.id);
                    members.push_str("</wfs:member>");
                    returned += 1;
                } else if geom {
                    if let Some(g) = &f.geometry {
                        members.push_str("<wfs:member>");
                        encode::write_gml_geometry(
                            &mut members,
                            g,
                            crs,
                            Gml::V32,
                            &format!("{}.{}.geom", def.name, f.id),
                            true,
                        );
                        members.push_str("</wfs:member>");
                        returned += 1;
                    }
                } else if let Some(i) = field {
                    let v = f.prop(i);
                    if !v.is_null() {
                        members.push_str("<wfs:member>");
                        encode::write_value_xml(&mut members, v);
                        members.push_str("</wfs:member>");
                        returned += 1;
                    }
                }
            }
        }
        out.push_str("\" numberReturned=\"");
        out.push_str(&if gf.hits { 0 } else { returned }.to_string());
        out.push_str("\" timeStamp=\"");
        out.push_str(&Self::time_now());
        out.push_str("\">");
        if !gf.hits {
            out.push_str(&members);
        }
        out.push_str("</wfs:ValueCollection>\n");
        Ok(WfsResponse {
            status: 200,
            content_type: "application/gml+xml; version=3.2",
            body: out.into_bytes(),
            operation: "GetPropertyValue",
            features: returned as usize,
        })
    }
}

fn jobs_len_gt1(q: &[QueryReq]) -> bool {
    q.len() > 1 || q.first().is_some_and(|q| q.type_names.len() > 1)
}

fn require_v2(v: Version) -> Result<(), WfsError> {
    if v == Version::V200 {
        Ok(())
    } else {
        Err(WfsError::new(
            ExceptionCode::OperationNotSupported,
            Some("request"),
            "operation requires WFS 2.0.0",
        ))
    }
}

/// Re-encode the request with a new STARTINDEX/COUNT.
fn paging_url(base: &str, kvp: &Kvp, start: u64, count: u64) -> String {
    let mut s = String::with_capacity(base.len() + 256);
    s.push_str(base);
    s.push('?');
    let mut first = true;
    for (k, v) in kvp.pairs() {
        if matches!(k.as_str(), "STARTINDEX" | "COUNT" | "MAXFEATURES") {
            continue;
        }
        if !first {
            s.push('&');
        }
        first = false;
        s.push_str(&k.to_ascii_lowercase());
        s.push('=');
        s.extend(utf8_percent_encode(v, QUERY_ENCODE));
    }
    s.push_str(&format!("&startIndex={start}&count={count}"));
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use wfs_core::schema::GeometryDef;
    use wfs_core::{Coord, Feature, FieldDef, FieldType, Geometry, IndexKind, MemoryStore, Value};

    fn service() -> WfsService {
        let store = MemoryStore::new();
        let mut d = FeatureTypeDef::new(
            "obs",
            GeometryDef::default(),
            vec![
                FieldDef::new("t", FieldType::DateTime),
                FieldDef::new("kind", FieldType::String).indexed(IndexKind::Tag),
                FieldDef::new("speed", FieldType::Float),
            ],
        )
        .with_time_field("t");
        d.finalize().unwrap();
        store.add_type(d);
        for i in 0..20 {
            store
                .insert(
                    "obs",
                    Feature::new(
                        i.to_string(),
                        Some(Geometry::Point(Coord::new(i as f64, i as f64 / 2.0))),
                        vec![
                            Value::DateTime(i * 1000),
                            Value::Str(if i % 2 == 0 { "ship" } else { "plane" }.into()),
                            Value::Float(i as f64),
                        ],
                    ),
                )
                .unwrap();
        }
        let meta = ServiceMetadata {
            namespace_prefix: "ns".into(),
            namespace_uri: "http://example.com/ns".into(),
            ..Default::default()
        };
        WfsService::new(
            Arc::new(store),
            meta,
            Limits {
                default_count: 5,
                max_count: 100,
            },
        )
    }

    async fn get(s: &WfsService, q: &str) -> WfsResponse {
        s.handle(RawRequest {
            query: q,
            base_url: "http://localhost/wfs".into(),
            ..Default::default()
        })
        .await
    }

    #[tokio::test]
    async fn capabilities_both_versions() {
        let s = service();
        for v in ["1.1.0", "2.0.0"] {
            let r = get(
                &s,
                &format!("service=WFS&request=GetCapabilities&version={v}"),
            )
            .await;
            assert_eq!(r.status, 200);
            assert!(r.text().contains("ns:obs"));
            crate::xml::parse(&r.body).unwrap();
        }
    }

    #[tokio::test]
    async fn get_feature_flatgeobuf() {
        use flatgeobuf::{FallibleStreamingIterator, FgbReader};
        let s = service();
        let r = get(
            &s,
            "service=WFS&version=2.0.0&request=GetFeature&typeNames=ns:obs&count=3&startIndex=3&outputFormat=application/flatgeobuf",
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.text());
        assert_eq!(r.content_type, "application/flatgeobuf");
        assert_eq!(r.features, 3);
        let mut cur = std::io::Cursor::new(&r.body);
        let rd = FgbReader::open(&mut cur).unwrap();
        assert_eq!(rd.header().features_count(), 3);
        let meta: serde_json::Value =
            serde_json::from_str(rd.header().metadata().unwrap()).unwrap();
        assert_eq!(meta["numberMatched"], 20);
        assert!(meta["next"].as_str().unwrap().contains("startIndex=6"));
        assert!(meta["previous"].is_string());
        let mut it = rd.select_all_seq().unwrap();
        let mut n = 0;
        while it.next().unwrap().is_some() {
            n += 1;
        }
        assert_eq!(n, 3);

        // GetFeatureById and capabilities advertise/accept it too.
        let r = get(
            &s,
            "service=WFS&version=2.0.0&request=GetFeature&storedQuery_id=urn:ogc:def:query:OGC-WFS::GetFeatureById&ID=obs.4&outputFormat=fgb",
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.text());
        assert!(r.body.starts_with(&crate::fgb::MAGIC));
        let r = get(&s, "service=WFS&request=GetCapabilities&version=2.0.0").await;
        assert!(r.text().contains("application/flatgeobuf"));
    }

    #[tokio::test]
    async fn get_feature_paging_and_formats() {
        let s = service();
        let r = get(
            &s,
            "service=WFS&version=2.0.0&request=GetFeature&typeNames=ns:obs&count=3&startIndex=3",
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.text());
        assert!(
            r.text()
                .contains("numberMatched=\"20\" numberReturned=\"3\"")
        );
        assert!(r.text().contains("next=\"http://localhost/wfs?"));
        assert!(r.text().contains("previous="));
        let r = get(&s, "service=WFS&version=1.1.0&request=GetFeature&typeName=obs&maxFeatures=2&outputFormat=application/json").await;
        let v: serde_json::Value = serde_json::from_str(&r.text()).unwrap();
        assert_eq!(v["features"].as_array().unwrap().len(), 2);
        let r = get(
            &s,
            "service=WFS&version=2.0.0&request=GetFeature&typeNames=obs&resultType=hits",
        )
        .await;
        assert!(
            r.text()
                .contains("numberMatched=\"20\" numberReturned=\"0\"")
        );
        let r = get(&s, "service=WFS&version=2.0.0&request=GetFeature&typeNames=obs&bbox=0,0,2,5,EPSG:4326&count=100").await;
        assert!(r.text().contains("numberMatched=\"3\""), "{}", r.text());
    }

    #[tokio::test]
    async fn errors_and_stored_queries() {
        let s = service();
        let r = get(
            &s,
            "service=WFS&version=2.0.0&request=GetFeature&typeNames=nope",
        )
        .await;
        assert_eq!(r.status, 400);
        assert!(r.text().contains("InvalidParameterValue"));
        let r = get(&s, "service=WFS&version=2.0.0&request=GetFeature&storedQuery_id=urn:ogc:def:query:OGC-WFS::GetFeatureById&ID=obs.4").await;
        assert_eq!(r.status, 200);
        assert!(r.text().contains("gml:id=\"obs.4\""));
        let r = get(&s, "service=WFS&version=2.0.0&request=GetFeature&storedQuery_id=urn:ogc:def:query:OGC-WFS::GetFeatureById&ID=obs.400").await;
        assert_eq!(r.status, 404);
        let r = get(&s, "service=WFS&version=2.0.0&request=ListStoredQueries").await;
        assert!(r.text().contains(GET_FEATURE_BY_ID));
        let r = get(&s, "service=WFS&version=2.0.0&request=GetPropertyValue&typeNames=obs&valueReference=kind&count=2").await;
        assert!(
            r.text().contains("<wfs:member>ship</wfs:member>"),
            "{}",
            r.text()
        );
        let r = get(
            &s,
            "service=WFS&version=2.0.0&request=DescribeFeatureType&typeNames=ns:obs",
        )
        .await;
        assert!(
            r.text()
                .contains("<xsd:element name=\"obs\" type=\"ns:obsType\"")
        );
        let r = get(
            &s,
            "service=WFS&version=2.0.0&request=GetFeature&typeNames=obs&resourceId=obs.1,obs.2",
        )
        .await;
        assert!(r.text().contains("numberMatched=\"2\""));
        let r = get(
            &s,
            "service=WFS&version=2.0.0&request=GetFeature&resourceId=obs.7",
        )
        .await;
        assert!(r.text().contains("numberMatched=\"1\""), "{}", r.text());
        let r = get(&s, "service=WFS&version=2.0.0&request=GetFeature&typeNames=obs&time=1970-01-01T00:00:02Z/1970-01-01T00:00:04Z").await;
        assert!(r.text().contains("numberMatched=\"3\""), "{}", r.text());
    }

    #[tokio::test]
    async fn post_xml() {
        let s = service();
        let body = br#"<wfs:GetFeature service="WFS" version="2.0.0" count="100" xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:fes="http://www.opengis.net/fes/2.0"><wfs:Query typeNames="ns:obs"><fes:Filter><fes:PropertyIsEqualTo><fes:ValueReference>kind</fes:ValueReference><fes:Literal>ship</fes:Literal></fes:PropertyIsEqualTo></fes:Filter></wfs:Query></wfs:GetFeature>"#;
        let r = s
            .handle(RawRequest {
                post: true,
                body,
                base_url: "http://x/wfs".into(),
                ..Default::default()
            })
            .await;
        assert!(r.text().contains("numberMatched=\"10\""), "{}", r.text());
        let r = s
            .handle(RawRequest {
                post: true,
                body: b"<bad",
                base_url: "http://x/wfs".into(),
                ..Default::default()
            })
            .await;
        assert_eq!(r.status, 400);
        assert!(r.text().contains("OperationParsingFailed"));
    }
}
