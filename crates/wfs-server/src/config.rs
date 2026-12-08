//! Server configuration (TOML).

use serde::Deserialize;
use wfs_core::FeatureTypeDef;
use wfs_protocol::ServiceMetadata;
use wfs_redis::{RedisStoreConfig, RedisTypeConfig};

#[derive(Debug, Clone, Deserialize)]
pub struct ServerSection {
    #[serde(default = "default_bind")]
    pub bind: String,
    /// Maximum accepted request body (POST) in bytes.
    #[serde(default = "default_body")]
    pub max_body_bytes: usize,
    /// gzip responses larger than this many bytes when the client accepts gzip (0 = off).
    #[serde(default = "default_gzip")]
    pub gzip_min_bytes: usize,
    /// Allow cross-origin requests (adds permissive CORS headers).
    #[serde(default = "default_true")]
    pub cors: bool,
}

fn default_bind() -> String {
    "0.0.0.0:8080".into()
}
fn default_body() -> usize {
    10 * 1024 * 1024
}
fn default_gzip() -> usize {
    16 * 1024
}
fn default_true() -> bool {
    true
}

impl Default for ServerSection {
    fn default() -> Self {
        ServerSection {
            bind: default_bind(),
            max_body_bytes: default_body(),
            gzip_min_bytes: default_gzip(),
            cors: true,
        }
    }
}

/// A feature type entry: schema plus storage layout.
#[derive(Debug, Clone, Deserialize)]
pub struct FeatureTypeEntry {
    #[serde(flatten)]
    pub def: FeatureTypeDef,
    #[serde(default)]
    pub storage: RedisTypeConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub server: ServerSection,
    #[serde(default)]
    pub service: ServiceMetadata,
    #[serde(default)]
    pub redis: RedisStoreConfig,
    #[serde(default)]
    pub feature_types: Vec<FeatureTypeEntry>,
}

impl Config {
    pub fn from_toml(s: &str) -> Result<Config, String> {
        let mut c: Config = toml::from_str(s).map_err(|e| format!("invalid configuration: {e}"))?;
        if c.feature_types.is_empty() {
            return Err("configuration declares no [[feature_types]]".into());
        }
        let mut names = std::collections::HashSet::new();
        for ft in &mut c.feature_types {
            ft.def.finalize()?;
            if !names.insert(ft.def.name.clone()) {
                return Err(format!("duplicate feature type '{}'", ft.def.name));
            }
            if ft.def.geometry.kind != wfs_core::GeometryKind::Point
                && matches!(
                    ft.storage.geometry,
                    wfs_redis::GeometryEncoding::LonLat { .. }
                )
            {
                return Err(format!(
                    "feature type '{}': lonlat geometry encoding requires kind = \"Point\"",
                    ft.def.name
                ));
            }
        }
        Ok(c)
    }

    pub fn load(path: &std::path::Path) -> Result<Config, String> {
        let s = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Self::from_toml(&s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_parses() {
        let c = Config::from_toml(include_str!("../../../config/example.toml")).unwrap();
        assert_eq!(c.feature_types[0].def.name, "observations");
        assert!(c.feature_types[0].def.time_index().is_some());
        assert!(c.feature_types[0].def.fields.len() >= 15);
    }
}
