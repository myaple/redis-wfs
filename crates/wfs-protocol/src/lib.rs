//! OGC Web Feature Service 1.1.0 and 2.0.0 protocol layer.
//!
//! * [`request`] / [`xmlreq`] — KVP and XML request parsing
//! * [`fes`] — Filter Encoding 1.1 / 2.0 and GML geometry parsing
//! * [`encode`] — GML 3.1.1, GML 3.2 and GeoJSON feature encoders
//! * [`docs`] — capabilities, DescribeFeatureType, stored query documents
//! * [`service::WfsService`] — HTTP-agnostic request handler over any
//!   [`FeatureStore`](wfs_core::FeatureStore)
#![forbid(unsafe_code)]

pub mod docs;
pub mod encode;
pub mod error;
pub mod fes;
pub mod fgb;
pub mod meta;
pub mod request;
pub mod service;
pub mod xml;
pub mod xmlreq;

pub use error::{ExceptionCode, WfsError};
pub use meta::ServiceMetadata;
pub use request::{OutputFormat, Request, Version};
pub use service::{Limits, RawRequest, WfsResponse, WfsService};
