//! Core building blocks of `redis-wfs`.
//!
//! This crate is storage- and protocol-agnostic. It defines
//!
//! * the dynamic feature model ([`Value`], [`Geometry`], [`Feature`]),
//! * feature type schemas ([`FeatureTypeDef`]),
//! * an OGC-filter-shaped predicate language ([`Filter`]) that is compiled
//!   against a schema into a fast evaluator ([`CompiledFilter`]),
//! * the [`FeatureStore`] trait every backend implements, and
//! * an in-memory reference backend ([`MemoryStore`]).
#![forbid(unsafe_code)]

pub mod crs;
pub mod error;
pub mod feature;
pub mod filter;
pub mod geometry;
pub mod memory;
pub mod query;
pub mod schema;
pub mod store;
pub mod time;
pub mod value;

pub use crs::Crs;
pub use error::StoreError;
pub use feature::Feature;
pub use filter::{
    CmpOp, CompiledFilter, Filter, SpatialOp, TemporalOp, TemporalValue, compile_filter,
};
pub use geometry::{Coord, Envelope, Geometry, GeometryKind};
pub use memory::MemoryStore;
pub use query::{Query, QueryResult, SortBy};
pub use schema::{FeatureTypeDef, FieldDef, FieldType, IndexKind};
pub use store::{FeatureStore, TypeStats};
pub use value::Value;
