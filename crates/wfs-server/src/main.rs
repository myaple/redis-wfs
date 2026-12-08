use std::path::PathBuf;

use clap::Parser;
use poem::Server;
use poem::listener::TcpListener;
use tracing_subscriber::EnvFilter;
use wfs_server::{Config, app_from_config};

/// redis-wfs: an OGC WFS 1.1.0 / 2.0.0 server for data held in Redis.
#[derive(Parser, Debug)]
#[command(name = "redis-wfs", version, about)]
struct Args {
    /// Configuration file (TOML).
    #[arg(short, long, env = "WFS_CONFIG", default_value = "config/example.toml")]
    config: PathBuf,
    /// Override `server.bind`.
    #[arg(long, env = "WFS_BIND")]
    bind: Option<String>,
    /// Override `redis.url`.
    #[arg(long, env = "REDIS_URL")]
    redis_url: Option<String>,
    /// Override `redis.replica_urls` (comma-separated).
    #[arg(long, env = "REDIS_REPLICA_URLS", value_delimiter = ',')]
    redis_replica_urls: Option<Vec<String>>,
    /// Override `service.public_url`.
    #[arg(long, env = "WFS_PUBLIC_URL")]
    public_url: Option<String>,
    /// Validate the configuration and exit.
    #[arg(long)]
    check_config: bool,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let args = Args::parse();
    let mut cfg = match Config::load(&args.config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return std::process::ExitCode::from(2);
        }
    };
    if let Some(b) = args.bind {
        cfg.server.bind = b;
    }
    if let Some(u) = args.redis_url {
        cfg.redis.url = u;
    }
    if let Some(r) = args.redis_replica_urls {
        cfg.redis.replica_urls = r
            .into_iter()
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .collect();
    }
    if let Some(p) = args.public_url {
        cfg.service.public_url = Some(p);
    }
    if args.check_config {
        println!(
            "configuration OK: {} feature type(s)",
            cfg.feature_types.len()
        );
        return std::process::ExitCode::SUCCESS;
    }
    let app = match app_from_config(&cfg).await {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            return std::process::ExitCode::from(1);
        }
    };
    tracing::info!(bind = %cfg.server.bind, types = cfg.feature_types.len(), "redis-wfs listening (WFS at /wfs, OpenAPI UI at /docs)");
    let shutdown = async {
        let ctrl_c = tokio::signal::ctrl_c();
        #[cfg(unix)]
        {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("signal handler");
            tokio::select! { _ = ctrl_c => {}, _ = term.recv() => {} }
        }
        #[cfg(not(unix))]
        {
            let _ = ctrl_c.await;
        }
    };
    match Server::new(TcpListener::bind(cfg.server.bind.clone()))
        .run_with_graceful_shutdown(app, shutdown, Some(std::time::Duration::from_secs(10)))
        .await
    {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("server error: {e}");
            std::process::ExitCode::from(1)
        }
    }
}
