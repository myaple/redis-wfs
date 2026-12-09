//! HTTP API: the WFS endpoint plus health, metadata and metrics, described with
//! OpenAPI via poem-openapi.

use std::io::Write as _;
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use poem::http::{HeaderValue, StatusCode, header};
use poem::{IntoResponse, Request, Response};
use poem_openapi::param::{Path, Query};
use poem_openapi::payload::{Binary, Json, PlainText};
use poem_openapi::registry::{
    MetaMediaType, MetaResponse, MetaResponses, MetaSchema, MetaSchemaRef, Registry,
};
use poem_openapi::{ApiResponse, Object, OpenApi, Tags};
use wfs_protocol::{RawRequest, WfsResponse, WfsService};

use crate::metrics::Metrics;

/// Shared state.
pub struct AppState {
    pub wfs: WfsService,
    pub metrics: Metrics,
    pub gzip_min_bytes: usize,
    pub public_url: Option<String>,
}

#[derive(Tags)]
enum ApiTags {
    /// OGC Web Feature Service 1.1.0 / 2.0.0
    Wfs,
    /// Operations and introspection
    Ops,
}

/// A WFS document (GML, GeoJSON, XML schema, capabilities or exception report).
pub struct WfsHttp {
    resp: WfsResponse,
    gzip: bool,
}

fn string_schema() -> MetaSchemaRef {
    MetaSchemaRef::Inline(Box::new(MetaSchema::new("string")))
}

impl ApiResponse for WfsHttp {
    fn meta() -> MetaResponses {
        let media = |ct: &'static str| MetaMediaType {
            content_type: ct,
            schema: string_schema(),
        };
        let exc = |status: u16, description: &'static str| MetaResponse {
            description,
            status: Some(status),
            status_range: None,
            content: vec![media("application/xml")],
            headers: vec![],
        };
        MetaResponses {
            responses: vec![
                MetaResponse {
                    description: "WFS response: capabilities, XML schema, GML 3.1.1/3.2, GeoJSON or FlatGeobuf feature collection",
                    status: Some(200),
                    status_range: None,
                    content: vec![
                        media("application/gml+xml; version=3.2"),
                        media("text/xml; subtype=gml/3.1.1"),
                        media("application/json"),
                        media("application/flatgeobuf"),
                        media("application/xml"),
                    ],
                    headers: vec![],
                },
                exc(
                    400,
                    "OWS ExceptionReport (invalid or missing parameter, parse failure)",
                ),
                exc(
                    403,
                    "OWS ExceptionReport (OperationProcessingFailed, e.g. query too broad)",
                ),
                exc(404, "OWS ExceptionReport (NotFound, GetFeatureById)"),
                exc(
                    500,
                    "OWS ExceptionReport (NoApplicableCode, backend failure)",
                ),
                exc(501, "OWS ExceptionReport (OperationNotSupported)"),
            ],
        }
    }

    fn register(_registry: &mut Registry) {}
}

impl IntoResponse for WfsHttp {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.resp.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut builder = Response::builder()
            .status(status)
            .content_type(self.resp.content_type);
        let body = self.resp.body;
        if self.gzip {
            let mut enc = flate2::write::GzEncoder::new(
                Vec::with_capacity(body.len() / 6),
                flate2::Compression::fast(),
            );
            if enc.write_all(&body).is_ok()
                && let Ok(z) = enc.finish()
            {
                builder =
                    builder.header(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
                return builder.header(header::VARY, "Accept-Encoding").body(z);
            }
        }
        builder.body(body)
    }
}

#[derive(Object)]
struct Health {
    status: String,
}

#[derive(Object)]
struct FieldInfo {
    name: String,
    #[oai(rename = "type")]
    ty: String,
    index: String,
}

#[derive(Object)]
struct FeatureTypeInfo {
    name: String,
    qualified_name: String,
    title: String,
    geometry_property: String,
    geometry_type: String,
    time_field: Option<String>,
    extent: Vec<f64>,
    fields: Vec<FieldInfo>,
}

#[derive(Object)]
struct Stats {
    feature_count: u64,
    partitions: u64,
    oldest: Option<String>,
    newest: Option<String>,
}

#[derive(ApiResponse)]
enum ReadyResponse {
    /// Redis is reachable
    #[oai(status = 200)]
    Ready(Json<Health>),
    /// Redis is not reachable
    #[oai(status = 503)]
    NotReady(Json<Health>),
}

#[derive(ApiResponse)]
enum StatsResponse {
    #[oai(status = 200)]
    Ok(Json<Stats>),
    #[oai(status = 404)]
    NotFound(PlainText<String>),
    #[oai(status = 500)]
    Error(PlainText<String>),
}

pub struct Api {
    pub state: Arc<AppState>,
}

fn base_url(req: &Request, public: &Option<String>) -> String {
    if let Some(p) = public {
        return p.trim_end_matches('?').to_string();
    }
    let h = req.headers();
    let get = |n: &str| {
        h.get(n)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(',').next().unwrap_or(s).trim().to_string())
    };
    let proto = get("x-forwarded-proto").unwrap_or_else(|| "http".into());
    let host = get("x-forwarded-host")
        .or_else(|| get("host"))
        .unwrap_or_else(|| "localhost".into());
    let prefix = get("x-forwarded-prefix").unwrap_or_default();
    format!("{proto}://{host}{}/wfs", prefix.trim_end_matches('/'))
}

fn accepts_gzip(req: &Request) -> bool {
    req.headers()
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',').any(|e| {
                e.trim()
                    .split(';')
                    .next()
                    .is_some_and(|x| x.trim().eq_ignore_ascii_case("gzip"))
            })
        })
}

impl Api {
    async fn run(&self, req: &Request, post: bool, body: &[u8]) -> WfsHttp {
        let st = &self.state;
        st.metrics.start();
        let t0 = Instant::now();
        let raw = RawRequest {
            post,
            query: req.uri().query().unwrap_or(""),
            body,
            content_type: req
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            base_url: base_url(req, &st.public_url),
        };
        let resp = st.wfs.handle(raw).await;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        st.metrics.finish(
            resp.operation,
            resp.status,
            ms,
            resp.features,
            resp.body.len(),
        );
        tracing::info!(
            op = resp.operation,
            status = resp.status,
            features = resp.features,
            bytes = resp.body.len(),
            ms = format!("{ms:.2}"),
            "wfs"
        );
        let gzip =
            st.gzip_min_bytes > 0 && resp.body.len() >= st.gzip_min_bytes && accepts_gzip(req);
        WfsHttp { resp, gzip }
    }
}

#[OpenApi]
impl Api {
    /// WFS (KVP encoding)
    ///
    /// OGC WFS 1.1.0 and 2.0.0 key-value-pair requests. Parameter names are
    /// case-insensitive; the documented parameters are the most common ones, any other
    /// WFS parameter (FILTER, RESOURCEID, PROPERTYNAME, STOREDQUERY_ID, ...) is accepted.
    /// Vendor extension: `TIME=start/end` filters on the feature type's time field.
    #[oai(path = "/wfs", method = "get", tag = "ApiTags::Wfs")]
    #[allow(clippy::too_many_arguments, unused_variables)]
    async fn wfs_get(
        &self,
        req: &Request,
        /// Always `WFS`
        service: Query<Option<String>>,
        /// GetCapabilities, DescribeFeatureType, GetFeature, GetPropertyValue, ListStoredQueries, DescribeStoredQueries
        request: Query<Option<String>>,
        /// 2.0.0 (default) or 1.1.0
        version: Query<Option<String>>,
        /// Feature type name(s), e.g. `wfs_redis:observations`
        #[oai(name = "typeNames")]
        type_names: Query<Option<String>>,
        /// `minx,miny,maxx,maxy[,crs]` (axis order per CRS; append `EPSG:4326` for lon/lat)
        bbox: Query<Option<String>>,
        /// Maximum features (2.0 `COUNT`, 1.1 `MAXFEATURES`)
        count: Query<Option<String>>,
        /// Zero-based paging offset
        #[oai(name = "startIndex")]
        start_index: Query<Option<String>>,
        /// e.g. `speed DESC,observed_at ASC`
        #[oai(name = "sortBy")]
        sort_by: Query<Option<String>>,
        /// `application/gml+xml; version=3.2`, `text/xml; subtype=gml/3.1.1`, `application/json`,
        /// `application/flatgeobuf`
        #[oai(name = "outputFormat")]
        output_format: Query<Option<String>>,
        /// `results` or `hits`
        #[oai(name = "resultType")]
        result_type: Query<Option<String>>,
        /// Vendor extension: ISO-8601 instant or `start/end` period on the time field
        time: Query<Option<String>>,
    ) -> WfsHttp {
        self.run(req, false, &[]).await
    }

    /// WFS (XML / form POST encoding)
    ///
    /// XML-encoded WFS 1.1.0 / 2.0.0 requests (GetFeature with ogc:/fes:Filter, ...) or
    /// `application/x-www-form-urlencoded` KVP.
    #[oai(path = "/wfs", method = "post", tag = "ApiTags::Wfs")]
    async fn wfs_post(&self, req: &Request, body: Binary<Bytes>) -> WfsHttp {
        self.run(req, true, &body.0).await
    }

    /// Liveness probe
    #[oai(path = "/health", method = "get", tag = "ApiTags::Ops")]
    async fn health(&self) -> Json<Health> {
        Json(Health {
            status: "ok".into(),
        })
    }

    /// Readiness probe (checks Redis)
    #[oai(path = "/ready", method = "get", tag = "ApiTags::Ops")]
    async fn ready(&self) -> ReadyResponse {
        match self.state.wfs.store().health().await {
            Ok(()) => ReadyResponse::Ready(Json(Health {
                status: "ready".into(),
            })),
            Err(e) => ReadyResponse::NotReady(Json(Health {
                status: e.to_string(),
            })),
        }
    }

    /// Served feature types and their schemas
    #[oai(path = "/api/feature-types", method = "get", tag = "ApiTags::Ops")]
    async fn feature_types(&self) -> Json<Vec<FeatureTypeInfo>> {
        let prefix = &self.state.wfs.metadata().namespace_prefix;
        Json(
            self.state
                .wfs
                .store()
                .feature_types()
                .iter()
                .map(|d| FeatureTypeInfo {
                    name: d.name.clone(),
                    qualified_name: format!("{prefix}:{}", d.name),
                    title: d.title().to_string(),
                    geometry_property: d.geometry.name.clone(),
                    geometry_type: format!("{:?}", d.geometry.kind),
                    time_field: d.time_field.clone(),
                    extent: d.extent().to_vec(),
                    fields: d
                        .fields
                        .iter()
                        .map(|f| FieldInfo {
                            name: f.name.clone(),
                            ty: format!("{:?}", f.ty).to_lowercase(),
                            index: format!("{:?}", f.index).to_lowercase(),
                        })
                        .collect(),
                })
                .collect(),
        )
    }

    /// Live feature counts per feature type
    #[oai(
        path = "/api/feature-types/:name/stats",
        method = "get",
        tag = "ApiTags::Ops"
    )]
    async fn stats(&self, name: Path<String>) -> StatsResponse {
        match self.state.wfs.store().stats(&name.0).await {
            Ok(s) => StatsResponse::Ok(Json(Stats {
                feature_count: s.feature_count,
                partitions: s.partitions,
                oldest: s.oldest.map(wfs_core::time::format_timestamp),
                newest: s.newest.map(wfs_core::time::format_timestamp),
            })),
            Err(wfs_core::StoreError::UnknownType(t)) => {
                StatsResponse::NotFound(PlainText(format!("unknown feature type '{t}'")))
            }
            Err(e) => StatsResponse::Error(PlainText(e.to_string())),
        }
    }

    /// Prometheus metrics
    #[oai(path = "/metrics", method = "get", tag = "ApiTags::Ops")]
    async fn metrics(&self) -> PlainText<String> {
        PlainText(self.state.metrics.render())
    }
}
