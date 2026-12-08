//! Dynamically typed attribute values.

use std::cmp::Ordering;

use crate::schema::FieldType;
use crate::time::{format_timestamp, parse_timestamp};

/// A single attribute value of a feature.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Value {
    /// Missing / null / not fetched.
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Box<str>),
    /// UTC epoch milliseconds.
    DateTime(i64),
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Parse raw text (as stored in Redis or sent by a client) into a value of `ty`.
    pub fn parse(ty: FieldType, raw: &str) -> Result<Value, String> {
        match ty {
            FieldType::String => Ok(Value::Str(raw.into())),
            FieldType::Int => raw
                .trim()
                .parse::<i64>()
                .map(Value::Int)
                .or_else(|_| {
                    raw.trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|f| f.fract() == 0.0 && f.is_finite())
                        .map(|f| Value::Int(f as i64))
                        .ok_or(())
                })
                .map_err(|_| "expected an integer".to_string()),
            FieldType::Float => raw
                .trim()
                .parse::<f64>()
                .map(Value::Float)
                .map_err(|_| "expected a number".to_string()),
            FieldType::Bool => match raw.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "t" | "yes" | "y" => Ok(Value::Bool(true)),
                "false" | "0" | "f" | "no" | "n" => Ok(Value::Bool(false)),
                _ => Err("expected a boolean".to_string()),
            },
            FieldType::DateTime => parse_timestamp(raw)
                .map(Value::DateTime)
                .ok_or_else(|| "expected an ISO-8601 timestamp".to_string()),
        }
    }

    /// Parse raw bytes, treating invalid content as null (lenient decoding of stored data).
    pub fn parse_lenient(ty: FieldType, raw: &[u8]) -> Value {
        match std::str::from_utf8(raw) {
            Ok(s) if !s.is_empty() || ty == FieldType::String => {
                Value::parse(ty, s).unwrap_or(Value::Null)
            }
            Ok(_) => Value::Null,
            Err(_) => Value::Str(String::from_utf8_lossy(raw).into()),
        }
    }

    /// Convert a JSON value into a value of `ty`.
    pub fn from_json(ty: FieldType, v: &serde_json::Value) -> Value {
        use serde_json::Value as J;
        match (ty, v) {
            (_, J::Null) => Value::Null,
            (FieldType::String, J::String(s)) => Value::Str(s.as_str().into()),
            (FieldType::String, other) => Value::Str(other.to_string().into()),
            (FieldType::Int, J::Number(n)) => n
                .as_i64()
                .or_else(|| n.as_f64().map(|f| f as i64))
                .map(Value::Int)
                .unwrap_or(Value::Null),
            (FieldType::Float, J::Number(n)) => n.as_f64().map(Value::Float).unwrap_or(Value::Null),
            (FieldType::Bool, J::Bool(b)) => Value::Bool(*b),
            (FieldType::DateTime, J::Number(n)) => n
                .as_i64()
                .map(|n| {
                    Value::DateTime(if n.abs() < 100_000_000_000 {
                        n * 1000
                    } else {
                        n
                    })
                })
                .unwrap_or(Value::Null),
            (ty, J::String(s)) => Value::parse(ty, s).unwrap_or(Value::Null),
            (FieldType::Int | FieldType::Float, J::Bool(b)) => Value::Int(*b as i64),
            _ => Value::Null,
        }
    }

    /// Numeric view used for range comparisons and numeric indexes.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            Value::DateTime(t) => Some(*t as f64),
            Value::Bool(b) => Some(*b as i64 as f64),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Text rendering used by XML encoders and index keys.
    pub fn to_text(&self) -> String {
        match self {
            Value::Null => String::new(),
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::Float(f) => format_float(*f),
            Value::Str(s) => s.to_string(),
            Value::DateTime(t) => format_timestamp(*t),
        }
    }

    /// Total-ish ordering between two values. Nulls sort first. Values of
    /// incomparable types compare by type rank so sorting is always well defined.
    pub fn sort_cmp(&self, other: &Value) -> Ordering {
        match (self, other) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Null, _) => Ordering::Less,
            (_, Value::Null) => Ordering::Greater,
            _ => self
                .partial_cmp_value(other)
                .unwrap_or_else(|| self.rank().cmp(&other.rank())),
        }
    }

    fn rank(&self) -> u8 {
        match self {
            Value::Null => 0,
            Value::Bool(_) => 1,
            Value::Int(_) | Value::Float(_) => 2,
            Value::DateTime(_) => 3,
            Value::Str(_) => 4,
        }
    }

    /// Partial comparison used by filter predicates (`None` = incomparable).
    pub fn partial_cmp_value(&self, other: &Value) -> Option<Ordering> {
        match (self, other) {
            (Value::Str(a), Value::Str(b)) => Some(a.cmp(b)),
            (Value::Int(a), Value::Int(b)) => Some(a.cmp(b)),
            (Value::DateTime(a), Value::DateTime(b)) => Some(a.cmp(b)),
            (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
            (Value::Null, _) | (_, Value::Null) => None,
            (Value::Str(_), _) | (_, Value::Str(_)) => None,
            (a, b) => a.as_f64()?.partial_cmp(&b.as_f64()?),
        }
    }
}

/// Shortest round-trip float formatting without exponent surprises for common values.
pub fn format_float(f: f64) -> String {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else if f.is_finite() {
        let mut b = ryu_like(f);
        if b.ends_with(".0") {
            b.truncate(b.len() - 2);
        }
        b
    } else if f.is_nan() {
        "NaN".to_string()
    } else if f > 0.0 {
        "INF".to_string()
    } else {
        "-INF".to_string()
    }
}

fn ryu_like(f: f64) -> String {
    // `{}` for f64 is shortest-roundtrip in Rust's std.
    format!("{f}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_types() {
        assert_eq!(Value::parse(FieldType::Int, "42").unwrap(), Value::Int(42));
        assert_eq!(
            Value::parse(FieldType::Int, "42.0").unwrap(),
            Value::Int(42)
        );
        assert!(Value::parse(FieldType::Int, "4.2").is_err());
        assert_eq!(
            Value::parse(FieldType::Bool, "TRUE").unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            Value::parse(FieldType::Float, "1e3").unwrap(),
            Value::Float(1000.0)
        );
    }

    #[test]
    fn compare_mixed_numeric() {
        assert_eq!(
            Value::Int(2).partial_cmp_value(&Value::Float(2.5)),
            Some(Ordering::Less)
        );
        assert_eq!(
            Value::Str("a".into()).partial_cmp_value(&Value::Int(1)),
            None
        );
        assert_eq!(Value::Null.sort_cmp(&Value::Int(1)), Ordering::Less);
    }

    #[test]
    fn float_format() {
        assert_eq!(format_float(3.0), "3");
        assert_eq!(format_float(0.1), "0.1");
        assert_eq!(format_float(-12.5), "-12.5");
    }
}
