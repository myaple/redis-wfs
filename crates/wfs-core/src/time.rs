//! ISO-8601 / RFC-3339 helpers. All instants are stored as UTC epoch milliseconds.

use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};

/// Parse a timestamp into epoch milliseconds (UTC).
///
/// Accepted forms: RFC 3339 (`2024-01-02T03:04:05.123Z`, with offset),
/// naive date-times (`2024-01-02T03:04:05`, `2024-01-02 03:04:05`, assumed UTC),
/// dates (`2024-01-02`, start of day UTC) and integral epoch values
/// (seconds if < 1e11, otherwise milliseconds).
pub fn parse_timestamp(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // Fast path: epoch integers (the recommended storage form).
    if s.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        && !s[1..].contains('-')
        && let Ok(n) = s.parse::<i64>()
    {
        return Some(if n.abs() < 100_000_000_000 {
            n * 1000
        } else {
            n
        });
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%dT%H:%M:%S%.fZ",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(Utc.from_utc_datetime(&ndt).timestamp_millis());
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return d
            .and_hms_opt(0, 0, 0)
            .map(|ndt| Utc.from_utc_datetime(&ndt).timestamp_millis());
    }
    if let Some(rest) = s.strip_suffix('Z')
        && let Ok(d) = NaiveDate::parse_from_str(rest, "%Y-%m-%d")
    {
        return d
            .and_hms_opt(0, 0, 0)
            .map(|ndt| Utc.from_utc_datetime(&ndt).timestamp_millis());
    }
    if let Ok(n) = s.parse::<i64>() {
        return Some(if n.abs() < 100_000_000_000 {
            n * 1000
        } else {
            n
        });
    }
    if let Ok(f) = s.parse::<f64>()
        && f.is_finite()
    {
        let n = f as i64;
        return Some(if n.abs() < 100_000_000_000 {
            (f * 1000.0) as i64
        } else {
            n
        });
    }
    None
}

/// Format epoch milliseconds as RFC 3339 UTC (`2024-01-02T03:04:05.123Z`, millis omitted when zero).
pub fn format_timestamp(ms: i64) -> String {
    let mut out = String::with_capacity(24);
    write_timestamp(&mut out, ms);
    out
}

/// Append an RFC 3339 rendering of `ms` to `out` without intermediate allocation
/// for the common case.
pub fn write_timestamp(out: &mut String, ms: i64) {
    match Utc.timestamp_millis_opt(ms).single() {
        Some(dt) => {
            let fmt = if ms.rem_euclid(1000) == 0 {
                SecondsFormat::Secs
            } else {
                SecondsFormat::Millis
            };
            out.push_str(&dt.to_rfc3339_opts(fmt, true));
        }
        None => out.push_str("1970-01-01T00:00:00Z"),
    }
}

/// Current time in epoch milliseconds.
pub fn now_millis() -> i64 {
    Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_forms() {
        assert_eq!(parse_timestamp("1970-01-01T00:00:01Z"), Some(1000));
        assert_eq!(parse_timestamp("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(parse_timestamp("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(parse_timestamp("1970-01-02"), Some(86_400_000));
        assert_eq!(parse_timestamp("1970-01-01T00:00:02"), Some(2000));
        assert_eq!(parse_timestamp("1700000000"), Some(1_700_000_000_000));
        assert_eq!(parse_timestamp("1700000000123"), Some(1_700_000_000_123));
        assert_eq!(parse_timestamp("garbage"), None);
    }

    #[test]
    fn format_roundtrip() {
        assert_eq!(format_timestamp(1500), "1970-01-01T00:00:01.500Z");
        assert_eq!(format_timestamp(1000), "1970-01-01T00:00:01Z");
        let ms = 1_733_700_000_123;
        assert_eq!(parse_timestamp(&format_timestamp(ms)), Some(ms));
    }
}
