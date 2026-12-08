//! Coordinate reference systems supported for input and output.
//!
//! Internally everything is WGS84 longitude/latitude. Requests may use EPSG:4326 in
//! either axis order (per the identifier form) or Web Mercator (EPSG:3857).

use crate::geometry::{Coord, Envelope, Geometry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrsCode {
    Wgs84,
    WebMercator,
}

/// A CRS together with the axis order used on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crs {
    pub code: CrsCode,
    /// True when coordinates are written latitude first (EPSG-authority order of 4326 URNs/URIs).
    pub lat_lon: bool,
    /// Identifier as it should be echoed back to clients.
    pub uri: String,
}

impl Crs {
    /// `urn:ogc:def:crs:EPSG::4326` (lat/lon) — the WFS 1.1 default.
    pub fn wgs84_urn() -> Crs {
        Crs {
            code: CrsCode::Wgs84,
            lat_lon: true,
            uri: "urn:ogc:def:crs:EPSG::4326".into(),
        }
    }

    /// `http://www.opengis.net/def/crs/EPSG/0/4326` (lat/lon) — the WFS 2.0 default.
    pub fn wgs84_uri() -> Crs {
        Crs {
            code: CrsCode::Wgs84,
            lat_lon: true,
            uri: "http://www.opengis.net/def/crs/EPSG/0/4326".into(),
        }
    }

    /// `EPSG:4326` in traditional lon/lat order.
    pub fn wgs84_lonlat() -> Crs {
        Crs {
            code: CrsCode::Wgs84,
            lat_lon: false,
            uri: "EPSG:4326".into(),
        }
    }

    /// CRS84 (lon/lat), used by GeoJSON.
    pub fn crs84() -> Crs {
        Crs {
            code: CrsCode::Wgs84,
            lat_lon: false,
            uri: "urn:ogc:def:crs:OGC:1.3:CRS84".into(),
        }
    }

    /// Parse an srsName / CRS identifier. Returns `None` for unsupported systems.
    pub fn parse(s: &str) -> Option<Crs> {
        let t = s.trim();
        let lower = t.to_ascii_lowercase();
        let code_str = lower.rsplit([':', '/', '#']).next().unwrap_or("");
        let is_crs84 = lower.ends_with("crs84");
        let code = if is_crs84 {
            CrsCode::Wgs84
        } else {
            match code_str {
                "4326" => CrsCode::Wgs84,
                "3857" | "900913" | "3785" | "102100" => CrsCode::WebMercator,
                _ => return None,
            }
        };
        let lat_lon = code == CrsCode::Wgs84
            && !is_crs84
            && (lower.starts_with("urn:") || lower.starts_with("http://www.opengis.net/def/crs/"));
        Some(Crs {
            code,
            lat_lon,
            uri: t.to_string(),
        })
    }

    /// Convert a coordinate written in this CRS (wire axis order) to internal lon/lat.
    pub fn to_wgs84(&self, c: Coord) -> Coord {
        match self.code {
            CrsCode::Wgs84 => {
                if self.lat_lon {
                    Coord::new(c.y, c.x)
                } else {
                    c
                }
            }
            CrsCode::WebMercator => mercator_inverse(c),
        }
    }

    /// Convert an internal lon/lat coordinate into this CRS (wire axis order).
    pub fn from_wgs84(&self, c: Coord) -> Coord {
        match self.code {
            CrsCode::Wgs84 => {
                if self.lat_lon {
                    Coord::new(c.y, c.x)
                } else {
                    c
                }
            }
            CrsCode::WebMercator => mercator_forward(c),
        }
    }

    pub fn geometry_to_wgs84(&self, g: &mut Geometry) {
        if self.code == CrsCode::Wgs84 && !self.lat_lon {
            return;
        }
        g.map_coords(&|c| self.to_wgs84(c));
    }

    pub fn envelope_to_wgs84(&self, e: &Envelope) -> Envelope {
        let a = self.to_wgs84(Coord::new(e.min_x, e.min_y));
        let b = self.to_wgs84(Coord::new(e.max_x, e.max_y));
        Envelope::new(a.x, a.y, b.x, b.y)
    }

    pub fn is_identity(&self) -> bool {
        self.code == CrsCode::Wgs84 && !self.lat_lon
    }

    /// EPSG code number.
    pub fn epsg(&self) -> u32 {
        match self.code {
            CrsCode::Wgs84 => 4326,
            CrsCode::WebMercator => 3857,
        }
    }
}

const R: f64 = 6_378_137.0;

fn mercator_forward(c: Coord) -> Coord {
    let lat = c.y.clamp(-85.051_128_78, 85.051_128_78);
    Coord::new(
        R * c.x.to_radians(),
        R * (std::f64::consts::FRAC_PI_4 + lat.to_radians() / 2.0)
            .tan()
            .ln(),
    )
}

fn mercator_inverse(c: Coord) -> Coord {
    Coord::new(
        (c.x / R).to_degrees(),
        (2.0 * (c.y / R).exp().atan() - std::f64::consts::FRAC_PI_2).to_degrees(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_forms() {
        assert!(!Crs::parse("EPSG:4326").unwrap().lat_lon);
        assert!(Crs::parse("urn:ogc:def:crs:EPSG::4326").unwrap().lat_lon);
        assert!(Crs::parse("urn:x-ogc:def:crs:EPSG:4326").unwrap().lat_lon);
        assert!(
            Crs::parse("http://www.opengis.net/def/crs/EPSG/0/4326")
                .unwrap()
                .lat_lon
        );
        assert!(
            !Crs::parse("http://www.opengis.net/gml/srs/epsg.xml#4326")
                .unwrap()
                .lat_lon
        );
        assert!(!Crs::parse("urn:ogc:def:crs:OGC:1.3:CRS84").unwrap().lat_lon);
        assert_eq!(Crs::parse("EPSG:3857").unwrap().code, CrsCode::WebMercator);
        assert!(Crs::parse("EPSG:27700").is_none());
    }

    #[test]
    fn mercator_roundtrip() {
        let c = Coord::new(-73.9857, 40.7484);
        let m = mercator_forward(c);
        let back = mercator_inverse(m);
        assert!((back.x - c.x).abs() < 1e-9 && (back.y - c.y).abs() < 1e-9);
    }
}
