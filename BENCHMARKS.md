# Benchmarks

All numbers are from one **4-vCPU** VM (Intel Xeon @ 2.10 GHz, 15 GB RAM).
**Everything shares those 4 cores**: Redis 7.4 (Docker, host network), the
`redis-wfs` server and the load generator. In production, Redis and the server would
each get their own cores, so treat these figures as a floor.

* Dataset: synthetic position reports from `wfs-bench load`. Each record has 19
  attributes (strings, ints, floats, booleans, two timestamps) plus a point. Points
  cluster around 30 world-city hotspots (Gaussian, σ ≈ 1°). Timestamps spread over the
  last 23.5 h, with 24 h retention and hourly buckets. Secondary indexes:
  `platform_type` (tag), `country` (tag) and `speed_kts` (numeric). JSON codec.
* The hotspots make bbox queries **dense**. At 10M records, a 1°×1° box at a hotspot
  matches ~45,000 features, a 3°×3° box ~210,000, and a 10°×10° box several hundred
  thousand. Every `numberMatched` is exact.
* Load generator: `wfs-bench http` (hyper, keep-alive). Each scenario randomizes its
  parameters per request (hotspot, box position, speed range, id). Latencies are per
  HTTP request, including response encoding and transfer.
* Results are produced by `scripts/bench.sh` and `wfs-bench http`. Rerun them on
  your own hardware.

## 10 million records (one day at the target rate)

```
loaded 10000000 records into 'observations' in 463.0s (21600 records/s, 19 fields/record)
redis used_memory: 8.74 GiB (939 bytes/record incl. indexes)
```

10M/day is ~116 inserts/s on average. The reference loader sustains ~21–38k
records/s from 8 connections (while sharing the CPU), so ingest headroom is about 200×.

### Throughput: 32 concurrent clients

| scenario | what | req/s | p50 ms | p99 ms | features/s |
|---|---|---:|---:|---:|---:|
| `by_id` | GetFeatureById stored query | **21,549** | 1.4 | 2.7 | 21,442 |
| `caps` | GetCapabilities 2.0.0 | **66,385** | 0.4 | 1.3 | – |
| `recent15m_json_1k` | `TIME` = last 15 min, newest first, 1,000 features | **336** | 94 | 157 | **336,200** |
| `numeric_range` | FES `PropertyIsBetween` on `speed_kts`, 100 features | **263** | 121 | 154 | 26,286 |
| `sort_speed_bbox3` | 3° box, `sortBy=speed_kts DESC`, top 100 of ~210k | **33** | 963 | 1,668 | 3,330 |
| `bbox1_json_1k` | 1° box (~45k matches), GeoJSON, 1,000 features | **19** | 1,793 | 2,588 | 19,160 |
| `bbox1_gml32_1k` | same, GML 3.2 (WFS 2.0) | 19 | 1,803 | 2,859 | 18,963 |
| `bbox1_gml311_1k` | same, GML 3.1.1 (WFS 1.1) | 19 | 1,793 | 3,612 | 18,660 |
| `post_bbox_time_tag` | XML POST: 4° box AND last 2 h AND `platform_type = vessel` | 19 | 1,701 | 3,453 | 9,600 |
| `hits_bbox10` | `resultType=hits`, 10° box, exact count | 19 | 1,632 | 4,119 | – |
| `bbox20_json_10k` | 20° box (~516k matches), 10,000 features | 9 | 4,235 | 12,058 | 85,820 |

### Latency: one client, unloaded

| scenario | p50 ms | p90 ms | p99 ms |
|---|---:|---:|---:|
| `by_id` | **0.13** | 0.17 | 0.34 |
| `caps` | 0.07 | 0.09 | 0.15 |
| `numeric_range` (100 of ~18k matches) | **6.9** | 8.0 | 9.4 |
| `recent15m_json_1k` (1,000 features) | **8.5** | 10.7 | 13.4 |
| `hits_bbox10` (exact count over ~300k matches) | 44 | 144 | 187 |
| `sort_speed_bbox3` (top 100 of ~210k) | 46 | 49 | 52 |
| `bbox1_json_1k` (1,000 of ~45k, exact `numberMatched`) | 76 | 93 | 103 |
| `post_bbox_time_tag` (500 features) | 78 | 86 | 93 |
| `bbox20_json_10k` (10,000 of ~516k) | 189 | 335 | 458 |
| `global_json_100k` (100,000 features, 54 MB of GeoJSON) | 671 | 885 | 885 |

### Bulk export

`global_json_100k` with 4 clients: **250,000 features/s (136 MB/s of GeoJSON)**.

## Scaling out with read replicas (1M records)

The same scenarios with the primary only, then with two replicas added
(`replica_urls`). All three Redis servers, the WFS server and the load generator still
share the same 4 cores.

| scenario | primary only (req/s) | + 2 replicas (req/s) | speed-up |
|---|---:|---:|---:|
| `bbox1_json_1k` | 71 | 142 | 2.0× |
| `hits_bbox10` | 130 | 370 | 2.8× |
| `post_bbox_time_tag` | 194 | 455 | 2.3× |
| `sort_speed_bbox3` | 46 | 121 | 2.6× |
| `numeric_range` | 1,053 | 1,544 | 1.5× (CPU-bound host) |
| `recent15m_json_1k` | 331 | 376 | – (bounded by HTTP encoding on the shared host) |
| `by_id` | 21,138 | 20,606 | – (bounded by the HTTP stack on the shared host) |

## Where the time goes

For the dense bbox and filter scenarios, Redis CPU is the limit: a single Redis
instance executes commands on one core. Measured per query at 10M records (Redis
`INFO commandstats`):

* `bbox1_json_1k` costs ≈ 45 ms of Redis CPU. About 1.5 ms is `ZCOUNT` planning, 3 ms is the
  1,000 `GET`s for the page, and the rest is listing and checking the boundary
  ranges of the box in every hourly bucket, which is what makes `numberMatched`
  exact. Smaller or sparser boxes cost proportionally less.
* One bucket always straddles the retention cutoff. Its candidates have to be
  time-checked one by one, which is a fixed cost on top of the above (≈ 20 ms for a
  10° box at a hotspot).
* Responses are encoded on the server's worker threads, so GML and GeoJSON cost
  the same at the Redis level.

The levers, in order of impact:

1. **Read replicas**: close to linear, see above.
2. **JSON codec**: serving a record with `GET` costs Redis ~7× less CPU than
   `HMGET` of 20 hash fields. At 1M records, the JSON codec served 1° boxes
   ~1.4× faster than the hash codec.
3. **Dedicated cores**: the server spends ~1 core per ~100k features/s on
   decoding and encoding. Here it competes with Redis and the load generator.
4. Narrower queries: clients that send a time window touch only the matching buckets.

## FlatGeobuf vs GeoJSON

`outputFormat=application/flatgeobuf` returns a FlatGeobuf file: header with
schema, CRS, envelope and WFS paging metadata, then one feature per record, with
no spatial index. The encoder writes FlatBuffers directly into the response
buffer and uses no temp files. GDAL's FlatGeobuf driver and the reference
`flatgeobuf` crate read the output with the same features, field types, CRS and
bounds as the GeoJSON response. The bench decodes one response per worker in
full to keep checking this.

### Encoder alone (`wfs-bench encode`, 19 fields, one core, no Redis/HTTP)

| features | format | encode ms | ns/feature | body MB | bytes/feature | gzip ms | gzip bytes/feature |
|---:|---|---:|---:|---:|---:|---:|---:|
| 10k | GML 3.2 | 11.3 | 1129 | 9.29 | 929 | 27.8 | 131 |
| 10k | GeoJSON | 15.7 | 1565 | 5.41 | 541 | 26.2 | 112 |
| 10k | **FlatGeobuf** | **4.2** | **419** | **3.33** | **333** | 26.5 | 123 |
| 100k | GML 3.2 | 153.8 | 1538 | 93.17 | 932 | 299.4 | 131 |
| 100k | GeoJSON | 138.1 | 1381 | 54.23 | 542 | 240.1 | 112 |
| 100k | **FlatGeobuf** | **56.6** | **566** | **33.43** | **334** | 272.7 | 124 |

### End to end at 10M records (same scenarios, only `outputFormat` differs)

| scenario | GeoJSON | FlatGeobuf |
|---|---:|---:|
| 1° box, 1k features, c=1, p50 / p99 | 69.4 / 113.0 ms | 67.1 / 85.3 ms |
| last 15 min, 1k features, c=1, p50 / p99 | 9.2 / 15.7 ms | 9.7 / 13.5 ms |
| 20° box, 10k features, c=1, p50 / p99 | 165 / 790 ms | 147 / 687 ms |
| last 15 min, 1k features, c=32 | 323 req/s, 176 MB/s | 320 req/s, 108 MB/s |
| 20° box, 10k features, c=32 | 114k features/s, 62 MB/s | 113k features/s, 38 MB/s |
| bulk 100k pages, c=4 | 220k features/s, 120 MB/s | 240k features/s, 81 MB/s |
| last 15 min, 1k, c=32, gzip | 273 req/s, 31 MB/s | 276 req/s, 35 MB/s |

### Verdict

* **Encoding is 2.5 to 3.7× cheaper.** FlatGeobuf writes doubles and integers as
  bytes. It skips float-to-text formatting, string escaping and key names.
* **Uncompressed bodies are 38% smaller than GeoJSON (64% smaller than GML).**
  This is where FlatGeobuf helps most: on fast internal links without gzip, the
  same features use ~40% less bandwidth. Clients also parse less. FlatGeobuf
  needs no JSON parse and can stream features as they arrive.
* **Request throughput barely moves.** At 10M records, fetching and decoding
  records from Redis takes 85 to 95% of a request. Saving ~11 ms of encoding
  per 10k features shows up only at the tail (p99 −15 to −20%) and in bulk
  export (+9%).
* **With gzip, GeoJSON wins on size.** Repeated JSON keys compress very well.
  Gzipped GeoJSON is ~10% smaller than gzipped FlatGeobuf, and gzip costs more
  CPU than either encoder.

**Recommendation:** use FlatGeobuf for machine clients on internal networks
(GDAL/QGIS, analytics pipelines, bulk export), with gzip off. Keep GeoJSON, with
gzip on, for browsers and WAN clients. Both formats stay available, and
GeoJSON/GML remain the WFS-standard defaults.

## Planner optimizations measured along the way

These are single-request Redis CPU or throughput numbers on the same machine,
before → after:

| change | effect |
|---|---|
| Classify points by Morton score instead of fetching their geometry | 1° box: per-record `HMGET`s for boundary candidates dropped to ~0 |
| Order by index scores (`ZMSCORE`); count interior ranges with `ZCOUNT`; list only the buckets on the requested page | (part of the end-to-end row below) |
| Merge cost that keeps interior ranges intact | interior coverage of a 10° box at 32 ranges: 0% → 59% |
| Adaptive range refinement for dense boxes | 10° hits at 10M: 15 → 39 req/s |
| Planner cost model (GET ≈ 10× an index member) | 20° box, 10k features: 1.14 s → 0.23 s |
| Index-only verification (`SMISMEMBER`/`ZMSCORE`) of mixed filters | bbox+time+tag POST at 10M: 26k `GET`s → 500; 9 → 20 req/s |
| Defer exact numeric/tag drivers to page buckets | `numeric_range` at 10M: 53 → 350 req/s |
| Top-k walk of the numeric index for `sortBy` | `sort_speed_bbox3` at 10M: 674 ms → 46 ms; 3 → 33 req/s |
| **End to end at 1M**, first working planner (hash codec) → final (JSON codec) | 1° box: 26 → 71 req/s; 10° hits: 11 → 130 req/s; sort by speed: 12 → 46 req/s |

## Reproduce

```bash
# Redis 7.4 with ~11 GB free for 10M records
docker run -d --name redis --network host redis:7.4-alpine redis-server --save "" --appendonly no

scripts/bench.sh 10000000 json 10 32          # load + full suite (FLUSHES the database)
target/release/wfs-bench http -c 1 --duration 5 --max-id 10000000   # latency
target/release/wfs-bench http -c 4 --duration 20 --scenarios global_json_100k
target/release/wfs-bench http -c 1 --duration 10 --max-id 10000000 \
  --scenarios bbox1_json_1k,bbox1_fgb_1k,bbox20_json_10k,bbox20_fgb_10k
target/release/wfs-bench encode -c config/example.toml -f 100000   # encoders only
```
