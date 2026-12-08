//! Feature type schemas.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::geometry::GeometryKind;

/// Attribute data type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    #[serde(alias = "text", alias = "str")]
    String,
    #[serde(alias = "integer", alias = "long", alias = "i64")]
    Int,
    #[serde(alias = "double", alias = "number", alias = "f64")]
    Float,
    #[serde(alias = "boolean")]
    Bool,
    #[serde(alias = "timestamp", alias = "time", alias = "date")]
    DateTime,
}

impl FieldType {
    /// XML Schema type used in DescribeFeatureType.
    pub fn xsd_type(self) -> &'static str {
        match self {
            FieldType::String => "xsd:string",
            FieldType::Int => "xsd:long",
            FieldType::Float => "xsd:double",
            FieldType::Bool => "xsd:boolean",
            FieldType::DateTime => "xsd:dateTime",
        }
    }

    /// Whether values of this type map onto a numeric (sorted-set score) index.
    pub fn is_numeric(self) -> bool {
        matches!(
            self,
            FieldType::Int | FieldType::Float | FieldType::DateTime | FieldType::Bool
        )
    }
}

/// Secondary index maintained for a field by the ingester.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IndexKind {
    /// No index: the field can still be filtered and sorted, by evaluation.
    #[default]
    None,
    /// Range index (sorted set scored by the numeric value).
    Numeric,
    /// Equality index (one set per distinct value). Best for low/medium cardinality strings.
    Tag,
}

/// One attribute of a feature type.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldDef {
    /// Public property name.
    pub name: String,
    #[serde(rename = "type")]
    pub ty: FieldType,
    #[serde(default)]
    pub index: IndexKind,
    /// Name of the attribute in the storage record; defaults to `name`.
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

impl FieldDef {
    pub fn new(name: impl Into<String>, ty: FieldType) -> Self {
        FieldDef {
            name: name.into(),
            ty,
            index: IndexKind::None,
            source: None,
            title: None,
        }
    }

    pub fn indexed(mut self, index: IndexKind) -> Self {
        self.index = index;
        self
    }

    /// Storage attribute name.
    pub fn source(&self) -> &str {
        self.source.as_deref().unwrap_or(&self.name)
    }
}

/// Geometry property definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeometryDef {
    /// Public property name of the geometry.
    #[serde(default = "default_geom_name")]
    pub name: String,
    #[serde(default)]
    pub kind: GeometryKind,
}

fn default_geom_name() -> String {
    "geometry".to_string()
}

impl Default for GeometryDef {
    fn default() -> Self {
        GeometryDef {
            name: default_geom_name(),
            kind: GeometryKind::Point,
        }
    }
}

/// A feature type: name, metadata and attribute schema.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeatureTypeDef {
    /// Local (unprefixed) type name. Must be an XML NCName.
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, rename = "abstract")]
    pub abstract_: Option<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub geometry: GeometryDef,
    pub fields: Vec<FieldDef>,
    /// Name of the DateTime field used as the primary (time-bucketed) index.
    #[serde(default)]
    pub time_field: Option<String>,
    /// Advertised WGS84 extent `[minx, miny, maxx, maxy]`.
    #[serde(default)]
    pub extent: Option<[f64; 4]>,
    #[serde(skip)]
    lookup: HashMap<String, usize>,
    #[serde(skip)]
    lookup_ci: HashMap<String, usize>,
    #[serde(skip)]
    time_idx: Option<usize>,
}

impl FeatureTypeDef {
    pub fn new(name: impl Into<String>, geometry: GeometryDef, fields: Vec<FieldDef>) -> Self {
        let mut d = FeatureTypeDef {
            name: name.into(),
            title: None,
            abstract_: None,
            keywords: vec![],
            geometry,
            fields,
            time_field: None,
            extent: None,
            lookup: HashMap::new(),
            lookup_ci: HashMap::new(),
            time_idx: None,
        };
        d.rebuild_lookup();
        d
    }

    pub fn with_time_field(mut self, f: impl Into<String>) -> Self {
        self.time_field = Some(f.into());
        self.rebuild_lookup();
        self
    }

    /// Validate the definition and build lookup tables. Must be called after deserialization.
    pub fn finalize(&mut self) -> Result<(), String> {
        if !is_ncname(&self.name) {
            return Err(format!(
                "feature type name '{}' is not a valid XML NCName",
                self.name
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for f in &self.fields {
            if !is_ncname(&f.name) {
                return Err(format!("field name '{}' is not a valid XML NCName", f.name));
            }
            if !seen.insert(f.name.as_str()) || f.name == self.geometry.name {
                return Err(format!(
                    "duplicate property name '{}' in '{}'",
                    f.name, self.name
                ));
            }
            if f.index == IndexKind::Numeric && !f.ty.is_numeric() {
                return Err(format!(
                    "field '{}': numeric index requires a numeric/datetime type",
                    f.name
                ));
            }
        }
        self.rebuild_lookup();
        if let Some(tf) = &self.time_field {
            match self.time_idx {
                Some(i) if self.fields[i].ty == FieldType::DateTime => {}
                Some(_) => return Err(format!("time_field '{tf}' must be of type datetime")),
                None => return Err(format!("time_field '{tf}' is not a declared field")),
            }
        }
        Ok(())
    }

    fn rebuild_lookup(&mut self) {
        self.lookup = self
            .fields
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i))
            .collect();
        self.lookup_ci = self
            .fields
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.to_ascii_lowercase(), i))
            .collect();
        self.time_idx = self
            .time_field
            .as_ref()
            .and_then(|t| self.lookup.get(t).copied());
    }

    /// Resolve a property name (already stripped of prefixes) to a field index.
    pub fn field_index(&self, name: &str) -> Option<usize> {
        self.lookup
            .get(name)
            .or_else(|| self.lookup_ci.get(&name.to_ascii_lowercase()))
            .copied()
    }

    /// Index of the configured time field.
    pub fn time_index(&self) -> Option<usize> {
        self.time_idx
    }

    /// True when `name` refers to the geometry property.
    pub fn is_geometry_property(&self, name: &str) -> bool {
        name == self.geometry.name || name.eq_ignore_ascii_case(&self.geometry.name)
    }

    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }

    pub fn extent(&self) -> [f64; 4] {
        self.extent.unwrap_or([-180.0, -90.0, 180.0, 90.0])
    }
}

/// Strip namespace prefixes / simple XPath steps from a property reference:
/// `ns:type/ns:field` → `field`, `@gml:id` stays `@gml:id`.
pub fn normalize_property_name(name: &str) -> &str {
    let name = name.trim();
    if name.starts_with('@') {
        return name;
    }
    let last = name.rsplit('/').next().unwrap_or(name);
    let last = last.split('[').next().unwrap_or(last);
    match last.rsplit_once(':') {
        Some((_, local)) => local,
        None => last,
    }
}

/// Minimal NCName check (ASCII subset plus any non-ASCII letters).
pub fn is_ncname(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize() {
        assert_eq!(normalize_property_name("ns:obs/ns:speed"), "speed");
        assert_eq!(normalize_property_name("speed"), "speed");
        assert_eq!(normalize_property_name("a:speed"), "speed");
        assert_eq!(normalize_property_name("@gml:id"), "@gml:id");
    }

    #[test]
    fn finalize_validates() {
        let mut d = FeatureTypeDef::new(
            "obs",
            GeometryDef::default(),
            vec![
                FieldDef::new("t", FieldType::DateTime),
                FieldDef::new("n", FieldType::String),
            ],
        )
        .with_time_field("t");
        assert!(d.finalize().is_ok());
        assert_eq!(d.time_index(), Some(0));
        assert_eq!(d.field_index("N"), Some(1));
        d.time_field = Some("n".into());
        assert!(d.finalize().is_err());
        assert!(!is_ncname("1abc"));
    }
}
