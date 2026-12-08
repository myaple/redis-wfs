//! Record codecs: how a feature is laid out inside its Redis key.
//!
//! The planner never touches record bytes directly — it asks a [`RecordCodec`] for a
//! fetch command and hands the reply back for decoding. Implement this trait to serve
//! any record format (MessagePack, protobuf, CSV, ...) without changing anything else.

use std::sync::Arc;

use redis::{Cmd, Value as RV};
use wfs_core::geometry::{parse_geojson, parse_wkb, parse_wkt};
use wfs_core::{Coord, Feature, FeatureTypeDef, Geometry, StoreError, Value};

use crate::config::GeometryEncoding;

/// What to fetch for a batch of records. Built once per query phase.
#[derive(Debug, Clone)]
pub struct FetchPlan {
    /// Attribute indices to populate.
    pub fields: Vec<usize>,
    /// Whether to decode the geometry.
    pub geometry: bool,
    /// Codec-specific precomputed arguments (e.g. hash field names for `HMGET`).
    pub args: Vec<Vec<u8>>,
}

/// Translates between Redis records and [`Feature`]s.
pub trait RecordCodec: Send + Sync + 'static {
    /// Prepare a fetch plan for the given attribute subset.
    fn plan(&self, fields: &[usize], geometry: bool) -> FetchPlan;
    /// Command that fetches one record stored at `key`.
    fn command(&self, key: &[u8], plan: &FetchPlan) -> Cmd;
    /// Decode a reply. Returns `Ok(None)` when the record no longer exists (expired).
    fn decode(&self, id: &str, reply: RV, plan: &FetchPlan) -> Result<Option<Feature>, StoreError>;
}

fn bytes_of(v: &RV) -> Option<&[u8]> {
    match v {
        RV::BulkString(b) => Some(b),
        RV::SimpleString(s) => Some(s.as_bytes()),
        _ => None,
    }
}

fn parse_f64(b: &[u8]) -> Option<f64> {
    std::str::from_utf8(b).ok()?.trim().parse().ok()
}

/// Hash-per-record codec (`HSET key field value ...`).
pub struct HashCodec {
    def: Arc<FeatureTypeDef>,
    geometry: GeometryEncoding,
}

impl HashCodec {
    pub fn new(def: Arc<FeatureTypeDef>, geometry: GeometryEncoding) -> Self {
        HashCodec { def, geometry }
    }

    fn geometry_fields(&self) -> Vec<&str> {
        match &self.geometry {
            GeometryEncoding::LonLat {
                lon_field,
                lat_field,
            } => vec![lon_field, lat_field],
            GeometryEncoding::Wkt { field }
            | GeometryEncoding::Wkb { field }
            | GeometryEncoding::GeoJson { field } => {
                vec![field]
            }
        }
    }
}

/// Decode a geometry stored as attribute values.
fn decode_geometry(
    enc: &GeometryEncoding,
    a: Option<&[u8]>,
    b: Option<&[u8]>,
) -> Result<Option<Geometry>, StoreError> {
    let err = |e: String| StoreError::Decode(e);
    Ok(match enc {
        GeometryEncoding::LonLat { .. } => match (a.and_then(parse_f64), b.and_then(parse_f64)) {
            (Some(x), Some(y)) => Some(Geometry::Point(Coord::new(x, y))),
            _ => None,
        },
        GeometryEncoding::Wkt { .. } => match a {
            Some(s) if !s.is_empty() => Some(parse_wkt(&String::from_utf8_lossy(s)).map_err(err)?),
            _ => None,
        },
        GeometryEncoding::Wkb { .. } => match a {
            Some(s) if !s.is_empty() => Some(parse_wkb(s).map_err(err)?),
            _ => None,
        },
        GeometryEncoding::GeoJson { .. } => match a {
            Some(s) if !s.is_empty() => {
                let v: serde_json::Value =
                    serde_json::from_slice(s).map_err(|e| err(e.to_string()))?;
                Some(parse_geojson(&v).map_err(err)?)
            }
            _ => None,
        },
    })
}

impl RecordCodec for HashCodec {
    fn plan(&self, fields: &[usize], geometry: bool) -> FetchPlan {
        let mut args: Vec<Vec<u8>> = fields
            .iter()
            .map(|&i| self.def.fields[i].source().as_bytes().to_vec())
            .collect();
        // Always fetch the geometry when nothing else is requested: it doubles as an
        // existence probe for records that may have expired.
        let geometry = geometry || fields.is_empty();
        if geometry {
            args.extend(
                self.geometry_fields()
                    .into_iter()
                    .map(|s| s.as_bytes().to_vec()),
            );
        }
        FetchPlan {
            fields: fields.to_vec(),
            geometry,
            args,
        }
    }

    fn command(&self, key: &[u8], plan: &FetchPlan) -> Cmd {
        let mut c = redis::cmd("HMGET");
        c.arg(key);
        for a in &plan.args {
            c.arg(a.as_slice());
        }
        c
    }

    fn decode(&self, id: &str, reply: RV, plan: &FetchPlan) -> Result<Option<Feature>, StoreError> {
        let RV::Array(vals) = reply else {
            return match reply {
                RV::Nil => Ok(None),
                other => Err(StoreError::Decode(format!(
                    "unexpected HMGET reply {other:?}"
                ))),
            };
        };
        if vals.iter().all(|v| matches!(v, RV::Nil)) {
            return Ok(None);
        }
        let mut props = vec![Value::Null; self.def.fields.len()];
        for (k, &fi) in plan.fields.iter().enumerate() {
            if let Some(b) = vals.get(k).and_then(bytes_of) {
                props[fi] = Value::parse_lenient(self.def.fields[fi].ty, b);
            }
        }
        let geometry = if plan.geometry {
            let n = plan.fields.len();
            decode_geometry(
                &self.geometry,
                vals.get(n).and_then(bytes_of),
                vals.get(n + 1).and_then(bytes_of),
            )?
        } else {
            None
        };
        Ok(Some(Feature::new(id, geometry, props)))
    }
}

/// JSON-document-per-record codec (`SET key '{"a":1,...}'`).
///
/// Attributes are top-level object members named by `source`; the geometry is read
/// according to the configured [`GeometryEncoding`] (GeoJSON object, WKT string, ...).
pub struct JsonCodec {
    def: Arc<FeatureTypeDef>,
    geometry: GeometryEncoding,
}

impl JsonCodec {
    pub fn new(def: Arc<FeatureTypeDef>, geometry: GeometryEncoding) -> Self {
        JsonCodec { def, geometry }
    }
}

impl RecordCodec for JsonCodec {
    fn plan(&self, fields: &[usize], geometry: bool) -> FetchPlan {
        FetchPlan {
            fields: fields.to_vec(),
            geometry,
            args: vec![],
        }
    }

    fn command(&self, key: &[u8], _plan: &FetchPlan) -> Cmd {
        let mut c = redis::cmd("GET");
        c.arg(key);
        c
    }

    fn decode(&self, id: &str, reply: RV, plan: &FetchPlan) -> Result<Option<Feature>, StoreError> {
        let Some(bytes) = bytes_of(&reply) else {
            return Ok(None);
        };
        let doc: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|e| StoreError::Decode(e.to_string()))?;
        let obj = doc
            .as_object()
            .ok_or_else(|| StoreError::Decode("record is not a JSON object".into()))?;
        let mut props = vec![Value::Null; self.def.fields.len()];
        for &fi in &plan.fields {
            let f = &self.def.fields[fi];
            if let Some(v) = obj.get(f.source()) {
                props[fi] = Value::from_json(f.ty, v);
            }
        }
        let geometry = if plan.geometry {
            match &self.geometry {
                GeometryEncoding::LonLat {
                    lon_field,
                    lat_field,
                } => {
                    match (
                        obj.get(lon_field).and_then(|v| v.as_f64()),
                        obj.get(lat_field).and_then(|v| v.as_f64()),
                    ) {
                        (Some(x), Some(y)) => Some(Geometry::Point(Coord::new(x, y))),
                        _ => None,
                    }
                }
                GeometryEncoding::GeoJson { field } => match obj.get(field) {
                    Some(serde_json::Value::String(s)) => {
                        decode_geometry(&self.geometry, Some(s.as_bytes()), None)?
                    }
                    Some(v @ serde_json::Value::Object(_)) => {
                        Some(parse_geojson(v).map_err(StoreError::Decode)?)
                    }
                    _ => None,
                },
                GeometryEncoding::Wkt { field } | GeometryEncoding::Wkb { field } => {
                    match obj.get(field).and_then(|v| v.as_str()) {
                        Some(s) => decode_geometry(&self.geometry, Some(s.as_bytes()), None)?,
                        None => None,
                    }
                }
            }
        } else {
            None
        };
        Ok(Some(Feature::new(id, geometry, props)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wfs_core::schema::GeometryDef;
    use wfs_core::{FieldDef, FieldType};

    fn def() -> Arc<FeatureTypeDef> {
        let mut d = FeatureTypeDef::new(
            "obs",
            GeometryDef::default(),
            vec![
                FieldDef::new("a", FieldType::Int),
                FieldDef::new("b", FieldType::String),
            ],
        );
        d.finalize().unwrap();
        Arc::new(d)
    }

    #[test]
    fn hash_decode() {
        let c = HashCodec::new(def(), GeometryEncoding::default());
        let plan = c.plan(&[1], true);
        assert_eq!(
            plan.args,
            vec![b"b".to_vec(), b"lon".to_vec(), b"lat".to_vec()]
        );
        let reply = RV::Array(vec![
            RV::BulkString(b"hello".to_vec()),
            RV::BulkString(b"1.5".to_vec()),
            RV::BulkString(b"2.5".to_vec()),
        ]);
        let f = c.decode("1", reply, &plan).unwrap().unwrap();
        assert_eq!(f.props, vec![Value::Null, Value::Str("hello".into())]);
        assert_eq!(f.geometry, Some(Geometry::Point(Coord::new(1.5, 2.5))));
        assert!(
            c.decode("1", RV::Array(vec![RV::Nil, RV::Nil, RV::Nil]), &plan)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn json_decode() {
        let c = JsonCodec::new(
            def(),
            GeometryEncoding::GeoJson {
                field: "geometry".into(),
            },
        );
        let plan = c.plan(&[0, 1], true);
        let reply = RV::BulkString(
            br#"{"a":7,"b":"x","geometry":{"type":"Point","coordinates":[3,4]}}"#.to_vec(),
        );
        let f = c.decode("9", reply, &plan).unwrap().unwrap();
        assert_eq!(f.props, vec![Value::Int(7), Value::Str("x".into())]);
        assert_eq!(f.geometry, Some(Geometry::Point(Coord::new(3.0, 4.0))));
        assert!(c.decode("9", RV::Nil, &plan).unwrap().is_none());
    }
}
