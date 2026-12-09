# redis-wfs

A very fast, read-only **OGC Web Feature Service (WFS 1.1.0 and 2.0.0)** that serves
features straight out of **Redis**. It is written in pure, safe Rust
(`unsafe_code = "forbid"` workspace-wide, no C dependencies) on
[poem](https://github.com/poem-web/poem) / poem-openapi.

* **Built for churn.** It is designed for 10M+ records per day being inserted and
  aged off continuously. Indexes are partitioned by time bucket and expire as whole
  keys, so nothing ever scans or rebuilds.
* **Schema is configuration.** Any number of feature types, arbitrary fields
  (string/int/float/bool/datetime), and optional numeric or tag indexes per field.
  Records can be stored as hashes or JSON strings with lon/lat, WKT, WKB or GeoJSON
  geometry. Custom record layouts plug in through the `RecordCodec` trait, and other
  backends through the `FeatureStore` trait.
* **It only reads.** Populating Redis is your ingester's job. The
  [data model](docs/DATA_MODEL.md) is the contract, and `FeatureWriter` is a reference
  implementation.
* **XML, JSON and FlatGeobuf.** GML 3.1.1 (WFS 1.1), GML 3.2 (WFS 2.0), GeoJSON and
  binary [FlatGeobuf](https://flatgeobuf.org), gzip-compressed on request. See
  [BENCHMARKS.md](BENCHMARKS.md#flatgeobuf-vs-geojson) for when FlatGeobuf helps.
* **Planner that avoids reading records.**
  * Z-order spatial index with interior counting and adaptive range refinement.
  * Points are classified from their index score alone.
  * Mixed filters are verified against indexes (`ZMSCORE`/`SMISMEMBER`).
  * Ordering comes from index scores, with a top-k walk for `sortBy`.
  * Records are read only for the page you asked for.
* **Scales out.** Read replicas get queries round-robin, each query reading from one
  server. The HTTP server is stateless and multi-threaded.

Headline numbers on a shared 4-vCPU box with **10M live records**:
21,500 GetFeatureById/s at 1.4 ms p50; 1,000-feature time-window pages at 8.5 ms
(336k features/s under load); exact counts over 300k-feature boxes in 44 ms;
bulk export at 250k features/s. See **[BENCHMARKS.md](BENCHMARKS.md)**.

## Quick start

```bash
docker run -d --name redis -p 6379:6379 redis:7.4-alpine
docker run -d --name wfs -p 8080:8080 --link redis -e REDIS_URL=redis://redis:6379 \
  ghcr.io/myaple/redis-wfs:latest

# load 100k synthetic records using the bundled benchmark tool
docker exec wfs wfs-bench load --records 100000 --redis-url redis://redis:6379

curl 'http://localhost:8080/wfs?service=WFS&request=GetCapabilities'
curl 'http://localhost:8080/wfs?service=WFS&version=2.0.0&request=GetFeature&typeNames=wfs_redis:observations&bbox=-75,40,-73,41,EPSG:4326&count=10&outputFormat=application/json'
```

Interactive API docs (Swagger UI) are at `http://localhost:8080/docs` and the
OpenAPI document at `/openapi.json`. Point QGIS, OpenLayers, GeoServer cascading,
GDAL/OGR (`ogrinfo WFS:http://localhost:8080/wfs`) and other clients at
`http://localhost:8080/wfs`.

## WFS support

| | |
|---|---|
| Versions | 1.1.0, 2.0.0 (2.0.2 accepted), with version negotiation |
| Encodings | KVP (GET and form POST), XML POST |
| Operations | GetCapabilities, DescribeFeatureType (XSD), GetFeature (`results`/`hits`), GetPropertyValue, ListStoredQueries, DescribeStoredQueries, stored query `GetFeatureById` |
| Output | GML 3.1.1, GML 3.2, GeoJSON (`outputFormat=application/json`), FlatGeobuf (`outputFormat=application/flatgeobuf`; streaming profile without a spatial index, paging members in the header metadata) |
| Filters (FES 2.0 / Filter 1.1) | comparison (`PropertyIsEqualTo` … `Between`, `Like`, `Null`, `Nil`), logical (`And`/`Or`/`Not`), spatial (`BBOX`, `Intersects`, `Within`, `Contains`, `Disjoint`, `Equals`, `DWithin`, `Beyond`), temporal (`After`, `Before`, `During`, `TEquals`), `ResourceId`/`FeatureId`/`GmlObjectId` |
| KVP | `BBOX`, `RESOURCEID`/`FEATUREID`, `FILTER`, `SORTBY`, `PROPERTYNAME`, `COUNT`/`MAXFEATURES`, `STARTINDEX` (with `next`/`previous` links), `SRSNAME`, vendor `TIME=start/end` |
| CRS | EPSG:4326 (both axis-order conventions per identifier form), CRS84, EPSG:3857 |
| Errors | OWS 1.1 / 1.0 exception reports with matching HTTP statuses |

The service is read-only, so `Transaction` and `LockFeature` answer
`OperationNotSupported`. It targets the *Simple WFS* and *Basic WFS* conformance
classes; it has not been formally CITE-certified.

## Configuration

See [`config/example.toml`](config/example.toml), which has a 19-field example type.

```toml
[redis]
url = "redis://127.0.0.1:6379"
# replica_urls = ["redis://replica-1:6379"]

[[feature_types]]
name = "observations"
time_field = "observed_at"
geometry = { name = "geom", kind = "Point" }
fields = [
  { name = "observed_at", type = "datetime" },
  { name = "platform_type", type = "string", index = "tag" },
  { name = "speed_kts", type = "float", index = "numeric" },
  { name = "callsign", type = "string", source = "cs" },   # stored as `cs`
]

[feature_types.storage]
key_prefix = "wfs"
bucket_seconds = 3600
retention_seconds = 86400
codec = "json"            # or "hash"
geometry = { encoding = "lonlat", lon_field = "lon", lat_field = "lat" }
```

Environment and CLI overrides: `WFS_CONFIG`/`--config`, `WFS_BIND`/`--bind`,
`REDIS_URL`/`--redis-url`, `REDIS_REPLICA_URLS`/`--redis-replica-urls`,
`WFS_PUBLIC_URL`/`--public-url`, `RUST_LOG`. Run `redis-wfs --check-config` to
validate a configuration.

Other endpoints: `/health` (liveness), `/ready` (Redis reachable),
`/api/feature-types` and `/api/feature-types/{name}/stats` (live counts per type),
and `/metrics` (Prometheus).

## Feeding it data

The full contract is in [docs/DATA_MODEL.md](docs/DATA_MODEL.md). For each record, an
ingester stores the record (`SET` JSON or `HSET`) and adds the record id to a few
per-hour sorted sets and sets (time, Z-order position, and any numeric/tag indexes)
with `EXPIREAT`. That's about 6–10 commands per record in one pipeline. In Rust, use
`wfs_redis::FeatureWriter` directly.

## Use as a library

```rust
use wfs_redis::{RedisLayer, RedisStore, RedisStoreConfig};
use wfs_core::{FeatureStore, Query};

let store = RedisStore::connect(RedisStoreConfig::default(), vec![RedisLayer::new(def, storage)]).await?;
let page = store.query(&Query::new("observations")).await?;
// or serve it over HTTP: wfs_server::app(Arc::new(store), metadata, limits, …)
```

Workspace crates:

| crate | |
|---|---|
| `wfs-core` | feature model, schema, values, geometry, CRS, filter AST + evaluation, `FeatureStore` trait, in-memory reference store |
| `wfs-redis` | Redis key schema, Z-order index, query planner, `RecordCodec`s, `FeatureWriter` |
| `wfs-protocol` | WFS/FES/GML parsing and encoding, capabilities, exceptions; transport-independent |
| `wfs-server` | poem / poem-openapi HTTP service and the `redis-wfs` binary |
| `wfs-bench` | synthetic data loader, HTTP load generator and encoder microbenchmark |

## Building

```bash
cargo build --release          # binaries: target/release/redis-wfs, target/release/wfs-bench
REDIS_URL=redis://127.0.0.1:6379 REQUIRE_REDIS=1 cargo test   # includes Redis-vs-reference differential tests
```

### Offline, self-contained container

The default image (`ghcr.io/myaple/redis-wfs:<tag>`) contains the Rust toolchain, the
complete source tree and **every dependency vendored** (`/src/vendor`). It can rebuild
and test itself with no network at all:

```bash
docker run --rm --network none ghcr.io/myaple/redis-wfs:latest rebuild
```

Every build in CI proves this. The Dockerfile compiles with `RUN --network=none`, and
the workflow then runs the offline rebuild above. To work on the code inside the
container:

```bash
docker run -it --network none --entrypoint bash ghcr.io/myaple/redis-wfs:latest
cd /src && cargo build --release --offline
```

A minimal runtime image (binary only, Debian slim, non-root) is published as
`ghcr.io/myaple/redis-wfs:<tag>-slim`.

To build the image yourself behind a TLS-intercepting proxy:

```bash
docker build --build-arg HTTPS_PROXY=$HTTPS_PROXY --secret id=cacert,src=/path/to/ca.crt -t redis-wfs .
```

## License

MIT
