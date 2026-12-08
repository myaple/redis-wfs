//! Storage configuration.

use serde::{Deserialize, Serialize};

/// How the geometry is stored inside a record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "encoding", rename_all = "lowercase")]
pub enum GeometryEncoding {
    /// Two numeric attributes (points only).
    #[serde(alias = "lon_lat", alias = "point")]
    LonLat {
        #[serde(default = "default_lon")]
        lon_field: String,
        #[serde(default = "default_lat")]
        lat_field: String,
    },
    /// Well-Known Text attribute.
    Wkt {
        #[serde(default = "default_geom")]
        field: String,
    },
    /// Well-Known Binary attribute (raw bytes or hex).
    Wkb {
        #[serde(default = "default_geom")]
        field: String,
    },
    /// GeoJSON geometry attribute (JSON text in a hash, nested object in JSON records).
    #[serde(alias = "geo_json")]
    GeoJson {
        #[serde(default = "default_geom")]
        field: String,
    },
}

fn default_lon() -> String {
    "lon".into()
}
fn default_lat() -> String {
    "lat".into()
}
fn default_geom() -> String {
    "geom".into()
}

impl Default for GeometryEncoding {
    fn default() -> Self {
        GeometryEncoding::LonLat {
            lon_field: default_lon(),
            lat_field: default_lat(),
        }
    }
}

/// Record layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodecKind {
    /// One Redis hash per record (`HSET`), fetched with `HMGET` (supports projection).
    #[default]
    Hash,
    /// One JSON document per record stored as a plain string (`SET`/`GET`).
    Json,
}

/// Per feature type storage settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedisTypeConfig {
    /// Key namespace; keys look like `{key_prefix}:{type}:...`.
    #[serde(default = "default_prefix")]
    pub key_prefix: String,
    /// Width of a time bucket. `0` disables bucketing (single bucket `0`).
    #[serde(default = "default_bucket")]
    pub bucket_seconds: u64,
    /// Records older than this are hidden even if not yet expired.
    #[serde(default)]
    pub retention_seconds: Option<u64>,
    #[serde(default)]
    pub codec: CodecKind,
    #[serde(default)]
    pub geometry: GeometryEncoding,
    /// Largest half-width/height (degrees) of any non-point geometry; spatial index
    /// searches are widened by this amount because only representative points are indexed.
    #[serde(default)]
    pub max_feature_extent_deg: f64,
}

fn default_prefix() -> String {
    "wfs".into()
}
fn default_bucket() -> u64 {
    3600
}

impl Default for RedisTypeConfig {
    fn default() -> Self {
        RedisTypeConfig {
            key_prefix: default_prefix(),
            bucket_seconds: default_bucket(),
            retention_seconds: None,
            codec: CodecKind::Hash,
            geometry: GeometryEncoding::default(),
            max_feature_extent_deg: 0.0,
        }
    }
}

/// Store-wide settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedisStoreConfig {
    #[serde(default = "default_url")]
    pub url: String,
    /// Read replicas. Queries are spread round-robin over the primary and replicas,
    /// each query pinned to one server.
    #[serde(default)]
    pub replica_urls: Vec<String>,
    /// Number of multiplexed connections.
    #[serde(default = "default_pool")]
    pub pool_size: usize,
    /// Count used when a request specifies none.
    #[serde(default = "default_count")]
    pub default_count: u64,
    /// Hard upper bound on features per response.
    #[serde(default = "default_max_count")]
    pub max_count: u64,
    /// Upper bound on index candidates a single query may evaluate.
    #[serde(default = "default_max_candidates")]
    pub max_candidates: u64,
    /// Records per pipelined fetch batch.
    #[serde(default = "default_batch")]
    pub fetch_batch: usize,
    /// Max spatial index ranges per bucket scan.
    #[serde(default = "default_ranges")]
    pub max_spatial_ranges: usize,
    /// Upper bound for the adaptive refinement of dense bounding boxes.
    #[serde(default = "default_refined_ranges")]
    pub max_refined_ranges: usize,
}

fn default_refined_ranges() -> usize {
    1024
}

fn default_url() -> String {
    "redis://127.0.0.1:6379".into()
}
fn default_pool() -> usize {
    8
}
fn default_count() -> u64 {
    1000
}
fn default_max_count() -> u64 {
    1_000_000
}
fn default_max_candidates() -> u64 {
    20_000_000
}
fn default_batch() -> usize {
    1000
}
fn default_ranges() -> usize {
    32
}

impl Default for RedisStoreConfig {
    fn default() -> Self {
        RedisStoreConfig {
            url: default_url(),
            replica_urls: Vec::new(),
            max_refined_ranges: default_refined_ranges(),
            pool_size: default_pool(),
            default_count: default_count(),
            max_count: default_max_count(),
            max_candidates: default_max_candidates(),
            fetch_batch: default_batch(),
            max_spatial_ranges: default_ranges(),
        }
    }
}
