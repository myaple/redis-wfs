//! Reference ingestion helper.
//!
//! The server never writes to Redis. Ingesters may be written in any language as long
//! as they follow the layout in `docs/DATA_MODEL.md`; this module is the canonical
//! Rust implementation of that layout (used by the benchmark loader and tests).

use std::collections::HashSet;
use std::sync::Arc;

use redis::Pipeline;
use wfs_core::{Feature, FeatureTypeDef, Geometry, IndexKind, StoreError, Value};

use crate::config::{CodecKind, GeometryEncoding, RedisTypeConfig};
use crate::keys::KeySchema;
use crate::morton;

/// Grace period added to bucket expirations so that index keys always outlive records.
pub const BUCKET_GRACE_SECONDS: i64 = 300;

/// Appends the commands that store and index features to a pipeline.
pub struct FeatureWriter {
    def: Arc<FeatureTypeDef>,
    cfg: RedisTypeConfig,
    keys: KeySchema,
    expiring: HashSet<String>,
    buckets: HashSet<i64>,
}

impl FeatureWriter {
    pub fn new(def: Arc<FeatureTypeDef>, cfg: RedisTypeConfig) -> Self {
        let keys = KeySchema::new(&cfg.key_prefix, &def.name, cfg.bucket_seconds);
        FeatureWriter {
            def,
            cfg,
            keys,
            expiring: HashSet::new(),
            buckets: HashSet::new(),
        }
    }

    pub fn keys(&self) -> &KeySchema {
        &self.keys
    }

    fn feature_time(&self, f: &Feature, now_ms: i64) -> i64 {
        match self.def.time_index().map(|i| f.prop(i)) {
            Some(Value::DateTime(t)) => *t,
            _ => now_ms,
        }
    }

    fn bucket_expiry(&self, bucket: i64) -> Option<i64> {
        let ret = self.cfg.retention_seconds? as i64;
        let (_, end) = self.keys.bucket_span(bucket);
        if end == i64::MAX {
            return None;
        }
        Some(end / 1000 + ret + BUCKET_GRACE_SECONDS)
    }

    /// Emit `EXPIREAT` for an index key the first time this writer touches it.
    /// Called after the key's first write in the pipeline, so the key exists.
    fn expire_once(&mut self, pipe: &mut Pipeline, key: String, expire_at: Option<i64>) {
        if let Some(at) = expire_at
            && !self.expiring.contains(&key)
        {
            pipe.cmd("EXPIREAT").arg(&key).arg(at).ignore();
            self.expiring.insert(key);
        }
    }

    /// Append commands storing `f` (record + all indexes).
    pub fn write(
        &mut self,
        pipe: &mut Pipeline,
        f: &Feature,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        let geom = f
            .geometry
            .as_ref()
            .ok_or_else(|| StoreError::Decode(format!("feature {} has no geometry", f.id)))?;
        let t = self.feature_time(f, now_ms);
        let bucket = self.keys.bucket_of(t);
        let bucket_exp = self.bucket_expiry(bucket);
        let id: &str = &f.id;

        // 1. the record
        let rkey = self.keys.record(id);
        match self.cfg.codec {
            CodecKind::Hash => {
                let mut c = redis::cmd("HSET");
                c.arg(&rkey);
                for (i, fd) in self.def.fields.iter().enumerate() {
                    match f.prop(i) {
                        Value::Null => {}
                        Value::DateTime(ms) => {
                            c.arg(fd.source()).arg(*ms);
                        }
                        v => {
                            c.arg(fd.source()).arg(v.to_text());
                        }
                    }
                }
                match &self.cfg.geometry {
                    GeometryEncoding::LonLat {
                        lon_field,
                        lat_field,
                    } => {
                        let Geometry::Point(p) = geom else {
                            return Err(StoreError::Unsupported(
                                "lonlat encoding requires point geometries".into(),
                            ));
                        };
                        c.arg(lon_field).arg(p.x).arg(lat_field).arg(p.y);
                    }
                    GeometryEncoding::Wkt { field } => {
                        c.arg(field).arg(to_wkt(geom));
                    }
                    GeometryEncoding::GeoJson { field } => {
                        c.arg(field).arg(to_geojson(geom).to_string());
                    }
                    GeometryEncoding::Wkb { field } => {
                        c.arg(field).arg(to_wkb(geom));
                    }
                }
                pipe.add_command(c).ignore();
            }
            CodecKind::Json => {
                let mut obj = serde_json::Map::new();
                for (i, fd) in self.def.fields.iter().enumerate() {
                    let v = match f.prop(i) {
                        Value::Null => continue,
                        Value::Bool(b) => serde_json::Value::Bool(*b),
                        Value::Int(n) => serde_json::Value::from(*n),
                        Value::Float(x) => serde_json::Value::from(*x),
                        Value::Str(s) => serde_json::Value::String(s.to_string()),
                        Value::DateTime(ms) => serde_json::Value::from(*ms),
                    };
                    obj.insert(fd.source().to_string(), v);
                }
                match &self.cfg.geometry {
                    GeometryEncoding::LonLat {
                        lon_field,
                        lat_field,
                    } => {
                        let p = geom.representative_point();
                        obj.insert(lon_field.clone(), p.x.into());
                        obj.insert(lat_field.clone(), p.y.into());
                    }
                    GeometryEncoding::GeoJson { field } => {
                        obj.insert(field.clone(), to_geojson(geom));
                    }
                    GeometryEncoding::Wkt { field } => {
                        obj.insert(field.clone(), to_wkt(geom).into());
                    }
                    GeometryEncoding::Wkb { field } => {
                        let hex: String = to_wkb(geom).iter().map(|b| format!("{b:02X}")).collect();
                        obj.insert(field.clone(), hex.into());
                    }
                }
                pipe.cmd("SET")
                    .arg(&rkey)
                    .arg(serde_json::Value::Object(obj).to_string())
                    .ignore();
            }
        }
        if let Some(ret) = self.cfg.retention_seconds {
            pipe.cmd("EXPIREAT")
                .arg(&rkey)
                .arg(t / 1000 + ret as i64)
                .ignore();
        }

        // 2. indexes
        let p = geom.representative_point();
        let mut pending_exp: Vec<String> = Vec::new();
        let mut zadd = |pipe: &mut Pipeline, key: String, score: f64| {
            pipe.cmd("ZADD").arg(&key).arg(score).arg(id).ignore();
            pending_exp.push(key);
        };
        zadd(pipe, self.keys.time_index(bucket), t as f64);
        zadd(
            pipe,
            self.keys.geo_index(bucket),
            morton::encode(p.x, p.y) as f64,
        );
        let mut tag_keys = Vec::new();
        for (i, fd) in self.def.fields.iter().enumerate() {
            let v = f.prop(i);
            if v.is_null() || self.def.time_index() == Some(i) {
                continue;
            }
            match fd.index {
                IndexKind::Numeric => {
                    if let Some(s) = v.as_f64() {
                        zadd(pipe, self.keys.numeric_index(bucket, &fd.name), s);
                    }
                }
                IndexKind::Tag => {
                    tag_keys.push(self.keys.tag_index(bucket, &fd.name, &v.to_text()))
                }
                IndexKind::None => {}
            }
        }
        for k in tag_keys {
            pipe.cmd("SADD").arg(&k).arg(id).ignore();
            pending_exp.push(k);
        }
        if self.buckets.insert(bucket) {
            pipe.cmd("ZADD")
                .arg(self.keys.buckets())
                .arg(bucket)
                .arg(bucket)
                .ignore();
        }
        for k in pending_exp {
            self.expire_once(pipe, k, bucket_exp);
        }
        Ok(())
    }

    /// Remove bucket ids older than the retention window from the bucket registry.
    pub fn trim_buckets(&self, pipe: &mut Pipeline, now_ms: i64) {
        if let Some(ret) = self.cfg.retention_seconds {
            let cutoff = self.keys.bucket_of(now_ms - ret as i64 * 1000);
            pipe.cmd("ZREMRANGEBYSCORE")
                .arg(self.keys.buckets())
                .arg("-inf")
                .arg(format!("({cutoff}"))
                .ignore();
        }
    }
}

/// Render a geometry as WKT.
pub fn to_wkt(g: &Geometry) -> String {
    use std::fmt::Write;
    fn seq(out: &mut String, cs: &[wfs_core::Coord]) {
        out.push('(');
        for (i, c) in cs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{} {}", c.x, c.y);
        }
        out.push(')');
    }
    fn rings(out: &mut String, rs: &[Vec<wfs_core::Coord>]) {
        out.push('(');
        for (i, r) in rs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            seq(out, r);
        }
        out.push(')');
    }
    let mut s = String::new();
    match g {
        Geometry::Point(c) => {
            let _ = write!(s, "POINT({} {})", c.x, c.y);
        }
        Geometry::LineString(cs) => {
            s.push_str("LINESTRING");
            seq(&mut s, cs);
        }
        Geometry::Polygon(rs) => {
            s.push_str("POLYGON");
            rings(&mut s, rs);
        }
        Geometry::MultiPoint(cs) => {
            s.push_str("MULTIPOINT");
            seq(&mut s, cs);
        }
        Geometry::MultiLineString(rs) => {
            s.push_str("MULTILINESTRING");
            rings(&mut s, rs);
        }
        Geometry::MultiPolygon(ps) => {
            s.push_str("MULTIPOLYGON(");
            for (i, p) in ps.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                rings(&mut s, p);
            }
            s.push(')');
        }
    }
    s
}

/// Render a geometry as a GeoJSON value.
pub fn to_geojson(g: &Geometry) -> serde_json::Value {
    use serde_json::json;
    let c = |c: &wfs_core::Coord| json!([c.x, c.y]);
    let l = |cs: &Vec<wfs_core::Coord>| cs.iter().map(c).collect::<Vec<_>>();
    match g {
        Geometry::Point(p) => json!({"type":"Point","coordinates":c(p)}),
        Geometry::LineString(cs) => json!({"type":"LineString","coordinates":l(cs)}),
        Geometry::Polygon(rs) => {
            json!({"type":"Polygon","coordinates":rs.iter().map(l).collect::<Vec<_>>()})
        }
        Geometry::MultiPoint(cs) => json!({"type":"MultiPoint","coordinates":l(cs)}),
        Geometry::MultiLineString(rs) => {
            json!({"type":"MultiLineString","coordinates":rs.iter().map(l).collect::<Vec<_>>()})
        }
        Geometry::MultiPolygon(ps) => {
            json!({"type":"MultiPolygon","coordinates":ps.iter().map(|p| p.iter().map(l).collect::<Vec<_>>()).collect::<Vec<_>>()})
        }
    }
}

/// Render a geometry as little-endian WKB.
pub fn to_wkb(g: &Geometry) -> Vec<u8> {
    fn header(out: &mut Vec<u8>, ty: u32) {
        out.push(1);
        out.extend_from_slice(&ty.to_le_bytes());
    }
    fn coords(out: &mut Vec<u8>, cs: &[wfs_core::Coord]) {
        out.extend_from_slice(&(cs.len() as u32).to_le_bytes());
        for c in cs {
            out.extend_from_slice(&c.x.to_le_bytes());
            out.extend_from_slice(&c.y.to_le_bytes());
        }
    }
    fn polygon(out: &mut Vec<u8>, rs: &[Vec<wfs_core::Coord>]) {
        header(out, 3);
        out.extend_from_slice(&(rs.len() as u32).to_le_bytes());
        for r in rs {
            coords(out, r);
        }
    }
    let mut out = Vec::new();
    match g {
        Geometry::Point(c) => {
            header(&mut out, 1);
            out.extend_from_slice(&c.x.to_le_bytes());
            out.extend_from_slice(&c.y.to_le_bytes());
        }
        Geometry::LineString(cs) => {
            header(&mut out, 2);
            coords(&mut out, cs);
        }
        Geometry::Polygon(rs) => polygon(&mut out, rs),
        Geometry::MultiPoint(cs) => {
            header(&mut out, 4);
            out.extend_from_slice(&(cs.len() as u32).to_le_bytes());
            for c in cs {
                out.extend(to_wkb(&Geometry::Point(*c)));
            }
        }
        Geometry::MultiLineString(ls) => {
            header(&mut out, 5);
            out.extend_from_slice(&(ls.len() as u32).to_le_bytes());
            for l in ls {
                out.extend(to_wkb(&Geometry::LineString(l.clone())));
            }
        }
        Geometry::MultiPolygon(ps) => {
            header(&mut out, 6);
            out.extend_from_slice(&(ps.len() as u32).to_le_bytes());
            for p in ps {
                polygon(&mut out, p);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use wfs_core::Coord;
    use wfs_core::geometry::{parse_wkb, parse_wkt};

    #[test]
    fn encoders_roundtrip() {
        let g = Geometry::MultiPolygon(vec![vec![vec![
            Coord::new(0.0, 0.0),
            Coord::new(1.0, 0.0),
            Coord::new(1.0, 1.0),
            Coord::new(0.0, 0.0),
        ]]]);
        assert_eq!(parse_wkt(&to_wkt(&g)).unwrap(), g);
        assert_eq!(parse_wkb(&to_wkb(&g)).unwrap(), g);
        let l = Geometry::LineString(vec![Coord::new(0.5, 1.5), Coord::new(-2.0, 3.25)]);
        assert_eq!(parse_wkt(&to_wkt(&l)).unwrap(), l);
        assert_eq!(
            wfs_core::geometry::parse_geojson(&to_geojson(&l)).unwrap(),
            l
        );
    }
}
