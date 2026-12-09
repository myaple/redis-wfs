//! `wfs-bench encode` — encoder-only microbenchmark (no Redis, no HTTP).
//!
//! Generates synthetic features for a configured feature type and times each
//! output format's encoder on the same `QueryResult`, plus gzip (the server's
//! `Compression::fast()` level) of each body.

use std::io::Write;
use std::time::Instant;

use clap::Args;
use wfs_core::{Crs, QueryResult};
use wfs_protocol::encode::{self, Block, CollectionInfo};
use wfs_protocol::fgb;

use crate::synth::{Rng, feature};

#[derive(Args)]
pub struct EncodeArgs {
    /// Server configuration file providing the schema.
    #[arg(short, long, default_value = "config/example.toml")]
    config: std::path::PathBuf,
    /// Features per response.
    #[arg(short, long, default_value_t = 10_000)]
    features: usize,
    /// Timed iterations per format (median reported).
    #[arg(short, long, default_value_t = 20)]
    iterations: usize,
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

pub fn run(a: EncodeArgs) -> Result<(), String> {
    let cfg = wfs_server::Config::load(&a.config)?;
    let def = &cfg.feature_types[0].def;
    let mut rng = Rng::new(42);
    let t0 = 1_765_000_000_000i64;
    let features = (0..a.features as u64)
        .map(|i| feature(def, i, t0 + i as i64 * 10, &mut rng))
        .collect();
    let result = QueryResult {
        features,
        selected_fields: (0..def.fields.len()).collect(),
        include_geometry: true,
        ..Default::default()
    };
    let blocks = [Block {
        def,
        result: &result,
        crs: Crs::wgs84_urn(),
    }];
    let info = CollectionInfo {
        number_matched: None,
        number_returned: a.features as u64,
        time_stamp: "2026-01-01T00:00:00Z",
        next: None,
        previous: None,
        schema_location: "",
    };
    type Enc<'a> = Box<dyn Fn() -> Vec<u8> + 'a>;
    let formats: Vec<(&str, Enc)> = vec![
        (
            "GML 3.2",
            Box::new(|| {
                encode::gml32_collection("ns", "urn:x", &blocks, &info, false).into_bytes()
            }),
        ),
        (
            "GeoJSON",
            Box::new(|| encode::geojson_collection(&blocks, &info, false).into_bytes()),
        ),
        (
            "FlatGeobuf",
            Box::new(|| fgb::flatgeobuf_collection(&blocks, &info, false)),
        ),
    ];
    println!(
        "{} features x {} fields, median of {} runs\n",
        a.features,
        def.fields.len(),
        a.iterations
    );
    println!(
        "| format | encode ms | ns/feature | Mfeatures/s | body MB | bytes/feature | gzip ms | gzip MB | gzip bytes/feature |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|");
    for (name, f) in &formats {
        let _ = f(); // warm-up
        let mut times = Vec::with_capacity(a.iterations);
        let mut gz_times = Vec::with_capacity(a.iterations);
        let (mut len, mut gz_len) = (0, 0);
        for _ in 0..a.iterations {
            let s = Instant::now();
            let body = f();
            times.push(s.elapsed().as_secs_f64());
            len = body.len();
            let s = Instant::now();
            let mut z = flate2::write::GzEncoder::new(
                Vec::with_capacity(len / 4),
                flate2::Compression::fast(),
            );
            z.write_all(&body).map_err(|e| e.to_string())?;
            let z = z.finish().map_err(|e| e.to_string())?;
            gz_times.push(s.elapsed().as_secs_f64());
            gz_len = z.len();
        }
        let t = median(times);
        let gt = median(gz_times);
        let n = a.features as f64;
        println!(
            "| {name} | {:.2} | {:.0} | {:.2} | {:.2} | {:.0} | {:.2} | {:.2} | {:.0} |",
            t * 1e3,
            t * 1e9 / n,
            n / t / 1e6,
            len as f64 / 1e6,
            len as f64 / n,
            gt * 1e3,
            gz_len as f64 / 1e6,
            gz_len as f64 / n,
        );
    }
    Ok(())
}
