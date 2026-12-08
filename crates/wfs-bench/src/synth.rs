//! Deterministic synthetic feature generator.

use wfs_core::{Coord, Feature, FeatureTypeDef, FieldType, Geometry, Value};

/// xorshift64* PRNG.
#[derive(Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    #[inline]
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    #[inline]
    pub fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    #[inline]
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    /// Approximately normal (sum of uniforms).
    pub fn normal(&mut self) -> f64 {
        (0..4).map(|_| self.f()).sum::<f64>() - 2.0
    }
}

/// Traffic hotspots (lon, lat, spread degrees): ports, airports, cities.
pub const HOTSPOTS: &[(f64, f64, f64)] = &[
    (-74.0, 40.7, 1.5),
    (-118.2, 33.9, 1.5),
    (-0.1, 51.5, 1.0),
    (2.35, 48.85, 1.0),
    (4.4, 51.9, 0.8),
    (139.7, 35.7, 1.5),
    (121.5, 31.2, 1.5),
    (103.8, 1.3, 0.8),
    (114.2, 22.3, 1.0),
    (151.2, -33.9, 1.0),
    (-43.2, -22.9, 1.0),
    (55.3, 25.2, 1.0),
    (37.6, 55.75, 1.2),
    (28.97, 41.0, 1.0),
    (18.4, -33.9, 0.8),
    (-87.6, 41.9, 1.2),
    (-122.4, 37.8, 1.0),
    (-80.2, 25.8, 1.0),
    (72.9, 19.1, 1.2),
    (126.97, 37.57, 1.0),
    (10.0, 53.55, 0.8),
    (12.5, 41.9, 1.0),
    (-3.7, 40.4, 1.0),
    (31.2, 30.0, 1.0),
    (-99.1, 19.4, 1.2),
    (-58.4, -34.6, 1.0),
    (106.8, -6.2, 1.2),
    (100.5, 13.75, 1.0),
    (-79.4, 43.65, 1.0),
    (-123.1, 49.3, 0.8),
];

const PLATFORMS: &[&str] = &[
    "vessel", "aircraft", "vehicle", "buoy", "drone", "train", "person", "unknown",
];
const COUNTRIES: &[&str] = &[
    "US", "GB", "FR", "DE", "JP", "CN", "SG", "AU", "BR", "AE", "RU", "TR", "ZA", "IN", "KR", "NL",
    "IT", "ES", "EG", "MX",
];
const STATUS: &[&str] = &["active", "moored", "anchored", "underway", "lost", "landed"];
const SENSORS: &[&str] = &["ais", "adsb", "radar", "gps", "eo", "sar"];
const WORDS: &[&str] = &[
    "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliet",
    "kilo", "lima",
];

/// Random point: 75% near a hotspot, 25% uniform over the globe.
pub fn point(rng: &mut Rng) -> Coord {
    if rng.f() < 0.75 {
        let (x, y, s) = HOTSPOTS[rng.below(HOTSPOTS.len() as u64) as usize];
        Coord::new(
            (x + rng.normal() * s).clamp(-180.0, 180.0),
            (y + rng.normal() * s).clamp(-85.0, 85.0),
        )
    } else {
        Coord::new(rng.f() * 360.0 - 180.0, rng.f() * 170.0 - 85.0)
    }
}

/// Generate a feature for any schema. Fields named like the example schema get
/// realistic values; others get type-appropriate random values.
pub fn feature(def: &FeatureTypeDef, id: u64, t_ms: i64, rng: &mut Rng) -> Feature {
    let p = point(rng);
    let track = rng.below(200_000);
    let mut props = Vec::with_capacity(def.fields.len());
    for f in &def.fields {
        let v = match (f.name.as_str(), f.ty) {
            (_, FieldType::DateTime) if Some(f.name.as_str()) == def.time_field.as_deref() => {
                Value::DateTime(t_ms)
            }
            ("ingested_at", _) => Value::DateTime(t_ms + rng.below(5_000) as i64),
            ("source_id", _) => Value::Str(format!("src-{}", rng.below(64)).into()),
            ("track_id", _) => Value::Str(format!("trk-{track}").into()),
            ("platform_type", _) => {
                Value::Str(PLATFORMS[rng.below(PLATFORMS.len() as u64) as usize].into())
            }
            ("country", _) => {
                Value::Str(COUNTRIES[rng.below(COUNTRIES.len() as u64) as usize].into())
            }
            ("status", _) => Value::Str(STATUS[rng.below(STATUS.len() as u64) as usize].into()),
            ("sensor", _) => Value::Str(SENSORS[rng.below(SENSORS.len() as u64) as usize].into()),
            ("speed_kts", _) => Value::Float((rng.f() * 600.0 * 10.0).round() / 10.0),
            ("course_deg", _) => Value::Float((rng.f() * 3600.0).round() / 10.0),
            ("altitude_m", _) => Value::Float((rng.f() * 12_000.0).round()),
            ("heading_deg", _) => Value::Int(rng.below(360) as i64),
            ("confidence", _) => Value::Float((rng.f() * 1000.0).round() / 1000.0),
            ("quality", _) => Value::Int(rng.below(10) as i64),
            ("callsign", _) => Value::Str(
                format!(
                    "{}{}",
                    WORDS[(track % 12) as usize].to_uppercase(),
                    track % 1000
                )
                .into(),
            ),
            ("name", _) => Value::Str(
                format!(
                    "{} {}",
                    WORDS[(track % 12) as usize],
                    WORDS[((track / 12) % 12) as usize]
                )
                .into(),
            ),
            ("message_count", _) => Value::Int(rng.below(100_000) as i64),
            ("is_valid", _) => Value::Bool(rng.f() < 0.97),
            ("notes", _) => {
                if rng.f() < 0.2 {
                    Value::Str("manual review requested".into())
                } else {
                    Value::Null
                }
            }
            (_, FieldType::String) => Value::Str(format!("v{}", rng.below(1000)).into()),
            (_, FieldType::Int) => Value::Int(rng.below(1_000_000) as i64),
            (_, FieldType::Float) => Value::Float(rng.f() * 1000.0),
            (_, FieldType::Bool) => Value::Bool(rng.f() < 0.5),
            (_, FieldType::DateTime) => Value::DateTime(t_ms - rng.below(3_600_000) as i64),
        };
        props.push(v);
    }
    Feature::new(id.to_string(), Some(Geometry::Point(p)), props)
}
