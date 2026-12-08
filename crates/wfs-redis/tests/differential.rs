//! Differential tests: every query is answered by both the Redis store and the
//! reference in-memory store, and the answers must agree.
//!
//! Requires a Redis server at `REDIS_URL` (default `redis://127.0.0.1:6379`).
//! The tests are skipped (pass trivially) if no server is reachable, unless
//! `REQUIRE_REDIS=1` is set (as in CI).

use std::sync::Arc;

use wfs_core::schema::GeometryDef;
use wfs_core::time::now_millis;
use wfs_core::*;
use wfs_redis::*;

fn schema(name: &str) -> FeatureTypeDef {
    let mut d = FeatureTypeDef::new(
        name,
        GeometryDef::default(),
        vec![
            FieldDef::new("t", FieldType::DateTime),
            FieldDef::new("kind", FieldType::String).indexed(IndexKind::Tag),
            FieldDef::new("speed", FieldType::Float).indexed(IndexKind::Numeric),
            FieldDef::new("heading", FieldType::Int),
            FieldDef::new("name", FieldType::String),
            FieldDef::new("active", FieldType::Bool),
        ],
    )
    .with_time_field("t");
    d.finalize().unwrap();
    d
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn f(&mut self) -> f64 {
        (self.next() % 1_000_000) as f64 / 1_000_000.0
    }
}

async fn setup(name: &str, codec: CodecKind, n: usize) -> Option<(RedisStore, MemoryStore, i64)> {
    let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into());
    let pool = match RedisPool::connect(&url, 2).await {
        Ok(p) => Arc::new(p),
        Err(e) => {
            if std::env::var("REQUIRE_REDIS").is_ok() {
                panic!("redis unavailable: {e}");
            }
            eprintln!("skipping: redis unavailable: {e}");
            return None;
        }
    };
    let mut conn = pool.get();
    let pong: redis::RedisResult<String> = redis::cmd("PING").query_async(&mut conn).await;
    if pong.is_err() {
        if std::env::var("REQUIRE_REDIS").is_ok() {
            panic!("redis unavailable");
        }
        return None;
    }
    let prefix = format!("wfstest{}{:?}", now_millis() % 1_000_000_007, codec);
    let cfg = RedisTypeConfig {
        key_prefix: prefix,
        bucket_seconds: 3600,
        retention_seconds: Some(48 * 3600),
        codec,
        geometry: if codec == CodecKind::Json {
            GeometryEncoding::GeoJson {
                field: "geometry".into(),
            }
        } else {
            GeometryEncoding::default()
        },
        max_feature_extent_deg: 0.0,
    };
    let def = schema(name);
    let mem = MemoryStore::new();
    mem.add_type(def.clone());
    let mut writer = FeatureWriter::new(Arc::new(def.clone()), cfg.clone());
    let now = now_millis();
    let base = now - 6 * 3600 * 1000;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ n as u64);
    let kinds = ["ship", "plane", "truck", "train", "drone"];
    let mut pipe = redis::Pipeline::new();
    for i in 0..n {
        let t = base + (i as i64) * 4000 + (rng.next() % 3000) as i64;
        let f = Feature::new(
            i.to_string(),
            Some(Geometry::Point(Coord::new(
                -20.0 + rng.f() * 40.0,
                -10.0 + rng.f() * 20.0,
            ))),
            vec![
                Value::DateTime(t),
                Value::Str(kinds[(rng.next() % 5) as usize].into()),
                Value::Float((rng.f() * 1000.0).round() / 10.0 + i as f64 * 1e-6),
                Value::Int((rng.next() % 360) as i64),
                Value::Str(format!("unit-{}", rng.next() % 500).into()),
                Value::Bool(rng.next().is_multiple_of(2)),
            ],
        );
        writer.write(&mut pipe, &f, now).unwrap();
        mem.insert(name, f).unwrap();
        if i % 500 == 499 {
            let _: () = pipe.query_async(&mut conn).await.unwrap();
            pipe = redis::Pipeline::new();
        }
    }
    if !pipe.is_empty() {
        let _: () = pipe.query_async(&mut conn).await.unwrap();
    }
    let store = RedisStore::with_pool(
        pool,
        RedisStoreConfig {
            fetch_batch: 128,
            max_spatial_ranges: 16,
            ..Default::default()
        },
        vec![RedisLayer::new(def, cfg)],
    );
    Some((store, mem, base))
}

fn cmp(p: &str, op: CmpOp, l: impl ToString) -> Filter {
    Filter::Compare {
        property: p.into(),
        op,
        literal: l.to_string(),
        match_case: true,
    }
}

fn bbox(x0: f64, y0: f64, x1: f64, y1: f64) -> Filter {
    Filter::Spatial {
        op: SpatialOp::BBox,
        property: None,
        geometry: Envelope::new(x0, y0, x1, y1).to_polygon(),
        distance: None,
    }
}

async fn check(redis: &RedisStore, mem: &MemoryStore, label: &str, mut q: Query) {
    let r = redis
        .query(&q)
        .await
        .unwrap_or_else(|e| panic!("{label}: redis error {e}"));
    if q.sort_by.is_empty() {
        q.sort_by.push(SortBy {
            property: "t".into(),
            descending: false,
        });
    }
    let m = mem.query(&q).await.unwrap();
    if let Some(n) = r.number_matched {
        assert_eq!(Some(n), m.number_matched, "{label}: numberMatched");
    }
    let rid: Vec<&str> = r.features.iter().map(|f| &*f.id).collect();
    let mid: Vec<&str> = m.features.iter().map(|f| &*f.id).collect();
    assert_eq!(rid, mid, "{label}: ids");
    assert_eq!(r.features, m.features, "{label}: features");
    let mut hq = q.clone();
    hq.hits_only = true;
    let rh = redis.query(&hq).await.unwrap();
    assert_eq!(rh.number_matched, m.number_matched, "{label}: hits");
    assert!(rh.features.is_empty());
}

async fn suite(codec: CodecKind) {
    let name = "obs";
    let Some((r, m, base)) = setup(name, codec, 5000).await else {
        return;
    };
    let q = |f: Filter| {
        let mut q = Query::new(name);
        q.filter = f;
        q.count = Some(100);
        q
    };
    let hour = 3_600_000i64;
    check(&r, &m, "all", q(Filter::Include)).await;
    let mut paged = q(Filter::Include);
    paged.start_index = 4950;
    check(&r, &m, "all-paged-tail", paged).await;
    let mut paged = q(Filter::Include);
    paged.start_index = 1234;
    paged.count = Some(7);
    check(&r, &m, "all-paged-mid", paged).await;
    check(&r, &m, "bbox", q(bbox(-5.0, -5.0, 5.0, 5.0))).await;
    check(&r, &m, "bbox-small", q(bbox(1.0, 1.0, 2.0, 2.0))).await;
    check(
        &r,
        &m,
        "time-window",
        q(cmp("t", CmpOp::Ge, base + hour + 17).and_lt(base + 3 * hour)),
    )
    .await;
    check(
        &r,
        &m,
        "bbox+time",
        q(Filter::And(vec![
            bbox(-5.0, -5.0, 5.0, 5.0),
            cmp("t", CmpOp::Ge, base + 2 * hour),
        ])),
    )
    .await;
    check(&r, &m, "tag", q(cmp("kind", CmpOp::Eq, "ship"))).await;
    check(
        &r,
        &m,
        "tag-in+bbox",
        q(Filter::And(vec![
            Filter::Or(vec![
                cmp("kind", CmpOp::Eq, "ship"),
                cmp("kind", CmpOp::Eq, "drone"),
            ]),
            bbox(-10.0, -10.0, 0.0, 0.0),
        ])),
    )
    .await;
    check(
        &r,
        &m,
        "numeric",
        q(Filter::Between {
            property: "speed".into(),
            lower: "10".into(),
            upper: "12.5".into(),
        }),
    )
    .await;
    check(
        &r,
        &m,
        "like+unindexed",
        q(Filter::And(vec![
            Filter::Like {
                property: "name".into(),
                pattern: "unit-1*".into(),
                wildcard: '*',
                single_char: '?',
                escape: '\\',
                match_case: true,
            },
            cmp("heading", CmpOp::Lt, 90),
            cmp("active", CmpOp::Eq, "true"),
        ])),
    )
    .await;
    check(
        &r,
        &m,
        "not",
        q(Filter::Not(Box::new(cmp("kind", CmpOp::Eq, "ship")))),
    )
    .await;
    let mut sorted = q(bbox(-15.0, -8.0, 15.0, 8.0));
    sorted.sort_by = vec![SortBy {
        property: "speed".into(),
        descending: true,
    }];
    sorted.start_index = 10;
    sorted.count = Some(25);
    check(&r, &m, "sort-speed-desc", sorted).await;
    let mut desc = q(cmp("kind", CmpOp::Eq, "plane"));
    desc.sort_by = vec![SortBy {
        property: "t".into(),
        descending: true,
    }];
    check(&r, &m, "time-desc", desc).await;
    for (label, start, count, d) in [
        ("bbox-page-mid", 333u64, 50u64, false),
        ("bbox-page-mid-desc", 290, 40, true),
        ("bbox-page-past", 100_000, 10, false),
    ] {
        let mut pq = q(bbox(-12.0, -9.0, 14.0, 11.0));
        pq.start_index = start;
        pq.count = Some(count);
        pq.sort_by = vec![SortBy {
            property: "t".into(),
            descending: d,
        }];
        check(&r, &m, label, pq).await;
    }
    let mut sp = q(Filter::And(vec![
        bbox(-12.0, -9.0, 14.0, 11.0),
        cmp("kind", CmpOp::Eq, "ship"),
    ]));
    sp.sort_by = vec![SortBy {
        property: "speed".into(),
        descending: false,
    }];
    sp.start_index = 5;
    check(&r, &m, "bbox+tag-sort-speed", sp).await;
    check(
        &r,
        &m,
        "bbox+tag+numeric+time",
        q(Filter::And(vec![
            bbox(-20.0, -15.0, 20.0, 15.0),
            cmp("kind", CmpOp::Eq, "ship"),
            Filter::Between {
                property: "speed".into(),
                lower: "5".into(),
                upper: "30".into(),
            },
            cmp("t", CmpOp::Ge, base + hour + 1234),
        ])),
    )
    .await;
    check(
        &r,
        &m,
        "numeric+tag-in",
        q(Filter::And(vec![
            Filter::Between {
                property: "speed".into(),
                lower: "10".into(),
                upper: "11".into(),
            },
            Filter::Or(vec![
                cmp("kind", CmpOp::Eq, "plane"),
                cmp("kind", CmpOp::Eq, "drone"),
            ]),
        ])),
    )
    .await;
    for (label, f, d, start, count) in [
        (
            "walk-desc-bbox",
            bbox(-25.0, -20.0, 25.0, 20.0),
            true,
            0u64,
            40u64,
        ),
        (
            "walk-asc-bbox-paged",
            bbox(-25.0, -20.0, 25.0, 20.0),
            false,
            30,
            25,
        ),
        (
            "walk-desc-tag-time",
            Filter::And(vec![
                cmp("kind", CmpOp::Eq, "drone"),
                cmp("t", CmpOp::Ge, base + 2 * hour),
            ]),
            true,
            5,
            60,
        ),
        ("walk-desc-all", Filter::Include, true, 0, 300),
    ] {
        let mut wq = q(f);
        wq.sort_by = vec![SortBy {
            property: "speed".into(),
            descending: d,
        }];
        wq.start_index = start;
        wq.count = Some(count);
        check(&r, &m, label, wq).await;
    }
    let mut big = q(Filter::Include);
    big.count = Some(5000);
    big.sort_by = vec![
        SortBy {
            property: "heading".into(),
            descending: false,
        },
        SortBy {
            property: "speed".into(),
            descending: false,
        },
    ];
    check(&r, &m, "big-sort", big).await;
    check(
        &r,
        &m,
        "ids",
        q(Filter::ResourceId(vec![
            "obs.17".into(),
            "42".into(),
            "999999".into(),
        ])),
    )
    .await;
    check(
        &r,
        &m,
        "dwithin",
        q(Filter::Spatial {
            op: SpatialOp::DWithin,
            property: Some("geometry".into()),
            geometry: Geometry::Point(Coord::new(0.0, 0.0)),
            distance: Some(300_000.0),
        }),
    )
    .await;
    check(
        &r,
        &m,
        "intersects-poly",
        q(Filter::Spatial {
            op: SpatialOp::Intersects,
            property: None,
            geometry: Geometry::Polygon(vec![vec![
                Coord::new(0.0, 0.0),
                Coord::new(10.0, 0.0),
                Coord::new(0.0, 8.0),
                Coord::new(0.0, 0.0),
            ]]),
            distance: None,
        }),
    )
    .await;
    let mut proj = q(bbox(-5.0, -5.0, 5.0, 5.0));
    proj.properties = Some(vec!["speed".into(), "kind".into()]);
    check(&r, &m, "projection", proj).await;
    check(
        &r,
        &m,
        "empty",
        q(Filter::And(vec![
            cmp("speed", CmpOp::Gt, 50),
            cmp("speed", CmpOp::Lt, 10),
        ])),
    )
    .await;

    let stats = r.stats(name).await.unwrap();
    assert_eq!(stats.feature_count, 5000);
    assert!(stats.partitions >= 6);
}

trait AndLt {
    fn and_lt(self, v: i64) -> Filter;
}
impl AndLt for Filter {
    fn and_lt(self, v: i64) -> Filter {
        Filter::And(vec![self, cmp("t", CmpOp::Lt, v)])
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn differential_hash_codec() {
    suite(CodecKind::Hash).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn differential_json_codec() {
    suite(CodecKind::Json).await;
}
