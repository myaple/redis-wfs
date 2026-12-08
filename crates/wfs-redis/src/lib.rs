//! A [`FeatureStore`](wfs_core::FeatureStore) backed by Redis.
//!
//! See `docs/DATA_MODEL.md` in the repository for the full key layout. In short,
//! every feature type is partitioned into fixed-width **time buckets**; each bucket
//! owns a handful of sorted sets / sets that index the records of that bucket:
//!
//! | key | type | content |
//! |-----|------|---------|
//! | `{p}:{type}:f:{id}` | hash / string | the record itself |
//! | `{p}:{type}:buckets` | zset | live bucket ids (score = id) |
//! | `{p}:{type}:{b}:t` | zset | time index, score = epoch ms |
//! | `{p}:{type}:{b}:g` | zset | spatial index, score = 52-bit Z-order code |
//! | `{p}:{type}:{b}:n:{field}` | zset | numeric index, score = value |
//! | `{p}:{type}:{b}:s:{field}:{value}` | set | equality index |
//!
//! Aging off is O(1) per bucket: all bucket keys carry an `EXPIREAT`.
#![forbid(unsafe_code)]

pub mod codec;
pub mod config;
pub mod keys;
pub mod morton;
pub mod pool;
pub mod store;
pub mod writer;

pub use codec::{FetchPlan, HashCodec, JsonCodec, RecordCodec};
pub use config::{CodecKind, GeometryEncoding, RedisStoreConfig, RedisTypeConfig};
pub use keys::KeySchema;
pub use pool::RedisPool;
pub use store::{RedisLayer, RedisStore};
pub use writer::FeatureWriter;
