//! Key naming.

/// Builds the Redis keys of one feature type.
#[derive(Debug, Clone)]
pub struct KeySchema {
    base: String,
    bucket_ms: i64,
}

impl KeySchema {
    pub fn new(prefix: &str, type_name: &str, bucket_seconds: u64) -> Self {
        KeySchema {
            base: format!("{prefix}:{type_name}"),
            bucket_ms: bucket_seconds as i64 * 1000,
        }
    }

    /// `{p}:{type}`
    pub fn base(&self) -> &str {
        &self.base
    }

    /// Record key.
    pub fn record(&self, id: &str) -> String {
        let mut s = String::with_capacity(self.base.len() + 3 + id.len());
        s.push_str(&self.base);
        s.push_str(":f:");
        s.push_str(id);
        s
    }

    /// Length of the record key prefix (`{p}:{type}:f:`).
    pub fn record_prefix(&self) -> String {
        format!("{}:f:", self.base)
    }

    /// Sorted set of live bucket ids.
    pub fn buckets(&self) -> String {
        format!("{}:buckets", self.base)
    }

    /// Bucket id for a timestamp.
    pub fn bucket_of(&self, ms: i64) -> i64 {
        if self.bucket_ms <= 0 {
            0
        } else {
            ms.div_euclid(self.bucket_ms)
        }
    }

    /// `[start, end)` of a bucket in epoch ms.
    pub fn bucket_span(&self, b: i64) -> (i64, i64) {
        if self.bucket_ms <= 0 {
            (i64::MIN, i64::MAX)
        } else {
            (b * self.bucket_ms, (b + 1) * self.bucket_ms)
        }
    }

    pub fn bucketed(&self) -> bool {
        self.bucket_ms > 0
    }

    pub fn time_index(&self, b: i64) -> String {
        format!("{}:{b}:t", self.base)
    }

    pub fn geo_index(&self, b: i64) -> String {
        format!("{}:{b}:g", self.base)
    }

    pub fn numeric_index(&self, b: i64, field: &str) -> String {
        format!("{}:{b}:n:{field}", self.base)
    }

    pub fn tag_index(&self, b: i64, field: &str, value: &str) -> String {
        format!("{}:{b}:s:{field}:{value}", self.base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let k = KeySchema::new("wfs", "obs", 3600);
        assert_eq!(k.record("42"), "wfs:obs:f:42");
        assert_eq!(k.bucket_of(3_600_000 * 5 + 1), 5);
        assert_eq!(k.bucket_of(-1), -1);
        assert_eq!(k.bucket_span(5), (18_000_000, 21_600_000));
        assert_eq!(k.time_index(5), "wfs:obs:5:t");
        assert_eq!(k.tag_index(5, "kind", "ship"), "wfs:obs:5:s:kind:ship");
        let flat = KeySchema::new("wfs", "obs", 0);
        assert_eq!(flat.bucket_of(123456789), 0);
    }
}
