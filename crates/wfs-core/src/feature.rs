//! The in-memory feature representation shared by stores and encoders.

use crate::geometry::Geometry;
use crate::value::Value;

/// A feature instance. `props` is positionally aligned with
/// [`FeatureTypeDef::fields`](crate::FeatureTypeDef::fields); properties that were
/// not requested/fetched are [`Value::Null`].
#[derive(Debug, Clone, PartialEq)]
pub struct Feature {
    /// Local identifier (without the `typename.` prefix).
    pub id: Box<str>,
    pub geometry: Option<Geometry>,
    pub props: Vec<Value>,
}

impl Feature {
    pub fn new(id: impl Into<Box<str>>, geometry: Option<Geometry>, props: Vec<Value>) -> Self {
        Feature {
            id: id.into(),
            geometry,
            props,
        }
    }

    #[inline]
    pub fn prop(&self, idx: usize) -> &Value {
        self.props.get(idx).unwrap_or(&Value::Null)
    }
}
