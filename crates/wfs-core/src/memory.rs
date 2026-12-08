//! A simple in-memory [`FeatureStore`]: the reference semantics every backend must
//! match, and a convenient store for tests.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;

use crate::error::StoreError;
use crate::feature::Feature;
use crate::query::{PreparedQuery, Query, QueryResult};
use crate::schema::FeatureTypeDef;
use crate::store::{FeatureStore, TypeStats};

struct Layer {
    def: Arc<FeatureTypeDef>,
    features: Vec<Feature>,
}

/// In-memory store.
pub struct MemoryStore {
    layers: RwLock<HashMap<String, Layer>>,
    default_count: u64,
}

impl Default for MemoryStore {
    fn default() -> Self {
        MemoryStore::new()
    }
}

impl MemoryStore {
    pub fn new() -> Self {
        MemoryStore {
            layers: RwLock::new(HashMap::new()),
            default_count: 1000,
        }
    }

    pub fn add_type(&self, def: FeatureTypeDef) {
        let mut l = self.layers.write().unwrap_or_else(|e| e.into_inner());
        l.insert(
            def.name.clone(),
            Layer {
                def: Arc::new(def),
                features: vec![],
            },
        );
    }

    pub fn insert(&self, type_name: &str, f: Feature) -> Result<(), StoreError> {
        let mut l = self.layers.write().unwrap_or_else(|e| e.into_inner());
        let layer = l
            .get_mut(type_name)
            .ok_or_else(|| StoreError::UnknownType(type_name.into()))?;
        layer.features.push(f);
        Ok(())
    }
}

#[async_trait]
impl FeatureStore for MemoryStore {
    fn feature_types(&self) -> Vec<Arc<FeatureTypeDef>> {
        let l = self.layers.read().unwrap_or_else(|e| e.into_inner());
        let mut v: Vec<_> = l.values().map(|x| x.def.clone()).collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    async fn query(&self, q: &Query) -> Result<QueryResult, StoreError> {
        let l = self.layers.read().unwrap_or_else(|e| e.into_inner());
        let layer = l
            .get(&q.type_name)
            .ok_or_else(|| StoreError::UnknownType(q.type_name.clone()))?;
        let p = PreparedQuery::prepare(&layer.def, q, self.default_count)?;
        let mut matched: Vec<&Feature> =
            layer.features.iter().filter(|f| p.filter.eval(f)).collect();
        let total = matched.len() as u64;
        if !p.sort.is_empty() {
            matched.sort_by(|a, b| p.compare(a, b));
        }
        let features = if p.hits_only {
            vec![]
        } else {
            matched
                .into_iter()
                .skip(p.start_index as usize)
                .take(p.count as usize)
                .map(|f| {
                    let mut f = f.clone();
                    p.project(&mut f);
                    f
                })
                .collect()
        };
        Ok(QueryResult {
            features,
            number_matched: Some(total),
            selected_fields: p.selected_fields,
            include_geometry: p.include_geometry,
        })
    }

    async fn stats(&self, type_name: &str) -> Result<TypeStats, StoreError> {
        let l = self.layers.read().unwrap_or_else(|e| e.into_inner());
        let layer = l
            .get(type_name)
            .ok_or_else(|| StoreError::UnknownType(type_name.into()))?;
        Ok(TypeStats {
            feature_count: layer.features.len() as u64,
            partitions: 1,
            oldest: None,
            newest: None,
        })
    }
}
