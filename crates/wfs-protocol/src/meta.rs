//! Service metadata advertised in capabilities documents.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceMetadata {
    #[serde(default = "default_title")]
    pub title: String,
    #[serde(default, rename = "abstract")]
    pub abstract_: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub provider_name: String,
    #[serde(default)]
    pub provider_site: String,
    #[serde(default)]
    pub contact_name: String,
    #[serde(default)]
    pub contact_email: String,
    #[serde(default = "default_none")]
    pub fees: String,
    #[serde(default = "default_none")]
    pub access_constraints: String,
    /// XML namespace prefix of all feature types.
    #[serde(default = "default_prefix")]
    pub namespace_prefix: String,
    /// XML namespace URI of all feature types.
    #[serde(default = "default_uri")]
    pub namespace_uri: String,
    /// Externally visible base URL of the WFS endpoint (e.g. `https://host/wfs`).
    /// When unset it is derived from each request's Host / X-Forwarded-* headers.
    #[serde(default)]
    pub public_url: Option<String>,
}

fn default_title() -> String {
    "redis-wfs".into()
}
fn default_none() -> String {
    "NONE".into()
}
fn default_prefix() -> String {
    "wfs_redis".into()
}
fn default_uri() -> String {
    "https://github.com/myaple/redis-wfs".into()
}

impl Default for ServiceMetadata {
    fn default() -> Self {
        ServiceMetadata {
            title: default_title(),
            abstract_: "High performance WFS 1.1/2.0 over Redis".into(),
            keywords: vec!["WFS".into(), "Redis".into()],
            provider_name: String::new(),
            provider_site: String::new(),
            contact_name: String::new(),
            contact_email: String::new(),
            fees: default_none(),
            access_constraints: default_none(),
            namespace_prefix: default_prefix(),
            namespace_uri: default_uri(),
            public_url: None,
        }
    }
}
