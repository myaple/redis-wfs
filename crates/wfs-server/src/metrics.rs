//! Minimal Prometheus-format metrics.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const BUCKETS_MS: &[f64] = &[
    1.0, 2.5, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0, 5000.0,
];

#[derive(Default)]
struct OpStats {
    count: u64,
    errors: u64,
    sum_ms: f64,
    features: u64,
    bytes: u64,
    buckets: [u64; 12],
}

/// Request metrics keyed by WFS operation.
#[derive(Default)]
pub struct Metrics {
    ops: Mutex<BTreeMap<&'static str, OpStats>>,
    in_flight: AtomicU64,
}

impl Metrics {
    pub fn start(&self) {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
    }

    pub fn finish(&self, op: &'static str, status: u16, ms: f64, features: usize, bytes: usize) {
        self.in_flight.fetch_sub(1, Ordering::Relaxed);
        let mut ops = self.ops.lock().unwrap_or_else(|e| e.into_inner());
        let s = ops.entry(op).or_default();
        s.count += 1;
        if status >= 400 {
            s.errors += 1;
        }
        s.sum_ms += ms;
        s.features += features as u64;
        s.bytes += bytes as u64;
        for (i, b) in BUCKETS_MS.iter().enumerate() {
            if ms <= *b {
                s.buckets[i] += 1;
            }
        }
    }

    pub fn render(&self) -> String {
        let ops = self.ops.lock().unwrap_or_else(|e| e.into_inner());
        let mut o = String::new();
        o.push_str("# TYPE wfs_requests_total counter\n");
        for (op, s) in ops.iter() {
            let _ = writeln!(o, "wfs_requests_total{{operation=\"{op}\"}} {}", s.count);
        }
        o.push_str("# TYPE wfs_request_errors_total counter\n");
        for (op, s) in ops.iter() {
            let _ = writeln!(
                o,
                "wfs_request_errors_total{{operation=\"{op}\"}} {}",
                s.errors
            );
        }
        o.push_str("# TYPE wfs_features_returned_total counter\n");
        for (op, s) in ops.iter() {
            let _ = writeln!(
                o,
                "wfs_features_returned_total{{operation=\"{op}\"}} {}",
                s.features
            );
        }
        o.push_str("# TYPE wfs_response_bytes_total counter\n");
        for (op, s) in ops.iter() {
            let _ = writeln!(
                o,
                "wfs_response_bytes_total{{operation=\"{op}\"}} {}",
                s.bytes
            );
        }
        o.push_str("# TYPE wfs_request_duration_ms histogram\n");
        for (op, s) in ops.iter() {
            for (i, b) in BUCKETS_MS.iter().enumerate() {
                let _ = writeln!(
                    o,
                    "wfs_request_duration_ms_bucket{{operation=\"{op}\",le=\"{b}\"}} {}",
                    s.buckets[i]
                );
            }
            let _ = writeln!(
                o,
                "wfs_request_duration_ms_bucket{{operation=\"{op}\",le=\"+Inf\"}} {}",
                s.count
            );
            let _ = writeln!(
                o,
                "wfs_request_duration_ms_sum{{operation=\"{op}\"}} {}",
                s.sum_ms
            );
            let _ = writeln!(
                o,
                "wfs_request_duration_ms_count{{operation=\"{op}\"}} {}",
                s.count
            );
        }
        let _ = writeln!(
            o,
            "# TYPE wfs_requests_in_flight gauge\nwfs_requests_in_flight {}",
            self.in_flight.load(Ordering::Relaxed)
        );
        o
    }
}
