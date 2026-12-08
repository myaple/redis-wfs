//! The redis-wfs HTTP server: wires a [`FeatureStore`](wfs_core::FeatureStore) and the
//! WFS protocol layer into a poem application with an OpenAPI description.
#![forbid(unsafe_code)]

pub mod api;
pub mod config;
pub mod metrics;

use std::sync::Arc;

use poem::middleware::Cors;
use poem::{Endpoint, EndpointExt, Route};
use poem_openapi::OpenApiService;
use wfs_core::FeatureStore;
use wfs_protocol::{Limits, ServiceMetadata, WfsService};

pub use api::AppState;
pub use config::Config;

/// Build the poem application around any feature store.
pub fn app(
    store: Arc<dyn FeatureStore>,
    meta: ServiceMetadata,
    limits: Limits,
    gzip_min_bytes: usize,
    max_body_bytes: usize,
    cors: bool,
) -> poem::endpoint::BoxEndpoint<'static> {
    let public_url = meta.public_url.clone();
    let state = Arc::new(AppState {
        wfs: WfsService::new(store, meta, limits),
        metrics: Default::default(),
        gzip_min_bytes,
        public_url,
    });
    let api = OpenApiService::new(api::Api { state }, "redis-wfs", env!("CARGO_PKG_VERSION"))
        .description(
            "OGC WFS 1.1.0 / 2.0.0 server over Redis. GML 3.1.1, GML 3.2 and GeoJSON output.",
        );
    let ui = api.swagger_ui();
    let spec = api.spec_endpoint();
    let route = Route::new()
        .nest("/", api)
        .nest("/docs", ui)
        .at("/openapi.json", spec)
        .around(move |ep, mut req| async move {
            // Bound request bodies (POST only; GETs carry no body).
            if req.method() == poem::http::Method::POST {
                let body = req
                    .take_body()
                    .into_bytes_limit(max_body_bytes)
                    .await
                    .map_err(|_| {
                        poem::Error::from_status(poem::http::StatusCode::PAYLOAD_TOO_LARGE)
                    })?;
                req.set_body(body);
            }
            ep.call(req).await.map(poem::IntoResponse::into_response)
        });
    if cors {
        route.with(Cors::new()).boxed()
    } else {
        route.boxed()
    }
}

/// Build the application from a configuration (connects to Redis).
pub async fn app_from_config(cfg: &Config) -> Result<poem::endpoint::BoxEndpoint<'static>, String> {
    let layers = cfg
        .feature_types
        .iter()
        .map(|ft| wfs_redis::RedisLayer::new(ft.def.clone(), ft.storage.clone()))
        .collect();
    let store = wfs_redis::RedisStore::connect(cfg.redis.clone(), layers)
        .await
        .map_err(|e| e.to_string())?;
    let limits = Limits {
        default_count: cfg.redis.default_count,
        max_count: cfg.redis.max_count,
    };
    Ok(app(
        Arc::new(store),
        cfg.service.clone(),
        limits,
        cfg.server.gzip_min_bytes,
        cfg.server.max_body_bytes,
        cfg.server.cors,
    ))
}
