//! Backend-facing query description and a schema-bound "prepared" form.

use std::cmp::Ordering;

use crate::error::StoreError;
use crate::feature::Feature;
use crate::filter::{CompiledFilter, Filter, IndexHints, compile_filter};
use crate::schema::{FeatureTypeDef, normalize_property_name};

/// Sort key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortBy {
    pub property: String,
    pub descending: bool,
}

/// A query against a single feature type.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    /// Local feature type name.
    pub type_name: String,
    pub filter: Filter,
    pub sort_by: Vec<SortBy>,
    /// Zero-based offset into the (sorted) result set.
    pub start_index: u64,
    /// Maximum number of features to return (`None` = backend default).
    pub count: Option<u64>,
    /// Requested properties (`None` = all).
    pub properties: Option<Vec<String>>,
    /// Only the number of matches is wanted (`resultType=hits`).
    pub hits_only: bool,
}

impl Query {
    pub fn new(type_name: impl Into<String>) -> Self {
        Query {
            type_name: type_name.into(),
            filter: Filter::Include,
            sort_by: vec![],
            start_index: 0,
            count: None,
            properties: None,
            hits_only: false,
        }
    }
}

/// Result of a query.
#[derive(Debug, Clone, Default)]
pub struct QueryResult {
    pub features: Vec<Feature>,
    /// Total matches ignoring paging, when known.
    pub number_matched: Option<u64>,
    /// Field indices populated in `features` (projection), in schema order.
    pub selected_fields: Vec<usize>,
    /// Whether geometries are populated.
    pub include_geometry: bool,
}

/// Sort key resolved against a schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Field(usize),
    Id,
}

/// A query bound to its feature type: compiled filter, resolved sort and projection.
#[derive(Debug, Clone)]
pub struct PreparedQuery {
    pub filter: CompiledFilter,
    pub hints: IndexHints,
    pub sort: Vec<(SortKey, bool)>,
    /// Output projection (schema order).
    pub selected_fields: Vec<usize>,
    pub include_geometry: bool,
    /// Fields required to evaluate the filter and sort (subset fetch for phase 1).
    pub eval_fields: Vec<usize>,
    pub eval_needs_geometry: bool,
    pub start_index: u64,
    pub count: u64,
    pub hits_only: bool,
}

impl PreparedQuery {
    /// Bind `q` to `def`. `default_count` applies when the query has no count.
    pub fn prepare(
        def: &FeatureTypeDef,
        q: &Query,
        default_count: u64,
    ) -> Result<PreparedQuery, StoreError> {
        let filter = compile_filter(def, &q.filter)?;
        let hints = filter.index_hints(def);
        let mut sort = Vec::with_capacity(q.sort_by.len());
        for s in &q.sort_by {
            let n = normalize_property_name(&s.property);
            let key =
                if matches!(n, "@gml:id" | "@id" | "id" | "fid") && def.field_index(n).is_none() {
                    SortKey::Id
                } else {
                    SortKey::Field(
                        def.field_index(n)
                            .ok_or_else(|| StoreError::UnknownProperty(s.property.clone()))?,
                    )
                };
            sort.push((key, s.descending));
        }
        let (selected_fields, include_geometry) = match &q.properties {
            None => ((0..def.fields.len()).collect(), true),
            Some(props) => {
                let mut sel = vec![];
                let mut geom = false;
                for p in props {
                    let n = normalize_property_name(p);
                    if def.is_geometry_property(n) {
                        geom = true;
                    } else if let Some(i) = def.field_index(n) {
                        sel.push(i);
                    } else if n == "*" {
                        sel = (0..def.fields.len()).collect();
                        geom = true;
                    } else {
                        return Err(StoreError::UnknownProperty(p.clone()));
                    }
                }
                sel.sort_unstable();
                sel.dedup();
                (sel, geom)
            }
        };
        let mut eval_fields = vec![];
        filter.referenced_fields(&mut eval_fields);
        for (k, _) in &sort {
            if let SortKey::Field(i) = k
                && !eval_fields.contains(i)
            {
                eval_fields.push(*i);
            }
        }
        eval_fields.sort_unstable();
        Ok(PreparedQuery {
            eval_needs_geometry: filter.needs_geometry(),
            filter,
            hints,
            sort,
            selected_fields,
            include_geometry,
            eval_fields,
            start_index: q.start_index,
            count: q.count.unwrap_or(default_count),
            hits_only: q.hits_only,
        })
    }

    /// Compare two features according to the sort specification.
    pub fn compare(&self, a: &Feature, b: &Feature) -> Ordering {
        for (key, desc) in &self.sort {
            let o = match key {
                SortKey::Field(i) => a.prop(*i).sort_cmp(b.prop(*i)),
                SortKey::Id => natural_id_cmp(&a.id, &b.id),
            };
            let o = if *desc { o.reverse() } else { o };
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    }

    /// Clear properties that are not part of the projection.
    pub fn project(&self, f: &mut Feature) {
        if self.selected_fields.len() != f.props.len() {
            let mut keep = vec![false; f.props.len()];
            for &i in &self.selected_fields {
                if i < keep.len() {
                    keep[i] = true;
                }
            }
            for (i, v) in f.props.iter_mut().enumerate() {
                if !keep[i] {
                    *v = crate::Value::Null;
                }
            }
        }
        if !self.include_geometry {
            f.geometry = None;
        }
    }
}

/// Compare ids numerically when both parse as integers, otherwise lexically.
pub fn natural_id_cmp(a: &str, b: &str) -> Ordering {
    match (a.parse::<i64>(), b.parse::<i64>()) {
        (Ok(x), Ok(y)) => x.cmp(&y),
        _ => a.cmp(b),
    }
}
