//! `wfs-bench load` — write synthetic features into Redis using the reference layout.
//! `wfs-bench http` — drive a running redis-wfs with concurrent WFS requests.
//! `wfs-bench encode` — time the output encoders alone (no Redis, no HTTP).

mod encode;
mod http;
mod load;
mod synth;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(about = "redis-wfs benchmark tools")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Load synthetic features (schema from the server config file).
    Load(load::LoadArgs),
    /// Run HTTP benchmark scenarios against a server.
    Http(http::HttpArgs),
    /// Encoder-only microbenchmark of GML / GeoJSON / FlatGeobuf.
    Encode(encode::EncodeArgs),
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let r = match cli.cmd {
        Cmd::Load(a) => load::run(a).await,
        Cmd::Http(a) => http::run(a).await,
        Cmd::Encode(a) => encode::run(a),
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
