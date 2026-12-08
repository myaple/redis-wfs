//! Synthetic loader: generates `--records` features spread uniformly over the last
//! `--hours` hours and writes them with [`wfs_redis::FeatureWriter`] (the reference
//! ingestion layout), using several connections and deep pipelines.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use clap::Args;
use wfs_core::time::now_millis;
use wfs_redis::FeatureWriter;

use crate::synth::{Rng, feature};

#[derive(Args, Debug)]
pub struct LoadArgs {
    /// Server configuration file providing schema and storage layout.
    #[arg(short, long, default_value = "config/example.toml")]
    config: std::path::PathBuf,
    /// Feature type to load (default: first in config).
    #[arg(long)]
    type_name: Option<String>,
    /// Number of records.
    #[arg(short = 'n', long, default_value_t = 1_000_000)]
    records: u64,
    /// Spread records over the last N hours.
    #[arg(long, default_value_t = 23.5)]
    hours: f64,
    /// Parallel writer connections.
    #[arg(long, default_value_t = 8)]
    writers: u64,
    /// Features per pipeline flush.
    #[arg(long, default_value_t = 2000)]
    batch: u64,
    /// Redis URL (default from config).
    #[arg(long, env = "REDIS_URL")]
    redis_url: Option<String>,
    /// FLUSHDB before loading.
    #[arg(long)]
    flush: bool,
    /// PRNG seed.
    #[arg(long, default_value_t = 42)]
    seed: u64,
}

pub async fn run(a: LoadArgs) -> Result<(), String> {
    let cfg = wfs_server::Config::load(&a.config)?;
    let entry = match &a.type_name {
        Some(n) => cfg
            .feature_types
            .iter()
            .find(|f| &f.def.name == n)
            .ok_or(format!("unknown type {n}"))?,
        None => &cfg.feature_types[0],
    }
    .clone();
    let url = a.redis_url.clone().unwrap_or(cfg.redis.url.clone());
    let client = redis::Client::open(url.as_str()).map_err(|e| e.to_string())?;
    if a.flush {
        let mut c = client
            .get_multiplexed_async_connection_with_config(
                &redis::AsyncConnectionConfig::new().set_response_timeout(None),
            )
            .await
            .map_err(|e| e.to_string())?;
        let _: () = redis::cmd("FLUSHDB")
            .query_async(&mut c)
            .await
            .map_err(|e| e.to_string())?;
    }
    let def = Arc::new(entry.def.clone());
    let now = now_millis();
    let span_ms = (a.hours * 3_600_000.0) as i64;
    let start_ms = now - span_ms;
    let done = Arc::new(AtomicU64::new(0));
    let t0 = Instant::now();
    let per = a.records.div_ceil(a.writers.max(1));
    let mut handles = vec![];
    for w in 0..a.writers.max(1) {
        let lo = w * per;
        let hi = ((w + 1) * per).min(a.records);
        if lo >= hi {
            continue;
        }
        let def = def.clone();
        let storage = entry.storage.clone();
        let client = client.clone();
        let done = done.clone();
        let batch = a.batch.max(1);
        let total = a.records;
        let seed = a.seed;
        handles.push(tokio::spawn(async move {
            let mut conn = client
                .get_multiplexed_async_connection_with_config(
                    &redis::AsyncConnectionConfig::new().set_response_timeout(None),
                )
                .await
                .map_err(|e| e.to_string())?;
            let mut writer = FeatureWriter::new(def.clone(), storage);
            let mut rng = Rng::new(seed ^ (w + 1));
            let mut pipe = redis::Pipeline::new();
            let mut n = 0u64;
            for id in lo..hi {
                // Times increase with id so the dataset resembles a live stream.
                let t = start_ms + ((id as i128 * span_ms as i128) / total.max(1) as i128) as i64;
                let f = feature(&def, id, t, &mut rng);
                writer
                    .write(&mut pipe, &f, now)
                    .map_err(|e| e.to_string())?;
                n += 1;
                if n.is_multiple_of(batch) {
                    let _: () = pipe
                        .query_async(&mut conn)
                        .await
                        .map_err(|e| e.to_string())?;
                    pipe = redis::Pipeline::new();
                    done.fetch_add(batch, Ordering::Relaxed);
                }
            }
            writer.trim_buckets(&mut pipe, now);
            if !pipe.is_empty() {
                let _: () = pipe
                    .query_async(&mut conn)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            done.fetch_add(n % batch, Ordering::Relaxed);
            Ok::<(), String>(())
        }));
    }
    let progress = {
        let done = done.clone();
        let total = a.records;
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                let d = done.load(Ordering::Relaxed);
                let el = t0.elapsed().as_secs_f64();
                eprintln!("  {d}/{total} records ({:.0}/s)", d as f64 / el);
                if d >= total {
                    break;
                }
            }
        })
    };
    for h in handles {
        h.await.map_err(|e| e.to_string())??;
    }
    progress.abort();
    let el = t0.elapsed().as_secs_f64();
    println!(
        "loaded {} records into '{}' in {:.1}s ({:.0} records/s, {} fields/record)",
        a.records,
        def.name,
        el,
        a.records as f64 / el,
        def.fields.len()
    );
    let mut c = client
        .get_multiplexed_async_connection_with_config(
            &redis::AsyncConnectionConfig::new().set_response_timeout(None),
        )
        .await
        .map_err(|e| e.to_string())?;
    let info: String = redis::cmd("INFO")
        .arg("memory")
        .query_async(&mut c)
        .await
        .map_err(|e| e.to_string())?;
    let used: Option<u64> = info
        .lines()
        .find_map(|l| l.strip_prefix("used_memory:"))
        .and_then(|v| v.trim().parse().ok());
    if let Some(used) = used {
        println!(
            "redis used_memory: {:.2} GiB ({:.0} bytes/record incl. indexes)",
            used as f64 / (1u64 << 30) as f64,
            used as f64 / a.records.max(1) as f64
        );
    }
    Ok(())
}
