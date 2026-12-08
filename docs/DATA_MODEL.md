# Redis data model

redis-wfs **only reads** Redis. Something else (your ingester) writes records and
index entries; this document is the contract between the two. The reference
implementation of the contract is `wfs_redis::FeatureWriter`
(`crates/wfs-redis/src/writer.rs`), which the benchmark loader uses. Use it from Rust,
or port the ~100 lines to the ingester's language.

## Design goals

* **10M+ records/day, constant churn.** Records are inserted continuously and age off
  after a retention window. Nothing may require a scan or a rebuild.
* **Arbitrary schemas.** The schema (fields, types, which fields are indexed, how
  geometry is stored, how records are encoded) is configuration, not code. Custom
  record layouts plug in through the `RecordCodec` trait.
* **Every query is answered from sorted sets and sets.** No Redis modules
  (RediSearch, RedisJSON). Plain Redis 6.2+ is enough (`ZMSCORE`); 7.x is
  recommended.

## Keys

`{p}` is `storage.key_prefix`, `{type}` the feature type name and `{b}` a **time
bucket id**: `floor(t_ms / (bucket_seconds * 1000))`, where `t_ms` is the record's
time field in epoch milliseconds.

| key | type | member → score | purpose |
|---|---|---|---|
| `{p}:{type}:f:{id}` | hash or string | the record | attributes and geometry (see *Record encoding*) |
| `{p}:{type}:buckets` | zset | `{b}` → `{b}` | registry of live buckets |
| `{p}:{type}:{b}:t` | zset | `{id}` → `t_ms` | time index (always present) |
| `{p}:{type}:{b}:g` | zset | `{id}` → Morton code | spatial index (always present) |
| `{p}:{type}:{b}:n:{field}` | zset | `{id}` → numeric value | numeric index (fields with `index = "numeric"`) |
| `{p}:{type}:{b}:s:{field}:{value}` | set | `{id}` | tag index (fields with `index = "tag"`) |

`{field}` is the field's public `name`. Tag `{value}` is the value's text form:
strings verbatim (case-sensitive), integers in decimal, booleans `true`/`false`.
Numeric index scores are the value as a double; datetime fields use epoch
milliseconds.

### Why time buckets

All indexes are partitioned by time bucket. That gives three things:

1. **Aging off is free.** Every bucket key gets `EXPIREAT` at
   `bucket_end + retention + 300 s`, so a whole hour of index entries disappears in one
   key expiry. Redis never runs `ZREM` for expired records, and nothing scans.
2. **Time filters prune.** A query with a time range only touches the buckets that
   overlap it. Inside a bucket, the time index gives exact time ranges.
3. **Indexes stay small.** Each zset holds one bucket's records (≈420k per bucket at
   10M/day with hourly buckets), so `O(log n)` stays cheap and replies stay small.

Records themselves get `EXPIREAT t + retention`. Between a record's expiry and its
bucket's expiry, index entries can point at missing records. The server treats a
missing record as "not there", and the retention window is also enforced at query
time (`time >= now - retention`), so results never include aged-off data.

### Spatial index: 52-bit Z-order codes

Each feature is indexed at one representative point: the point itself, or the centre
of the geometry's envelope for lines and polygons. Longitude and latitude are each
quantized to 26 bits (≈0.6 m at the equator) and bit-interleaved, longitude in the
even bits:

```text
x = floor((lon + 180) / 360 * 2^26)   clamped to [0, 2^26 - 1]
y = floor((lat +  90) / 180 * 2^26)   clamped to [0, 2^26 - 1]
code = interleave(x, y)               # bit 2i = x_i, bit 2i+1 = y_i
```

The code fits exactly in a double, so it is used directly as the zset score. A
bounding box decomposes into a few (≤ `max_spatial_ranges`, default 32) contiguous
score ranges. Ranges strictly inside the box are *interior*: every member matches,
so they can be counted with `ZCOUNT` without being listed. For point layers, members
of edge ranges are classified from the score alone: a quantized cell inside, outside
or on the box boundary. Only boundary cells (a ring about 0.6 m wide) ever need the
record's real coordinates.

For non-point layers, set `max_feature_extent_deg` to the largest half-extent of a
feature in degrees. The box is buffered by that amount and candidates are checked
against their real geometry.

## Record encoding

Pick per feature type with `storage.codec`:

* **`json`**: `SET {p}:{type}:f:{id} '{"observed_at":1733650000000,"speed_kts":12.5,…}'`.
  Fetched with `GET`. This is the **fastest to serve**: one `GET` costs Redis about
  7× less CPU than an `HMGET` of 20 fields.
* **`hash`**: `HSET {p}:{type}:f:{id} observed_at 1733650000000 speed_kts 12.5 …`.
  Fetched with `HMGET` of only the fields a query needs (projection), and readable
  with `redis-cli`.

Attribute names in the record are each field's `source` (defaults to `name`). This
lets the public schema rename or hide fields without touching the data. Values are
parsed by the field's `type`:

| type | accepted encodings |
|---|---|
| `string` | any text |
| `int`, `float` | decimal text or JSON numbers |
| `bool` | `true`/`false`/`1`/`0` |
| `datetime` | epoch milliseconds (preferred), epoch seconds, or RFC 3339 text |

Missing attributes are null. Unknown attributes are ignored, so the ingester may
store more than is served.

Geometry (`storage.geometry`):

| encoding | stored as |
|---|---|
| `{ encoding = "lonlat", lon_field = "lon", lat_field = "lat" }` | two numeric attributes (points) |
| `{ encoding = "wkt", field = "wkt" }` | WKT text |
| `{ encoding = "wkb", field = "wkb" }` | WKB, hex text (hash) or hex string (JSON) |
| `{ encoding = "geojson", field = "geometry" }` | GeoJSON geometry (text in a hash, object in JSON) |

Coordinates are WGS84 longitude/latitude.

### Custom layouts

If the records already in Redis fit neither codec (protobuf, MessagePack, a
different hash layout, …), implement `wfs_redis::RecordCodec`. It has three
methods: plan which attributes to fetch, build the fetch command for a key, and
decode the reply into a `Feature`. Then register it with `RedisLayer::with_codec`.
The planner, indexes and protocol layers are unchanged.

## What an ingester writes per record

Use one `MULTI`/pipeline per batch. Example for a record `id` with time `t`
(ms), bucket `b`, retention `R` seconds and bucket width `W` seconds:

```text
SET     {p}:{type}:f:{id} <json>                 # or HSET … field value …
EXPIREAT {p}:{type}:f:{id} (t/1000 + R)
ZADD    {p}:{type}:{b}:t  t       id
ZADD    {p}:{type}:{b}:g  morton  id
ZADD    {p}:{type}:{b}:n:speed_kts 12.5 id      # per numeric-indexed, non-null field
SADD    {p}:{type}:{b}:s:country:US id          # per tag-indexed, non-null field
ZADD    {p}:{type}:buckets b b                  # once per bucket
EXPIREAT <each bucket key> ((b+1)*W + R + 300)  # once per key and bucket
```

Periodically remove dead bucket ids from the registry:
`ZREMRANGEBYSCORE {p}:{type}:buckets -inf (floor((now - R) / W)`.

Updating a record in place is allowed as long as its time stays in the same bucket.
To move a record between buckets, `ZREM`/`SREM` its old index entries.

## Query planning

1. The filter (KVP `BBOX`/`RESOURCEID`/`TIME`, FES 1.1/2.0 XML) compiles to an AST.
   Its top-level `AND` is mined for **index hints**: time range, bounding box, numeric
   ranges, tag `IN` lists and ids.
2. **Ids** go straight to pipelined record fetches.
3. Otherwise the planner lists the buckets overlapping the time range. In one
   pipelined round trip it asks every usable index for its cardinality in every bucket
   (`ZCOUNT`/`SCARD`, one `ZCOUNT` per Z-order range). For dense boxes, the range
   decomposition is **refined adaptively**: when listing the edge ranges would cost
   more than counting finer ranges, the box is re-decomposed (up to
   `max_refined_ranges`) and counted again.
4. Each bucket is driven by its most selective index. A candidate becomes a *known*
   match without its record being read when:
   * the driver alone expresses the whole filter (e.g. an interior Z-order range for a
     plain BBOX query), or
   * every remaining condition can be checked against an index. Time and numeric
     conditions use `ZMSCORE`, tag conditions use `SMISMEMBER`, and the bounding box
     uses the candidate's Morton score.

   Records are read only for candidates that no index can decide: boundary cells of
   the box, non-point geometries, or residual predicates such as `LIKE`.
5. Execution strategies:
   * **time-ordered streaming** (pure time windows): `ZRANGEBYSCORE … LIMIT` walks
     buckets in time order. Pages are addressed exactly, at `O(page)` cost.
   * **index-ordered gather** (time order, the default): counts per bucket come from
     the indexes. Members are listed and ordered (`ZMSCORE` on the time index) only for
     the buckets that overlap the requested page. Then only the page is fetched.
   * **top-k walk** (`sortBy` a numeric-indexed field): every bucket's index of the
     sort field is read in sort order, a growing chunk at a time, verifying the other
     conditions against the indexes. The walk stops as soon as no bucket can beat the
     current k-th result. `numberMatched` is reported as `unknown` for these
     responses; `resultType=hits` gives the exact count.
   * **generic**: sorting on unindexed fields fetches only the filter and sort
     attributes for candidates, then the full projection for the page.
6. Residual predicates (`LIKE`, `NOT`, `OR` across fields, spatial operators other
   than BBOX, …) are evaluated in Rust on fetched records.

One bucket always straddles the retention cutoff. It is the only one whose
candidates need a per-record time check (one `ZMSCORE` per candidate).

`max_candidates` (default 20M) bounds the work of one query. A query whose best index
still yields more candidates is rejected with an OWS exception that tells the client to
narrow it.

## Memory sizing

Measured with the example schema (19 attributes, three secondary indexes) on Redis 7.4:

| codec | bytes/record, all indexes included |
|---|---|
| hash | ≈ 870–990 |
| json | ≈ 930 |

As a rule of thumb, the record payload costs ~70 bytes plus roughly 1.2× its encoded
size. Each index entry costs ≈ 90–110 bytes (time and spatial are always present).
For 10M live records, plan **~10 GB plus ~25% headroom** for fragmentation and the
up-to-one-bucket overlap before bucket keys expire.

## Tuning

| setting | default | effect |
|---|---|---|
| `bucket_seconds` | 3600 | time partition width; finer means more precise pruning and ageing, coarser means fewer keys |
| `max_spatial_ranges` | 32 | initial Z-order ranges per bbox and bucket; 32 measured best for 1°–10° boxes |
| `max_refined_ranges` | 1024 | ceiling for the adaptive refinement of dense boxes |
| `pool_size` | 8 | multiplexed connections per Redis server |
| `fetch_batch` | 1000 | records per pipelined fetch (batches run in parallel across connections) |
| `replica_urls` | none | read replicas; each query reads from one server, queries round-robin |

Redis executes commands on one core, so one Redis instance caps throughput.
**Read replicas scale reads almost linearly** (see BENCHMARKS.md). The server itself
is stateless and multi-threaded, so run as many instances as you like behind a load
balancer.
