//! HTTP load generator with built-in WFS scenarios.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use clap::Args;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use wfs_core::time::{format_timestamp, now_millis};

use crate::synth::{HOTSPOTS, Rng};

#[derive(Args, Debug, Clone)]
pub struct HttpArgs {
    /// WFS endpoint.
    #[arg(long, default_value = "http://127.0.0.1:8080/wfs")]
    url: String,
    /// Seconds per scenario.
    #[arg(long, default_value_t = 10.0)]
    duration: f64,
    /// Concurrent connections.
    #[arg(short, long, default_value_t = 32)]
    concurrency: usize,
    /// Comma-separated scenario names (default: all). Use `--list` to see them.
    #[arg(long)]
    scenarios: Option<String>,
    /// Qualified feature type name.
    #[arg(long, default_value = "wfs_redis:observations")]
    type_name: String,
    /// Highest feature id loaded (for GetFeatureById).
    #[arg(long, default_value_t = 1_000_000)]
    max_id: u64,
    /// Request gzip responses.
    #[arg(long)]
    gzip: bool,
    /// Time field; time-window scenarios are anchored at its newest value in the data.
    #[arg(long, default_value = "observed_at")]
    time_field: String,
    /// List scenarios and exit.
    #[arg(long)]
    list: bool,
}

struct Spec {
    post: Option<String>,
    query: String,
}

type Gen = fn(&mut Rng, &Ctx) -> Spec;

struct Ctx {
    tn: String,
    max_id: u64,
    now: i64,
}

fn enc(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

fn hotspot_bbox(r: &mut Rng, size: f64) -> (f64, f64, f64, f64) {
    let (x, y, s) = HOTSPOTS[r.below(HOTSPOTS.len() as u64) as usize];
    let cx = x + r.normal() * s * 0.3;
    let cy = y + r.normal() * s * 0.3;
    (
        cx - size / 2.0,
        cy - size / 2.0,
        cx + size / 2.0,
        cy + size / 2.0,
    )
}

fn kvp(ctx: &Ctx, extra: &str) -> String {
    format!(
        "service=WFS&version=2.0.0&request=GetFeature&typeNames={}&{extra}",
        enc(&ctx.tn)
    )
}

const SCENARIOS: &[(&str, &str, Gen)] = &[
    ("caps", "GetCapabilities 2.0.0", |_, _| Spec {
        post: None,
        query: "service=WFS&request=GetCapabilities&version=2.0.0".into(),
    }),
    (
        "bbox1_json_1k",
        "1x1 deg bbox at a hotspot, GeoJSON, count=1000",
        |r, c| {
            let (a, b, d, e) = hotspot_bbox(r, 1.0);
            Spec {
                post: None,
                query: kvp(
                    c,
                    &format!(
                        "bbox={a},{b},{d},{e},EPSG:4326&count=1000&outputFormat=application/json"
                    ),
                ),
            }
        },
    ),
    (
        "bbox1_gml32_1k",
        "1x1 deg bbox, GML 3.2, count=1000",
        |r, c| {
            let (a, b, d, e) = hotspot_bbox(r, 1.0);
            Spec {
                post: None,
                query: kvp(c, &format!("bbox={a},{b},{d},{e},EPSG:4326&count=1000")),
            }
        },
    ),
    (
        "bbox1_gml311_1k",
        "1x1 deg bbox, WFS 1.1 GML 3.1.1, maxFeatures=1000",
        |r, c| {
            let (a, b, d, e) = hotspot_bbox(r, 1.0);
            Spec {
                post: None,
                query: format!(
                    "service=WFS&version=1.1.0&request=GetFeature&typeName={}&bbox={a},{b},{d},{e},EPSG:4326&maxFeatures=1000",
                    enc(&c.tn)
                ),
            }
        },
    ),
    (
        "hits_bbox10",
        "resultType=hits over a 10x10 deg bbox (exact count)",
        |r, c| {
            let (a, b, d, e) = hotspot_bbox(r, 10.0);
            Spec {
                post: None,
                query: kvp(
                    c,
                    &format!("bbox={a},{b},{d},{e},EPSG:4326&resultType=hits"),
                ),
            }
        },
    ),
    (
        "recent15m_json_1k",
        "TIME = last 15 min (newest first), GeoJSON, count=1000",
        |_, c| {
            let t = format!(
                "{}/{}",
                format_timestamp(c.now - 15 * 60_000),
                format_timestamp(c.now)
            );
            Spec {
                post: None,
                query: kvp(
                    c,
                    &format!(
                        "time={}&sortBy=observed_at+DESC&count=1000&outputFormat=application/json",
                        enc(&t)
                    ),
                ),
            }
        },
    ),
    (
        "post_bbox_time_tag",
        "XML POST: bbox 4 deg AND last 2h AND platform_type=vessel, count=500",
        |r, c| {
            let (a, b, d, e) = hotspot_bbox(r, 4.0);
            let body = format!(
                r#"<wfs:GetFeature service="WFS" version="2.0.0" count="500" outputFormat="application/json" xmlns:wfs="http://www.opengis.net/wfs/2.0" xmlns:fes="http://www.opengis.net/fes/2.0" xmlns:gml="http://www.opengis.net/gml/3.2"><wfs:Query typeNames="{tn}"><fes:Filter><fes:And><fes:BBOX><fes:ValueReference>geom</fes:ValueReference><gml:Envelope srsName="EPSG:4326"><gml:lowerCorner>{a} {b}</gml:lowerCorner><gml:upperCorner>{d} {e}</gml:upperCorner></gml:Envelope></fes:BBOX><fes:After><fes:ValueReference>observed_at</fes:ValueReference><gml:TimeInstant gml:id="t0"><gml:timePosition>{t}</gml:timePosition></gml:TimeInstant></fes:After><fes:PropertyIsEqualTo><fes:ValueReference>platform_type</fes:ValueReference><fes:Literal>vessel</fes:Literal></fes:PropertyIsEqualTo></fes:And></fes:Filter></wfs:Query></wfs:GetFeature>"#,
                tn = c.tn,
                t = format_timestamp(c.now - 2 * 3_600_000)
            );
            Spec {
                post: Some(body),
                query: String::new(),
            }
        },
    ),
    (
        "sort_speed_bbox3",
        "3x3 deg bbox sorted by speed_kts DESC, count=100",
        |r, c| {
            let (a, b, d, e) = hotspot_bbox(r, 3.0);
            Spec {
                post: None,
                query: kvp(
                    c,
                    &format!(
                        "bbox={a},{b},{d},{e},EPSG:4326&sortBy=speed_kts+DESC&count=100&outputFormat=application/json"
                    ),
                ),
            }
        },
    ),
    (
        "numeric_range",
        "speed_kts BETWEEN x AND x+1 (index-driven), count=100",
        |r, c| {
            let lo = r.below(590);
            let f = format!(
                r#"<fes:Filter xmlns:fes="http://www.opengis.net/fes/2.0"><fes:PropertyIsBetween><fes:ValueReference>speed_kts</fes:ValueReference><fes:LowerBoundary><fes:Literal>{lo}</fes:Literal></fes:LowerBoundary><fes:UpperBoundary><fes:Literal>{}</fes:Literal></fes:UpperBoundary></fes:PropertyIsBetween></fes:Filter>"#,
                lo + 1
            );
            Spec {
                post: None,
                query: kvp(
                    c,
                    &format!("filter={}&count=100&outputFormat=application/json", enc(&f)),
                ),
            }
        },
    ),
    ("by_id", "GetFeatureById stored query", |r, c| {
        let id = r.below(c.max_id);
        Spec {
            post: None,
            query: format!(
                "service=WFS&version=2.0.0&request=GetFeature&storedQuery_id=urn:ogc:def:query:OGC-WFS::GetFeatureById&ID=observations.{id}"
            ),
        }
    }),
    (
        "bbox20_json_10k",
        "20x20 deg bbox, GeoJSON, count=10000",
        |r, c| {
            let (a, b, d, e) = hotspot_bbox(r, 20.0);
            Spec {
                post: None,
                query: kvp(
                    c,
                    &format!(
                        "bbox={a},{b},{d},{e},EPSG:4326&count=10000&outputFormat=application/json"
                    ),
                ),
            }
        },
    ),
    (
        "global_json_100k",
        "no filter, GeoJSON, count=100000 (bulk export throughput)",
        |r, c| {
            let start = r.below(1_000_000);
            Spec {
                post: None,
                query: kvp(
                    c,
                    &format!("count=100000&startIndex={start}&outputFormat=application/json"),
                ),
            }
        },
    ),
    (
        "bbox1_fgb_1k",
        "1x1 deg bbox at a hotspot, FlatGeobuf, count=1000",
        |r, c| {
            let (a, b, d, e) = hotspot_bbox(r, 1.0);
            Spec {
                post: None,
                query: kvp(
                    c,
                    &format!("bbox={a},{b},{d},{e},EPSG:4326&count=1000&outputFormat={FGB}"),
                ),
            }
        },
    ),
    (
        "recent15m_fgb_1k",
        "TIME = last 15 min (newest first), FlatGeobuf, count=1000",
        |_, c| {
            let t = format!(
                "{}/{}",
                format_timestamp(c.now - 15 * 60_000),
                format_timestamp(c.now)
            );
            Spec {
                post: None,
                query: kvp(
                    c,
                    &format!(
                        "time={}&sortBy=observed_at+DESC&count=1000&outputFormat={FGB}",
                        enc(&t)
                    ),
                ),
            }
        },
    ),
    (
        "bbox20_fgb_10k",
        "20x20 deg bbox, FlatGeobuf, count=10000",
        |r, c| {
            let (a, b, d, e) = hotspot_bbox(r, 20.0);
            Spec {
                post: None,
                query: kvp(
                    c,
                    &format!("bbox={a},{b},{d},{e},EPSG:4326&count=10000&outputFormat={FGB}"),
                ),
            }
        },
    ),
    (
        "global_fgb_100k",
        "no filter, FlatGeobuf, count=100000 (bulk export throughput)",
        |r, c| {
            let start = r.below(1_000_000);
            Spec {
                post: None,
                query: kvp(
                    c,
                    &format!("count=100000&startIndex={start}&outputFormat={FGB}"),
                ),
            }
        },
    ),
];

const FGB: &str = "application/flatgeobuf";

/// Fully decodes a FlatGeobuf body with the reference reader; returns the
/// feature count after checking it against the header.
fn validate_fgb(body: &[u8]) -> Result<u64, String> {
    use flatgeobuf::{FallibleStreamingIterator, FgbReader};
    let mut cur = std::io::Cursor::new(body);
    let rd = FgbReader::open(&mut cur).map_err(|e| e.to_string())?;
    let declared = rd.header().features_count();
    let mut it = rd.select_all_seq().map_err(|e| e.to_string())?;
    let mut n = 0u64;
    while let Some(f) = it.next().map_err(|e| e.to_string())? {
        f.geometry().ok_or("feature without geometry")?;
        n += 1;
    }
    if n != declared {
        return Err(format!("decoded {n} features, header says {declared}"));
    }
    Ok(n)
}

fn returned(body: &[u8]) -> u64 {
    if body.starts_with(&fgb_magic()) {
        let mut cur = std::io::Cursor::new(body);
        return flatgeobuf::FgbReader::open(&mut cur)
            .map(|r| r.header().features_count())
            .unwrap_or(0);
    }
    let s = String::from_utf8_lossy(&body[body.len().saturating_sub(4096)..]);
    let head = String::from_utf8_lossy(&body[..body.len().min(1200)]);
    for (hay, key) in [
        (&s, "\"numberReturned\":"),
        (&head, "numberReturned=\""),
        (&head, "numberOfFeatures=\""),
    ] {
        if let Some(i) = hay.find(key) {
            let rest = &hay[i + key.len()..];
            let n: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(v) = n.parse() {
                return v;
            }
        }
    }
    u64::from(body.starts_with(b"{\"type\":\"Feature\"") || head.contains("gml:id="))
}

/// Newest value of the time field in the served data (so that time-window scenarios
/// hit data even when the dataset was loaded a while ago).
async fn newest_time(client: &Client<HttpConnector, Full<Bytes>>, a: &HttpArgs) -> Option<i64> {
    let url = format!(
        "{}?service=WFS&version=2.0.0&request=GetFeature&typeNames={}&count=1&sortBy={}+DESC&outputFormat=application/json",
        a.url,
        enc(&a.type_name),
        enc(&a.time_field)
    );
    let req = Request::builder()
        .uri(url)
        .body(Full::new(Bytes::new()))
        .ok()?;
    let resp = client.request(req).await.ok()?;
    let body = resp.into_body().collect().await.ok()?.to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).ok()?;
    let t = v["features"][0]["properties"][a.time_field.as_str()].as_str()?;
    wfs_core::time::parse_timestamp(t)
}

pub async fn run(a: HttpArgs) -> Result<(), String> {
    if a.list {
        for (n, d, _) in SCENARIOS {
            println!("{n:22} {d}");
        }
        return Ok(());
    }
    let selected: Vec<&(&str, &str, Gen)> = match &a.scenarios {
        Some(s) => {
            let names: Vec<&str> = s.split(',').map(str::trim).collect();
            SCENARIOS
                .iter()
                .filter(|(n, _, _)| names.contains(n))
                .collect()
        }
        None => SCENARIOS.iter().collect(),
    };
    let mut conn = HttpConnector::new();
    conn.set_nodelay(true);
    let client: Client<HttpConnector, Full<Bytes>> = Client::builder(TokioExecutor::new())
        .pool_max_idle_per_host(a.concurrency * 2)
        .build(conn);
    let now = newest_time(&client, &a).await.unwrap_or_else(now_millis);
    println!("| scenario | req/s | p50 ms | p90 ms | p99 ms | features/s | MB/s | errors |");
    println!("|---|---:|---:|---:|---:|---:|---:|---:|");
    for (name, _desc, make) in selected {
        let ctx = Arc::new(Ctx {
            tn: a.type_name.clone(),
            max_id: a.max_id,
            now,
        });
        // Warm-up.
        let deadline = Instant::now() + Duration::from_secs_f64(a.duration);
        let mut tasks = vec![];
        for w in 0..a.concurrency {
            let client = client.clone();
            let ctx = ctx.clone();
            let url = a.url.clone();
            let make = *make;
            let gzip = a.gzip;
            tasks.push(tokio::spawn(async move {
                let mut rng = Rng::new(w as u64 * 7919 + 1);
                let mut lat = Vec::with_capacity(4096);
                let (mut bytes, mut feats, mut errors) = (0u64, 0u64, 0u64);
                let mut validated = false;
                while Instant::now() < deadline {
                    let spec = make(&mut rng, &ctx);
                    let mut b = Request::builder();
                    if gzip {
                        b = b.header("accept-encoding", "gzip");
                    }
                    let req = match &spec.post {
                        Some(body) => b
                            .method("POST")
                            .uri(&url)
                            .header("content-type", "application/xml")
                            .body(Full::new(Bytes::from(body.clone()))),
                        None => b
                            .method("GET")
                            .uri(format!("{url}?{}", spec.query))
                            .body(Full::new(Bytes::new())),
                    }
                    .expect("request");
                    let t0 = Instant::now();
                    match client.request(req).await {
                        Ok(resp) => {
                            let ok = resp.status().is_success();
                            // GetFeatureById on an id that has aged off: a correct answer.
                            let miss = resp.status() == hyper::StatusCode::NOT_FOUND;
                            match resp.into_body().collect().await {
                                Ok(body) => {
                                    let body = body.to_bytes();
                                    lat.push(t0.elapsed().as_micros() as u32);
                                    bytes += body.len() as u64;
                                    if ok {
                                        if !gzip {
                                            feats += returned(&body);
                                            if !validated && body.starts_with(&fgb_magic()) {
                                                validated = true;
                                                if let Err(e) = validate_fgb(&body) {
                                                    errors += 1;
                                                    eprintln!("invalid FlatGeobuf: {e}");
                                                }
                                            }
                                        }
                                    } else if !miss {
                                        errors += 1;
                                        if errors == 1 {
                                            eprintln!(
                                                "error response: {}",
                                                String::from_utf8_lossy(
                                                    &body[..body.len().min(400)]
                                                )
                                            );
                                        }
                                    }
                                }
                                Err(_) => errors += 1,
                            }
                        }
                        Err(e) => {
                            errors += 1;
                            if errors == 1 {
                                eprintln!("request error: {e}");
                            }
                        }
                    }
                }
                (lat, bytes, feats, errors)
            }));
        }
        let mut lat = Vec::new();
        let (mut bytes, mut feats, mut errors) = (0u64, 0u64, 0u64);
        for t in tasks {
            let (l, b, f, e) = t.await.map_err(|e| e.to_string())?;
            lat.extend(l);
            bytes += b;
            feats += f;
            errors += e;
        }
        lat.sort_unstable();
        let pct = |p: f64| -> f64 {
            if lat.is_empty() {
                0.0
            } else {
                lat[((lat.len() as f64 * p) as usize).min(lat.len() - 1)] as f64 / 1000.0
            }
        };
        let secs = a.duration;
        println!(
            "| {name} | {:.0} | {:.2} | {:.2} | {:.2} | {:.0} | {:.1} | {errors} |",
            lat.len() as f64 / secs,
            pct(0.5),
            pct(0.9),
            pct(0.99),
            feats as f64 / secs,
            bytes as f64 / secs / 1e6
        );
    }
    Ok(())
}

fn fgb_magic() -> [u8; 8] {
    [b'f', b'g', b'b', 3, b'f', b'g', b'b', 0]
}
