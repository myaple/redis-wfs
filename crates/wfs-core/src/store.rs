//! The storage abstraction implemented by every backend.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;

use crate::error::StoreError;
use crate::query::{Query, QueryResult};
use crate::schema::FeatureTypeDef;

/// Operational statistics for a feature type.
#[derive(Debug, Clone, Default, Serialize)]
pub struct TypeStats {
    /// Approximate number of live features.
    pub feature_count: u64,
    /// Number of live partitions (time buckets) if the backend partitions data.
    pub partitions: u64,
    /// Oldest / newest partition start, epoch ms.
    pub oldest: Option<i64>,
    pub newest: Option<i64>,
}

/// A source of features. Implementations must be cheap to share across threads.
///
/// The WFS protocol layer only talks to this trait, so any data layout — in Redis
/// or elsewhere — can be served by implementing it.
#[async_trait]
pub trait FeatureStore: Send + Sync + 'static {
    /// All feature types served by this store.
    fn feature_types(&self) -> Vec<Arc<FeatureTypeDef>>;

    /// Look up a type by local name.
    fn feature_type(&self, name: &str) -> Option<Arc<FeatureTypeDef>> {
        self.feature_types().into_iter().find(|d| d.name == name)
    }

    /// Execute a query.
    async fn query(&self, query: &Query) -> Result<QueryResult, StoreError>;

    /// Liveness of the underlying storage.
    async fn health(&self) -> Result<(), StoreError> {
        Ok(())
    }

    /// Statistics for a type.
    async fn stats(&self, type_name: &str) -> Result<TypeStats, StoreError> {
        let _ = type_name;
        Ok(TypeStats::default())
    }
}
