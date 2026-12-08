//! The Redis [`FeatureStore`] and its query planner.
//!
//! ## Planning
//!
//! 1. The filter is compiled and its top-level conjunction is mined for
//!    [`IndexHints`](wfs_core::filter::IndexHints): a time range, a bounding box,
//!    numeric ranges, equality lists and explicit ids.
//! 2. Explicit ids short-circuit everything (direct record fetch).
//! 3. Otherwise the live time buckets overlapping the time range are listed, and for
//!    each bucket every applicable index ("driver") is asked for its cardinality with
//!    `ZCOUNT`/`SCARD` in a single pipelined round trip.
//! 4. Each bucket is scanned with its most selective driver. If a driver alone
//!    expresses the whole filter for a bucket, its candidates are *known* matches and
//!    are counted without being fetched.
//! 5. Two execution strategies:
//!    * **ordered streaming** — when results are ordered by time (the default order)
//!      and the time index is selective enough, buckets are walked in time order with
//!      `ZRANGEBYSCORE … LIMIT`, records are fetched in pipelined batches and the scan
//!      stops as soon as the page is full;
//!    * **gather** — candidate ids from the best drivers are collected, a first fetch
//!      pulls only the attributes needed to filter and sort, and a second fetch pulls
//!      the full projection for the requested page only.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use redis::{Pipeline, Value as RV};
use wfs_core::filter::{Bound, IndexHints};
use wfs_core::query::{PreparedQuery, SortKey, natural_id_cmp};
use wfs_core::time::now_millis;
use wfs_core::{
    CmpOp, Feature, FeatureStore, FeatureTypeDef, FieldType, Filter, GeometryKind, IndexKind,
    Query, QueryResult, StoreError, TypeStats,
};

use crate::codec::{FetchPlan, HashCodec, JsonCodec, RecordCodec};
use crate::config::{CodecKind, RedisStoreConfig, RedisTypeConfig};
use crate::keys::KeySchema;
use crate::morton::{self, CodeRange};
use crate::pool::RedisPool;

/// One served feature type: schema, storage config and codec.
pub struct RedisLayer {
    pub def: Arc<FeatureTypeDef>,
    pub cfg: RedisTypeConfig,
    pub keys: KeySchema,
    pub codec: Arc<dyn RecordCodec>,
    record_prefix: Vec<u8>,
}

impl RedisLayer {
    /// Layer with the built-in codec selected by `cfg.codec`.
    pub fn new(def: FeatureTypeDef, cfg: RedisTypeConfig) -> Self {
        let def = Arc::new(def);
        let codec: Arc<dyn RecordCodec> = match cfg.codec {
            CodecKind::Hash => Arc::new(HashCodec::new(def.clone(), cfg.geometry.clone())),
            CodecKind::Json => Arc::new(JsonCodec::new(def.clone(), cfg.geometry.clone())),
        };
        Self::with_codec(def, cfg, codec)
    }

    /// Layer with a custom [`RecordCodec`].
    pub fn with_codec(
        def: Arc<FeatureTypeDef>,
        cfg: RedisTypeConfig,
        codec: Arc<dyn RecordCodec>,
    ) -> Self {
        let keys = KeySchema::new(&cfg.key_prefix, &def.name, cfg.bucket_seconds);
        let record_prefix = keys.record_prefix().into_bytes();
        RedisLayer {
            def,
            cfg,
            keys,
            codec,
            record_prefix,
        }
    }

    fn record_key(&self, id: &str) -> Vec<u8> {
        let mut k = Vec::with_capacity(self.record_prefix.len() + id.len());
        k.extend_from_slice(&self.record_prefix);
        k.extend_from_slice(id.as_bytes());
        k
    }
}

/// Redis-backed feature store.
pub struct RedisStore {
    pool: Arc<RedisPool>,
    cfg: RedisStoreConfig,
    layers: Vec<Arc<RedisLayer>>,
    by_name: HashMap<String, Arc<RedisLayer>>,
}

impl RedisStore {
    /// Connect to Redis and serve `layers`.
    pub async fn connect(
        cfg: RedisStoreConfig,
        layers: Vec<RedisLayer>,
    ) -> Result<Self, StoreError> {
        let mut urls = vec![cfg.url.clone()];
        urls.extend(cfg.replica_urls.iter().cloned());
        let pool = Arc::new(
            RedisPool::connect_many(&urls, cfg.pool_size, std::time::Duration::from_secs(30))
                .await?,
        );
        Ok(Self::with_pool(pool, cfg, layers))
    }

    pub fn with_pool(pool: Arc<RedisPool>, cfg: RedisStoreConfig, layers: Vec<RedisLayer>) -> Self {
        let layers: Vec<Arc<RedisLayer>> = layers.into_iter().map(Arc::new).collect();
        let by_name = layers
            .iter()
            .map(|l| (l.def.name.clone(), l.clone()))
            .collect();
        RedisStore {
            pool,
            cfg,
            layers,
            by_name,
        }
    }

    pub fn pool(&self) -> &Arc<RedisPool> {
        &self.pool
    }

    fn layer(&self, name: &str) -> Result<&Arc<RedisLayer>, StoreError> {
        self.by_name
            .get(name)
            .ok_or_else(|| StoreError::UnknownType(name.to_string()))
    }
}

fn backend(e: redis::RedisError) -> StoreError {
    StoreError::Backend(e.to_string())
}

fn as_i64(v: &RV) -> i64 {
    match v {
        RV::Int(i) => *i,
        RV::BulkString(b) => std::str::from_utf8(b)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
        _ => 0,
    }
}

fn as_ids(v: RV) -> Vec<Box<str>> {
    match v {
        RV::Array(items) | RV::Set(items) => items
            .into_iter()
            .filter_map(|i| match i {
                RV::BulkString(b) => Some(match String::from_utf8(b) {
                    Ok(s) => s.into_boxed_str(),
                    Err(e) => String::from_utf8_lossy(e.as_bytes()).into(),
                }),
                RV::SimpleString(s) => Some(s.into_boxed_str()),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

fn lo_arg(b: Option<Bound>) -> String {
    match b {
        None => "-inf".into(),
        Some(b) if b.inclusive => fmt_score(b.value),
        Some(b) => format!("({}", fmt_score(b.value)),
    }
}

fn hi_arg(b: Option<Bound>) -> String {
    match b {
        None => "+inf".into(),
        Some(b) if b.inclusive => fmt_score(b.value),
        Some(b) => format!("({}", fmt_score(b.value)),
    }
}

fn fmt_score(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 9.0e15 {
        itoa::Buffer::new().format(v as i64).to_string()
    } else {
        ryu::Buffer::new().format(v).to_string()
    }
}

/// Fetch and decode one pipelined batch of records.
async fn fetch_chunk(
    layer: Arc<RedisLayer>,
    plan: Arc<FetchPlan>,
    mut conn: redis::aio::ConnectionManager,
    chunk: Vec<Box<str>>,
) -> Result<Vec<Feature>, StoreError> {
    let mut pipe = Pipeline::with_capacity(chunk.len());
    for id in &chunk {
        pipe.add_command(layer.codec.command(&layer.record_key(id), &plan));
    }
    let replies: Vec<RV> = pipe.query_async(&mut conn).await.map_err(backend)?;
    let mut out = Vec::with_capacity(chunk.len());
    for (id, reply) in chunk.iter().zip(replies) {
        if let Some(f) = layer.codec.decode(id, reply, &plan)? {
            out.push(f);
        }
    }
    Ok(out)
}

/// An index that can enumerate candidates for a bucket.
#[derive(Debug, Clone)]
enum Driver {
    Time,
    Spatial,
    Numeric { field: usize },
    Tag { field: usize, values: Vec<String> },
}

/// Per-bucket planning state.
struct BucketPlan {
    id: i64,
    /// Bucket lies entirely within the time window (time constraint implied).
    time_covered: bool,
    estimates: Vec<i64>,
    /// Spatial per-range counts (when a bbox is present).
    range_counts: Vec<i64>,
    best: usize,
}

/// Index members of a bucket that are all known matches, listed only if the
/// requested page needs that bucket.
enum Deferred {
    /// An interior spatial range.
    Geo(CodeRange),
    /// The range of an exact numeric driver.
    Numeric(usize),
    /// The value sets of an exact tag driver.
    Tag(usize, Vec<String>),
}

/// Output of the candidate gather.
struct Gathered {
    cands: Vec<Candidate>,
    /// Known matches counted from index cardinalities without listing them.
    counted: u64,
    /// Index ranges of time-covered buckets whose members are all known matches,
    /// listed only when the page needs them: (bucket, source, count).
    deferred: Vec<(usize, Deferred, u64)>,
}

struct Candidate {
    id: Box<str>,
    /// Index into the bucket plans.
    bucket: usize,
    /// Known to satisfy the whole filter.
    known: bool,
    /// The driving sorted-set score (not for the spatial index).
    score: Option<f64>,
    /// Known to match once its timestamp is checked against the time window.
    tcheck: bool,
    /// The bounding box condition cannot be decided from the indexes (boundary cell
    /// or non-point geometry): the record must be read.
    bbox_open: bool,
}

enum PointClass {
    Inside,
    Outside,
    Edge,
}

/// The query box in quantized Morton cell coordinates, for classifying point
/// features from their geo-index score alone.
struct PointBox {
    x: (u64, u64),
    y: (u64, u64),
}

impl PointBox {
    fn classify(&self, code: u64) -> PointClass {
        let (x, y) = morton::deinterleave(code);
        if x < self.x.0 || x > self.x.1 || y < self.y.0 || y > self.y.1 {
            PointClass::Outside
        } else if x > self.x.0 && x < self.x.1 && y > self.y.0 && y < self.y.1 {
            // Cell strictly inside the quantized box: the point is inside the real box.
            PointClass::Inside
        } else {
            PointClass::Edge
        }
    }
}

/// Members of a sorted-set or set reply, with scores when the reply has them
/// (`WITHSCORES` in RESP2 flat form or RESP3 pair form).
fn as_members(v: RV, with_scores: bool) -> Vec<(Box<str>, Option<f64>)> {
    fn text(v: RV) -> Option<Box<str>> {
        match v {
            RV::BulkString(b) => Some(match String::from_utf8(b) {
                Ok(s) => s.into_boxed_str(),
                Err(e) => String::from_utf8_lossy(e.as_bytes()).into(),
            }),
            RV::SimpleString(s) => Some(s.into_boxed_str()),
            _ => None,
        }
    }
    match v {
        RV::Set(items) => items
            .into_iter()
            .filter_map(text)
            .map(|m| (m, None))
            .collect(),
        RV::Array(items) if !with_scores => items
            .into_iter()
            .filter_map(text)
            .map(|m| (m, None))
            .collect(),
        RV::Array(items) => {
            if matches!(items.first(), Some(RV::Array(_))) {
                items
                    .into_iter()
                    .filter_map(|p| match p {
                        RV::Array(mut pair) if pair.len() == 2 => {
                            let sc = score_of(&pair[1]);
                            text(pair.swap_remove(0)).map(|m| (m, sc))
                        }
                        _ => None,
                    })
                    .collect()
            } else {
                let mut out = Vec::with_capacity(items.len() / 2);
                let mut it = items.into_iter();
                while let (Some(m), Some(sc)) = (it.next(), it.next()) {
                    if let Some(m) = text(m) {
                        out.push((m, score_of(&sc)));
                    }
                }
                out
            }
        }
        _ => vec![],
    }
}

fn score_of(v: &RV) -> Option<f64> {
    match v {
        RV::Double(d) => Some(*d),
        RV::Int(i) => Some(*i as f64),
        RV::BulkString(b) => std::str::from_utf8(b).ok().and_then(|s| s.parse().ok()),
        RV::SimpleString(s) => s.parse().ok(),
        _ => None,
    }
}

/// Where the values of the (single) sort key can be read from without fetching records.
#[derive(Clone, Copy, PartialEq)]
enum SortIndex {
    Time,
    Numeric(usize),
}

struct Ctx<'a> {
    store: &'a RedisStore,
    layer: &'a Arc<RedisLayer>,
    p: PreparedQuery,
    time_field: Option<usize>,
    /// The Redis server (primary or replica) this query reads from.
    server: usize,
}

impl Ctx<'_> {
    fn conn(&self) -> redis::aio::ConnectionManager {
        self.store.pool.get_on(self.server)
    }

    fn time_bounds(&self) -> (Option<Bound>, Option<Bound>) {
        match self.time_field.and_then(|t| self.p.hints.range_for(t)) {
            Some(r) => (r.lo, r.hi),
            None => (None, None),
        }
    }

    /// Fetch records in pipelined batches, concurrently across pool connections,
    /// preserving the order of `ids`.
    async fn fetch(
        &self,
        ids: Vec<Box<str>>,
        fields: &[usize],
        geometry: bool,
    ) -> Result<Vec<Feature>, StoreError> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let plan = Arc::new(self.layer.codec.plan(fields, geometry));
        let batch = self.store.cfg.fetch_batch.max(1);
        let concurrency = (self.store.pool.size() * 2).max(2);
        let mut chunks: Vec<Vec<Box<str>>> = Vec::with_capacity(ids.len() / batch + 1);
        let mut it = ids.into_iter().peekable();
        while it.peek().is_some() {
            chunks.push(it.by_ref().take(batch).collect());
        }
        let mut all = Vec::new();
        if chunks.len() == 1 {
            let chunk = chunks.pop().unwrap_or_default();
            all = fetch_chunk(self.layer.clone(), plan, self.conn(), chunk).await?;
        } else {
            // Spawn so that decoding of large result sets runs on all worker threads;
            // at most `concurrency` batches are in flight at once.
            let mut pending = std::collections::VecDeque::new();
            let mut chunks = chunks.into_iter();
            loop {
                while pending.len() < concurrency {
                    let Some(chunk) = chunks.next() else { break };
                    pending.push_back(tokio::spawn(fetch_chunk(
                        self.layer.clone(),
                        plan.clone(),
                        self.conn(),
                        chunk,
                    )));
                }
                let Some(h) = pending.pop_front() else { break };
                all.extend(h.await.map_err(|e| StoreError::Backend(e.to_string()))??);
            }
        }
        Ok(all)
    }

    fn union_fields(&self) -> (Vec<usize>, bool) {
        let mut f = self.p.eval_fields.clone();
        for &s in &self.p.selected_fields {
            if !f.contains(&s) {
                f.push(s);
            }
        }
        f.sort_unstable();
        (f, self.p.eval_needs_geometry || self.p.include_geometry)
    }

    fn finish(&self, mut page: Vec<Feature>, matched: Option<u64>) -> QueryResult {
        for f in &mut page {
            self.p.project(f);
        }
        QueryResult {
            features: page,
            number_matched: matched,
            selected_fields: self.p.selected_fields.clone(),
            include_geometry: self.p.include_geometry,
        }
    }

    fn page_bounds(&self, len: usize) -> (usize, usize) {
        let start = (self.p.start_index as usize).min(len);
        let end = start.saturating_add(self.p.count as usize).min(len);
        (start, end)
    }

    // ---- explicit ids ----------------------------------------------------------------

    async fn by_ids(&self, ids: Vec<Box<str>>) -> Result<QueryResult, StoreError> {
        let (fields, geom) = self.union_fields();
        let mut feats = self.fetch(ids, &fields, geom).await?;
        feats.retain(|f| self.p.filter.eval(f));
        feats.sort_by(|a, b| self.p.compare(a, b));
        let matched = feats.len() as u64;
        if self.p.hits_only {
            return Ok(self.finish(vec![], Some(matched)));
        }
        let (s, e) = self.page_bounds(feats.len());
        let page: Vec<Feature> = feats.drain(s..e).collect();
        Ok(self.finish(page, Some(matched)))
    }

    // ---- planning --------------------------------------------------------------------

    fn drivers(&self, hints: &IndexHints) -> Vec<Driver> {
        let def = &self.layer.def;
        let mut d = vec![Driver::Time];
        if hints.bbox.is_some() {
            d.push(Driver::Spatial);
        }
        for r in &hints.ranges {
            if Some(r.field) != self.time_field && def.fields[r.field].index == IndexKind::Numeric {
                d.push(Driver::Numeric { field: r.field });
            }
        }
        for (field, vals) in &hints.equals {
            if def.fields[*field].index == IndexKind::Tag {
                d.push(Driver::Tag {
                    field: *field,
                    values: vals.iter().map(|v| v.to_text()).collect(),
                });
            }
        }
        d
    }

    /// Whether `driver` alone captures the entire filter within a bucket.
    fn exact(&self, driver: &Driver, time_covered: bool) -> bool {
        let h = &self.p.hints;
        if h.residual {
            return false;
        }
        let time_ok = |covered_by_driver: bool| {
            covered_by_driver || time_covered || self.time_bounds() == (None, None)
        };
        let other_ranges = |except: Option<usize>| {
            h.ranges
                .iter()
                .any(|r| Some(r.field) != self.time_field && Some(r.field) != except)
        };
        match driver {
            Driver::Time => h.bbox.is_none() && h.equals.is_empty() && !other_ranges(None),
            Driver::Spatial => {
                h.bbox_exact && h.equals.is_empty() && !other_ranges(None) && time_ok(false)
            }
            Driver::Numeric { field } => {
                h.bbox.is_none()
                    && h.equals.is_empty()
                    && !other_ranges(Some(*field))
                    && time_ok(false)
            }
            Driver::Tag { field, .. } => {
                h.bbox.is_none()
                    && h.equals.len() == 1
                    && h.equals[0].0 == *field
                    && !other_ranges(None)
                    && time_ok(false)
            }
        }
    }

    async fn plan_buckets(
        &self,
        drivers: &[Driver],
        ranges: &[CodeRange],
    ) -> Result<Vec<BucketPlan>, StoreError> {
        let keys = &self.layer.keys;
        let (tlo, thi) = self.time_bounds();
        let mut conn = self.conn();
        let bucket_ids: Vec<i64> = if keys.bucketed() {
            let blo = tlo
                .map(|b| keys.bucket_of(b.value as i64).to_string())
                .unwrap_or_else(|| "-inf".into());
            let bhi = thi
                .map(|b| keys.bucket_of(b.value as i64).to_string())
                .unwrap_or_else(|| "+inf".into());
            let raw: RV = redis::cmd("ZRANGEBYSCORE")
                .arg(keys.buckets())
                .arg(blo)
                .arg(bhi)
                .query_async(&mut conn)
                .await
                .map_err(backend)?;
            as_ids(raw).iter().filter_map(|s| s.parse().ok()).collect()
        } else {
            vec![0]
        };
        if bucket_ids.is_empty() {
            return Ok(vec![]);
        }
        let mut pipe = Pipeline::new();
        let mut layout: Vec<(usize, usize)> = Vec::new(); // (driver, command count)
        for &b in &bucket_ids {
            for d in drivers {
                let n = match d {
                    Driver::Time => {
                        pipe.cmd("ZCOUNT")
                            .arg(keys.time_index(b))
                            .arg(lo_arg(tlo))
                            .arg(hi_arg(thi));
                        1
                    }
                    Driver::Spatial => {
                        let gk = keys.geo_index(b);
                        for r in ranges {
                            pipe.cmd("ZCOUNT").arg(&gk).arg(r.lo).arg(r.hi);
                        }
                        ranges.len()
                    }
                    Driver::Numeric { field } => {
                        let r = self.p.hints.range_for(*field);
                        pipe.cmd("ZCOUNT")
                            .arg(keys.numeric_index(b, &self.layer.def.fields[*field].name))
                            .arg(lo_arg(r.and_then(|r| r.lo)))
                            .arg(hi_arg(r.and_then(|r| r.hi)));
                        1
                    }
                    Driver::Tag { field, values } => {
                        let fname = &self.layer.def.fields[*field].name;
                        for v in values {
                            pipe.cmd("SCARD").arg(keys.tag_index(b, fname, v));
                        }
                        values.len()
                    }
                };
                layout.push((0, n));
            }
        }
        let replies: Vec<RV> = if pipe.is_empty() {
            vec![]
        } else {
            pipe.query_async(&mut conn).await.map_err(backend)?
        };
        let mut it = replies.iter();
        let mut plans = Vec::with_capacity(bucket_ids.len());
        let mut li = layout.iter();
        for &b in &bucket_ids {
            let (start, end) = keys.bucket_span(b);
            let time_covered = tlo.is_none_or(|l| {
                (start as f64) > l.value || (l.inclusive && start as f64 >= l.value)
            }) && thi.is_none_or(|h| {
                ((end - 1) as f64) < h.value || (h.inclusive && (end - 1) as f64 <= h.value)
            });
            let mut estimates = Vec::with_capacity(drivers.len());
            let mut range_counts = vec![];
            for d in drivers {
                let (_, n) = li.next().copied().unwrap_or((0, 0));
                let vals: Vec<i64> = it.by_ref().take(n).map(as_i64).collect();
                if matches!(d, Driver::Spatial) {
                    range_counts = vals.clone();
                }
                estimates.push(vals.iter().sum());
            }
            // Prefer non-time drivers on ties: they usually also satisfy more constraints.
            let best = (0..drivers.len())
                .min_by_key(|&i| (estimates[i], matches!(drivers[i], Driver::Time) as u8))
                .unwrap_or(0);
            plans.push(BucketPlan {
                id: b,
                time_covered,
                estimates,
                range_counts,
                best,
            });
        }
        Ok(plans)
    }

    async fn gather(
        &self,
        drivers: &[Driver],
        ranges: &[CodeRange],
        plans: &[BucketPlan],
        defer_interior: bool,
    ) -> Result<Gathered, StoreError> {
        let keys = &self.layer.keys;
        let (tlo, thi) = self.time_bounds();
        let qbox = self.point_box();
        let count_only = self.p.hits_only;
        // Scores are requested only where they are used: Redis spends far more time
        // formatting scores than listing members.
        let sidx = self.sort_index();
        let mut deferred: Vec<(usize, Deferred, u64)> = Vec::new();
        let mut pipe = Pipeline::new();
        // per command: (bucket index, known by driver, spatial, with scores, time check)
        let mut meta: Vec<(usize, bool, bool, bool, bool, bool)> = Vec::new();
        let mut counted = 0u64;
        for (bi, bp) in plans.iter().enumerate() {
            let d = &drivers[bp.best];
            if bp.estimates[bp.best] == 0 {
                continue;
            }
            let exact = self.exact(d, bp.time_covered);
            let tcheck = !exact && self.exact(d, true);
            match d {
                Driver::Time | Driver::Numeric { .. } | Driver::Tag { .. }
                    if exact && count_only =>
                {
                    // The cardinality estimate is the exact count.
                    counted += bp.estimates[bp.best].max(0) as u64;
                }
                Driver::Numeric { field } if exact && defer_interior => {
                    deferred.push((
                        bi,
                        Deferred::Numeric(*field),
                        bp.estimates[bp.best].max(0) as u64,
                    ));
                }
                Driver::Tag { field, values } if exact && defer_interior => {
                    deferred.push((
                        bi,
                        Deferred::Tag(*field, values.clone()),
                        bp.estimates[bp.best].max(0) as u64,
                    ));
                }
                Driver::Time => {
                    let scored = sidx == Some(SortIndex::Time);
                    let cmd = pipe
                        .cmd("ZRANGEBYSCORE")
                        .arg(keys.time_index(bp.id))
                        .arg(lo_arg(tlo))
                        .arg(hi_arg(thi));
                    if scored {
                        cmd.arg("WITHSCORES");
                    }
                    meta.push((bi, exact, false, scored, tcheck, false));
                }
                Driver::Spatial => {
                    let gk = keys.geo_index(bp.id);
                    for (r, &n) in ranges.iter().zip(&bp.range_counts) {
                        if n <= 0 {
                            continue;
                        }
                        if exact && r.interior && count_only {
                            counted += n as u64;
                            continue;
                        }
                        if exact && r.interior && defer_interior {
                            deferred.push((bi, Deferred::Geo(*r), n as u64));
                            continue;
                        }
                        // Interior members need no classification.
                        let scored = qbox.is_some() && !r.interior;
                        let cmd = pipe.cmd("ZRANGEBYSCORE").arg(&gk).arg(r.lo).arg(r.hi);
                        if scored {
                            cmd.arg("WITHSCORES");
                        }
                        meta.push((
                            bi,
                            exact && r.interior,
                            true,
                            scored,
                            tcheck && r.interior,
                            r.interior,
                        ));
                    }
                }
                Driver::Numeric { field } => {
                    let r = self.p.hints.range_for(*field);
                    let scored = sidx == Some(SortIndex::Numeric(*field));
                    let cmd = pipe
                        .cmd("ZRANGEBYSCORE")
                        .arg(keys.numeric_index(bp.id, &self.layer.def.fields[*field].name))
                        .arg(lo_arg(r.and_then(|r| r.lo)))
                        .arg(hi_arg(r.and_then(|r| r.hi)));
                    if scored {
                        cmd.arg("WITHSCORES");
                    }
                    meta.push((bi, exact, false, scored, tcheck, false));
                }
                Driver::Tag { field, values } => {
                    let fname = &self.layer.def.fields[*field].name;
                    for v in values {
                        pipe.cmd("SMEMBERS").arg(keys.tag_index(bp.id, fname, v));
                        meta.push((bi, exact, false, false, tcheck, false));
                    }
                }
            }
        }
        if meta.is_empty() {
            return Ok(Gathered {
                cands: vec![],
                counted,
                deferred,
            });
        }
        let exact_spatial = plans
            .iter()
            .map(|bp| self.exact(&Driver::Spatial, bp.time_covered))
            .collect::<Vec<_>>();
        let tcheck_spatial = self.exact(&Driver::Spatial, true);
        let mut conn = self.conn();
        let replies: Vec<RV> = pipe.query_async(&mut conn).await.map_err(backend)?;
        let mut out = Vec::new();
        for (reply, (bucket, known, spatial, scored, tcheck, interior)) in
            replies.into_iter().zip(meta)
        {
            for (id, score) in as_members(reply, scored) {
                let mut known = known;
                let mut tcheck = tcheck;
                let mut bbox_open = spatial && !interior;
                if spatial && let (Some(q), Some(s)) = (&qbox, score) {
                    match q.classify(s as u64) {
                        PointClass::Outside => continue,
                        PointClass::Inside => {
                            bbox_open = false;
                            known |= exact_spatial[bucket];
                            tcheck |= !known && tcheck_spatial;
                        }
                        PointClass::Edge => {}
                    }
                }
                if known && count_only {
                    counted += 1;
                    continue;
                }
                out.push(Candidate {
                    id,
                    bucket,
                    known,
                    score: if spatial { None } else { score },
                    tcheck,
                    bbox_open,
                });
            }
        }
        Ok(Gathered {
            cands: out,
            counted,
            deferred,
        })
    }

    async fn run(&self) -> Result<QueryResult, StoreError> {
        let hints = self.p.hints.clone();
        if hints.always_false {
            return Ok(self.finish(vec![], Some(0)));
        }
        if let Some(ids) = hints.ids.clone() {
            return self.by_ids(ids).await;
        }
        let drivers = self.drivers(&hints);
        let search_box = hints.bbox.map(|b| {
            let ext = self.layer.cfg.max_feature_extent_deg.max(0.0);
            b.buffered(ext, ext)
        });
        let mut ranges = match search_box {
            Some(b) => morton::decompose(&b, self.store.cfg.max_spatial_ranges),
            None => vec![],
        };
        let mut plans = self.plan_buckets(&drivers, &ranges).await?;
        // Top-k by a numeric index needs neither the refined spatial counts nor a
        // full gather.
        if !self.p.hits_only
            && !plans.is_empty()
            && let Some(SortIndex::Numeric(f)) = self.sort_index()
            && self.index_checkable()
        {
            let sum_best: i64 = plans.iter().map(|b| b.estimates[b.best]).sum();
            if let Some(r) = self.topk_walk(f, &plans, sum_best.max(10_000)).await? {
                return Ok(r);
            }
        }
        // Adaptive refinement: members of edge ranges must be listed (and classified)
        // one by one, while a range costs one ZCOUNT whatever it holds. When the edges
        // are dense, a finer decomposition is far cheaper overall. With R ranges per
        // bucket and B buckets, counting costs ~R*B and listing ~E*R0/R, minimised at
        // R ~ sqrt(E*R0/(c*B)) for a ZCOUNT/member cost ratio c ~ 6.
        if let Some(b) = search_box {
            let edge: i64 = plans
                .iter()
                .filter(|bp| matches!(drivers[bp.best], Driver::Spatial))
                .flat_map(|bp| ranges.iter().zip(&bp.range_counts))
                .filter(|(r, _)| !r.interior)
                .map(|(_, &n)| n)
                .sum();
            let buckets = plans
                .iter()
                .filter(|bp| matches!(drivers[bp.best], Driver::Spatial))
                .count()
                .max(1);
            let r0 = ranges.len().max(1) as f64;
            let target = ((edge as f64 * r0 / (6.0 * buckets as f64)).sqrt() as usize).min(
                self.store
                    .cfg
                    .max_refined_ranges
                    .max(self.store.cfg.max_spatial_ranges),
            );
            if target as f64 > r0 * 1.5 {
                ranges = morton::decompose(&b, target);
                plans = self.plan_buckets(&drivers, &ranges).await?;
            }
        }
        if plans.is_empty() {
            return Ok(self.finish(vec![], Some(0)));
        }
        let sum_time: i64 = plans.iter().map(|b| b.estimates[0]).sum();
        let sum_best: i64 = plans.iter().map(|b| b.estimates[b.best]).sum();

        let time_sorted = match (self.time_field, self.p.sort.as_slice()) {
            (Some(t), [(SortKey::Field(f), _)]) => *f == t,
            _ => false,
        };
        let all_exact_by_time = plans
            .iter()
            .all(|b| self.exact(&Driver::Time, b.time_covered));

        // Pure time-window queries: counts are exact and pages are addressed directly.
        if all_exact_by_time && (time_sorted || self.p.hits_only) {
            if self.p.hits_only {
                return Ok(self.finish(vec![], Some(sum_time as u64)));
            }
            return self.stream_by_time(&plans, true, sum_time).await;
        }

        if sum_best as u64 > self.store.cfg.max_candidates {
            return Err(StoreError::Unsupported(format!(
                "query matches ~{sum_best} index candidates (limit {}); add a tighter bbox, time window or filter",
                self.store.cfg.max_candidates
            )));
        }

        if time_sorted && !self.p.hits_only {
            let need = self.p.start_index.saturating_add(self.p.count) as f64;
            let expected_scan = need * sum_time as f64 / (sum_best.max(1) as f64);
            // Streaming reads (GET + decode) every scanned record; gathering lists index
            // members, roughly an order of magnitude cheaper per candidate.
            if expected_scan <= sum_best as f64 * 0.1 || sum_best == sum_time {
                return self.stream_by_time(&plans, false, sum_time).await;
            }
        }
        self.gather_and_sort(&drivers, &ranges, &plans).await
    }

    /// Walk buckets in time order, scanning the time index.
    async fn stream_by_time(
        &self,
        plans: &[BucketPlan],
        exact: bool,
        total: i64,
    ) -> Result<QueryResult, StoreError> {
        let keys = &self.layer.keys;
        let (tlo, thi) = self.time_bounds();
        let desc = self.p.sort.first().is_some_and(|(_, d)| *d);
        let need = self.p.start_index.saturating_add(self.p.count);
        let order: Vec<&BucketPlan> = if desc {
            plans.iter().rev().collect()
        } else {
            plans.iter().collect()
        };
        let (fields, geom) = if exact {
            (self.p.selected_fields.clone(), self.p.include_geometry)
        } else {
            self.union_fields()
        };
        let mut conn = self.conn();
        let mut matched: Vec<Feature> = Vec::new();
        let mut skip = if exact { self.p.start_index } else { 0 };
        let mut exhausted = true;
        'buckets: for bp in order {
            let mut in_bucket = bp.estimates[0] as u64;
            if in_bucket == 0 {
                continue;
            }
            let mut offset = 0u64;
            if exact {
                if skip >= in_bucket {
                    skip -= in_bucket;
                    continue;
                }
                offset = skip;
                skip = 0;
                in_bucket -= offset;
            }
            let mut chunk = if exact {
                (need - self.p.start_index).min(in_bucket).max(1)
            } else {
                (need.saturating_sub(matched.len() as u64) * 2).clamp(256, 20_000)
            };
            loop {
                let key = keys.time_index(bp.id);
                let mut cmd = if desc {
                    redis::cmd("ZREVRANGEBYSCORE")
                } else {
                    redis::cmd("ZRANGEBYSCORE")
                };
                if desc {
                    cmd.arg(&key).arg(hi_arg(thi)).arg(lo_arg(tlo));
                } else {
                    cmd.arg(&key).arg(lo_arg(tlo)).arg(hi_arg(thi));
                }
                cmd.arg("LIMIT").arg(offset).arg(chunk);
                let ids = as_ids(cmd.query_async(&mut conn).await.map_err(backend)?);
                let got = ids.len() as u64;
                offset += got;
                let feats = self.fetch(ids, &fields, geom).await?;
                for f in feats {
                    if exact || self.p.filter.eval(&f) {
                        matched.push(f);
                        let have =
                            matched.len() as u64 + if exact { self.p.start_index } else { 0 };
                        if have >= need {
                            exhausted = false;
                            break 'buckets;
                        }
                    }
                }
                if got < chunk {
                    break;
                }
                chunk = (chunk * 2).min(50_000);
            }
        }
        if exact {
            let page_len = matched.len().min(self.p.count as usize);
            matched.truncate(page_len);
            let fs = if !self.p.hits_only { matched } else { vec![] };
            return Ok(self.finish(fs, Some(total.max(0) as u64)));
        }
        let number_matched = if exhausted {
            Some(matched.len() as u64)
        } else {
            None
        };
        let (s, e) = self.page_bounds(matched.len());
        let page: Vec<Feature> = matched.drain(s..e).collect();
        Ok(self.finish(page, number_matched))
    }

    /// Point-in-box classification from geo-index scores, when the layer holds points.
    fn point_box(&self) -> Option<PointBox> {
        let b = self.p.hints.bbox?;
        if self.layer.def.geometry.kind != GeometryKind::Point
            || self.layer.cfg.max_feature_extent_deg > 0.0
        {
            return None;
        }
        Some(PointBox {
            x: (morton::quantize_x(b.min_x), morton::quantize_x(b.max_x)),
            y: (morton::quantize_y(b.min_y), morton::quantize_y(b.max_y)),
        })
    }

    /// The index holding the values of the single sort key, if there is one.
    fn sort_index(&self) -> Option<SortIndex> {
        let [(SortKey::Field(f), _)] = self.p.sort.as_slice() else {
            return None;
        };
        if Some(*f) == self.time_field {
            return Some(SortIndex::Time);
        }
        let fd = &self.layer.def.fields[*f];
        (fd.index == IndexKind::Numeric
            && matches!(
                fd.ty,
                FieldType::Int | FieldType::Float | FieldType::DateTime
            ))
        .then_some(SortIndex::Numeric(*f))
    }

    fn sort_key(&self, s: SortIndex, bucket: i64) -> String {
        match s {
            SortIndex::Time => self.layer.keys.time_index(bucket),
            SortIndex::Numeric(f) => self
                .layer
                .keys
                .numeric_index(bucket, &self.layer.def.fields[f].name),
        }
    }

    /// Settle candidates whose only open constraint is the time window, using the
    /// bucket's time index instead of reading the records.
    async fn resolve_time(
        &self,
        cands: &mut Vec<Candidate>,
        plans: &[BucketPlan],
    ) -> Result<(), StoreError> {
        let mut per_bucket: Vec<Vec<usize>> = vec![Vec::new(); plans.len()];
        for (i, c) in cands.iter().enumerate() {
            if c.tcheck && !c.known {
                per_bucket[c.bucket].push(i);
            }
        }
        let mut pipe = Pipeline::new();
        let mut layout: Vec<&[usize]> = Vec::new();
        for (b, idx) in per_bucket.iter().enumerate() {
            for part in idx.chunks(10_000) {
                let cmd = pipe
                    .cmd("ZMSCORE")
                    .arg(self.layer.keys.time_index(plans[b].id));
                for &i in part {
                    cmd.arg(&*cands[i].id);
                }
                layout.push(part);
            }
        }
        if layout.is_empty() {
            return Ok(());
        }
        let (tlo, thi) = self.time_bounds();
        let in_window = |t: f64| {
            tlo.is_none_or(|l| t > l.value || (l.inclusive && t >= l.value))
                && thi.is_none_or(|h| t < h.value || (h.inclusive && t <= h.value))
        };
        let mut conn = self.conn();
        let replies: Vec<RV> = pipe.query_async(&mut conn).await.map_err(backend)?;
        let mut drop = vec![false; cands.len()];
        for (reply, part) in replies.into_iter().zip(layout) {
            let RV::Array(vals) = reply else { continue };
            for (&i, v) in part.iter().zip(vals.iter()) {
                match score_of(v) {
                    Some(t) if in_window(t) => cands[i].known = true,
                    _ => drop[i] = true,
                }
            }
        }
        let mut i = 0;
        cands.retain(|_| {
            i += 1;
            !drop[i - 1]
        });
        Ok(())
    }

    /// Whether every condition of the filter can be checked against the indexes.
    fn index_checkable(&self) -> bool {
        let h = &self.p.hints;
        let def = &self.layer.def;
        !h.residual
            && h.ids.is_none()
            && h.ranges.iter().all(|r| {
                Some(r.field) == self.time_field || def.fields[r.field].index == IndexKind::Numeric
            })
            && h.equals
                .iter()
                .all(|(f, _)| def.fields[*f].index == IndexKind::Tag)
            && (h.bbox.is_none() || h.bbox_exact)
    }

    /// Settle undecided candidates by checking each filter condition the bucket's
    /// driver did not already enforce against its index (`ZMSCORE` for time, numeric
    /// and spatial scores, `SMISMEMBER` for tags) instead of reading the records.
    /// Candidates that fail any condition are dropped; those whose bounding box cannot
    /// be decided from the index (boundary cells, non-point layers) stay undecided.
    async fn resolve_by_index(
        &self,
        cands: &mut Vec<Candidate>,
        drivers: &[Driver],
        plans: &[BucketPlan],
    ) -> Result<(), StoreError> {
        if !self.index_checkable() {
            return Ok(());
        }
        #[derive(Clone, Copy)]
        enum Check {
            Time,
            Num(usize),
            Tag(usize),
            Geo,
        }
        let h = &self.p.hints;
        let keys = &self.layer.keys;
        let def = &self.layer.def;
        let qbox = self.point_box();
        let (tlo, thi) = self.time_bounds();
        let mut per_bucket: Vec<Vec<usize>> = vec![Vec::new(); plans.len()];
        for (i, c) in cands.iter().enumerate() {
            if !c.known {
                per_bucket[c.bucket].push(i);
            }
        }
        let mut pipe = Pipeline::new();
        let mut layout: Vec<(Check, &[usize])> = Vec::new();
        for (b, idx) in per_bucket.iter().enumerate() {
            if idx.is_empty() {
                continue;
            }
            let bp = &plans[b];
            let driver = &drivers[bp.best];
            let mut checks: Vec<(Check, String)> = Vec::new();
            if (tlo.is_some() || thi.is_some())
                && !bp.time_covered
                && !matches!(driver, Driver::Time)
            {
                checks.push((Check::Time, keys.time_index(bp.id)));
            }
            for r in &h.ranges {
                if Some(r.field) == self.time_field
                    || matches!(driver, Driver::Numeric { field } if *field == r.field)
                {
                    continue;
                }
                checks.push((
                    Check::Num(r.field),
                    keys.numeric_index(bp.id, &def.fields[r.field].name),
                ));
            }
            for (slot, (f, vals)) in h.equals.iter().enumerate() {
                if matches!(driver, Driver::Tag { field, .. } if field == f) {
                    continue;
                }
                for v in vals {
                    checks.push((
                        Check::Tag(slot),
                        keys.tag_index(bp.id, &def.fields[*f].name, &v.to_text()),
                    ));
                }
            }
            if h.bbox.is_some() && !matches!(driver, Driver::Spatial) {
                checks.push((Check::Geo, keys.geo_index(bp.id)));
            }
            for part in idx.chunks(10_000) {
                for (check, key) in &checks {
                    let cmd = pipe.cmd(if matches!(check, Check::Tag(_)) {
                        "SMISMEMBER"
                    } else {
                        "ZMSCORE"
                    });
                    cmd.arg(key);
                    for &i in part {
                        cmd.arg(&*cands[i].id);
                    }
                    layout.push((*check, part));
                }
            }
        }
        if layout.is_empty() {
            return Ok(());
        }
        let within = |v: f64, lo: Option<Bound>, hi: Option<Bound>| {
            lo.is_none_or(|l| v > l.value || (l.inclusive && v >= l.value))
                && hi.is_none_or(|h| v < h.value || (h.inclusive && v <= h.value))
        };
        let slots = h.equals.len();
        let mut fail = vec![false; cands.len()];
        let mut open: Vec<bool> = cands.iter().map(|c| c.bbox_open).collect();
        // Tag slots that were checked (per candidate) and hit.
        let mut tag_checked = vec![false; cands.len() * slots];
        let mut tag_hit = vec![false; cands.len() * slots];
        let mut conn = self.conn();
        let replies: Vec<RV> = pipe.query_async(&mut conn).await.map_err(backend)?;
        for (reply, (check, part)) in replies.into_iter().zip(layout) {
            let RV::Array(vals) = reply else {
                return Err(StoreError::Backend(
                    "unexpected reply to an index check".into(),
                ));
            };
            for (&i, v) in part.iter().zip(vals.iter()) {
                match check {
                    Check::Time => {
                        if !score_of(v).is_some_and(|t| within(t, tlo, thi)) {
                            fail[i] = true;
                        }
                    }
                    Check::Num(f) => {
                        let r = h.range_for(f);
                        let ok = score_of(v)
                            .is_some_and(|x| within(x, r.and_then(|r| r.lo), r.and_then(|r| r.hi)));
                        if !ok {
                            fail[i] = true;
                        }
                    }
                    Check::Tag(slot) => {
                        tag_checked[i * slots + slot] = true;
                        if matches!(v, RV::Int(1) | RV::Boolean(true)) {
                            tag_hit[i * slots + slot] = true;
                        }
                    }
                    Check::Geo => match (score_of(v), &qbox) {
                        (Some(code), Some(q)) => match q.classify(code as u64) {
                            PointClass::Outside => fail[i] = true,
                            PointClass::Inside => {}
                            PointClass::Edge => open[i] = true,
                        },
                        _ => open[i] = true,
                    },
                }
            }
        }
        for i in 0..cands.len() {
            if cands[i].known {
                continue;
            }
            if (0..slots).any(|s| tag_checked[i * slots + s] && !tag_hit[i * slots + s]) {
                fail[i] = true;
            }
            if !fail[i] && !open[i] {
                cands[i].known = true;
            }
        }
        let mut i = 0;
        cands.retain(|_| {
            i += 1;
            !fail[i - 1]
        });
        Ok(())
    }

    /// Drop candidates that are not known matches and fail the filter.
    async fn resolve_unknown(
        &self,
        cands: &mut Vec<Candidate>,
        drivers: &[Driver],
        plans: &[BucketPlan],
    ) -> Result<(), StoreError> {
        self.resolve_time(cands, plans).await?;
        self.resolve_by_index(cands, drivers, plans).await?;
        let unknown: Vec<Box<str>> = cands
            .iter()
            .filter(|c| !c.known)
            .map(|c| c.id.clone())
            .collect();
        if unknown.is_empty() {
            return Ok(());
        }
        let feats = self
            .fetch(unknown, &self.p.eval_fields, self.p.eval_needs_geometry)
            .await?;
        let pass: HashSet<Box<str>> = feats
            .into_iter()
            .filter(|f| self.p.filter.eval(f))
            .map(|f| f.id)
            .collect();
        cands.retain(|c| c.known || pass.contains(&c.id));
        Ok(())
    }

    /// Top-k by a numeric index: walk every bucket's index of the sort field in sort
    /// order, a growing chunk at a time, verifying the other conditions against the
    /// indexes, until no bucket can still contribute to the requested page (threshold
    /// algorithm). Reads a few thousand index entries where gathering all matches
    /// would read every one of them. `None` means "use the general path" (it cannot
    /// be applied, nulls could sort first, or the walk would not be cheaper).
    /// `numberMatched` is reported as unknown.
    async fn topk_walk(
        &self,
        field: usize,
        plans: &[BucketPlan],
        budget: i64,
    ) -> Result<Option<QueryResult>, StoreError> {
        let desc = self.p.sort[0].1;
        let keys = &self.layer.keys;
        let fname = &self.layer.def.fields[field].name;
        let need = self.p.start_index.saturating_add(self.p.count) as usize;
        if need == 0 || need > 10_000 {
            return Ok(None);
        }
        let range = self.p.hints.range_for(field).copied();
        let (lo, hi) = (
            lo_arg(range.and_then(|r| r.lo)),
            hi_arg(range.and_then(|r| r.hi)),
        );
        // Records without a value are absent from the index and sort first when
        // ascending: only walk ascending if no bucket has any.
        if !desc && range.is_none() {
            let mut pipe = Pipeline::new();
            for bp in plans {
                pipe.cmd("ZCARD").arg(keys.time_index(bp.id));
                pipe.cmd("ZCARD").arg(keys.numeric_index(bp.id, fname));
            }
            let mut conn = self.conn();
            let cards: Vec<i64> = pipe.query_async(&mut conn).await.map_err(backend)?;
            if cards.chunks(2).any(|c| c[0] != c[1]) {
                return Ok(None);
            }
        }
        let walk_drivers = [Driver::Numeric { field }];
        let walk_plans: Vec<BucketPlan> = plans
            .iter()
            .map(|bp| BucketPlan {
                id: bp.id,
                time_covered: bp.time_covered,
                estimates: vec![0],
                range_counts: vec![],
                best: 0,
            })
            .collect();
        let mut offset = vec![0u64; plans.len()];
        // Score of the last entry read per bucket; None once the bucket is exhausted.
        let mut frontier: Vec<Option<f64>> = vec![
            Some(if desc {
                f64::INFINITY
            } else {
                f64::NEG_INFINITY
            });
            plans.len()
        ];
        let mut matched: Vec<Candidate> = Vec::new();
        let mut chunk = ((need * 4) / plans.len().max(1)).clamp(64, 4096) as u64;
        let mut walked = 0i64;
        let worse = |a: f64, b: f64| if desc { a < b } else { a > b };
        loop {
            let active: Vec<usize> = (0..plans.len())
                .filter(|&b| frontier[b].is_some())
                .collect();
            if active.is_empty() {
                break;
            }
            let mut pipe = Pipeline::new();
            for &b in &active {
                let key = keys.numeric_index(plans[b].id, fname);
                if desc {
                    pipe.cmd("ZREVRANGEBYSCORE").arg(key).arg(&hi).arg(&lo);
                } else {
                    pipe.cmd("ZRANGEBYSCORE").arg(key).arg(&lo).arg(&hi);
                }
                pipe.arg("WITHSCORES")
                    .arg("LIMIT")
                    .arg(offset[b])
                    .arg(chunk);
            }
            let mut conn = self.conn();
            let replies: Vec<RV> = pipe.query_async(&mut conn).await.map_err(backend)?;
            let mut fresh = Vec::new();
            for (&b, reply) in active.iter().zip(replies) {
                let members = as_members(reply, true);
                offset[b] += members.len() as u64;
                walked += members.len() as i64;
                frontier[b] = if (members.len() as u64) < chunk {
                    None
                } else {
                    members.last().and_then(|m| m.1)
                };
                fresh.extend(members.into_iter().map(|(id, score)| Candidate {
                    id,
                    bucket: b,
                    known: false,
                    score,
                    tcheck: false,
                    bbox_open: false,
                }));
            }
            self.resolve_unknown(&mut fresh, &walk_drivers, &walk_plans)
                .await?;
            matched.extend(fresh);
            if matched.len() >= need {
                let mut scores: Vec<f64> = matched.iter().filter_map(|c| c.score).collect();
                let (_, kth, _) = scores.select_nth_unstable_by(need - 1, |a, b| {
                    let o = a.total_cmp(b);
                    if desc { o.reverse() } else { o }
                });
                let kth = *kth;
                // Done when every bucket is exhausted or strictly past the k-th score.
                if frontier.iter().all(|f| f.is_none_or(|s| worse(s, kth))) {
                    break;
                }
            }
            if walked > budget {
                return Ok(None);
            }
            chunk = (chunk * 2).min(50_000);
        }
        if desc && matched.len() < need && frontier.iter().all(|f| f.is_none()) {
            // Fewer valued matches than the page: records without a value (sorted last)
            // could be needed; the general path handles them.
            return Ok(None);
        }
        matched.sort_unstable_by(|a, b| {
            let o = a
                .score
                .unwrap_or(f64::NAN)
                .total_cmp(&b.score.unwrap_or(f64::NAN));
            let o = if desc { o.reverse() } else { o };
            o.then_with(|| natural_id_cmp(&a.id, &b.id))
        });
        let (s, e) = self.page_bounds(matched.len());
        let ids: Vec<Box<str>> = matched[s..e].iter().map(|c| c.id.clone()).collect();
        let page = self
            .fetch(ids, &self.p.selected_fields, self.p.include_geometry)
            .await?;
        Ok(Some(self.finish(page, None)))
    }

    /// Collect candidates from the best driver per bucket, filter, sort, page.
    async fn gather_and_sort(
        &self,
        drivers: &[Driver],
        ranges: &[CodeRange],
        plans: &[BucketPlan],
    ) -> Result<QueryResult, StoreError> {
        let sidx = self.sort_index();
        let g = self
            .gather(
                drivers,
                ranges,
                plans,
                sidx == Some(SortIndex::Time) && !self.p.hits_only,
            )
            .await?;
        let mut cands = g.cands;
        if self.p.hits_only {
            self.resolve_unknown(&mut cands, drivers, plans).await?;
            return Ok(self.finish(vec![], Some(g.counted + cands.len() as u64)));
        }
        if sidx.is_some() || self.p.sort.is_empty() {
            return self
                .sort_by_index(cands, g.deferred, sidx, drivers, plans)
                .await;
        }

        let need = self.p.start_index.saturating_add(self.p.count) as usize;
        let single_phase = cands.len() <= need.saturating_mul(2).max(4096);
        let ids: Vec<Box<str>> = cands.into_iter().map(|c| c.id).collect();
        if single_phase {
            let (fields, geom) = self.union_fields();
            let mut feats = self.fetch(ids, &fields, geom).await?;
            feats.retain(|f| self.p.filter.eval(f));
            feats.sort_by(|a, b| self.p.compare(a, b));
            let matched = feats.len() as u64;
            let (s, e) = self.page_bounds(feats.len());
            let page: Vec<Feature> = feats.drain(s..e).collect();
            return Ok(self.finish(page, Some(matched)));
        }
        // Phase 1: just what is needed to filter and sort.
        let mut feats = self
            .fetch(ids, &self.p.eval_fields, self.p.eval_needs_geometry)
            .await?;
        feats.retain(|f| self.p.filter.eval(f));
        let matched = feats.len() as u64;
        let (s, e) = self.page_bounds(feats.len());
        if s < e {
            if e < feats.len() / 2 {
                feats.select_nth_unstable_by(e, |a, b| self.p.compare(a, b));
                feats.truncate(e);
            }
            feats.sort_by(|a, b| self.p.compare(a, b));
        }
        let page_ids: Vec<Box<str>> = feats
            .get(s..e)
            .unwrap_or(&[])
            .iter()
            .map(|f| f.id.clone())
            .collect();
        // Phase 2: full projection for the page only.
        let page = self
            .fetch(page_ids, &self.p.selected_fields, self.p.include_geometry)
            .await?;
        Ok(self.finish(page, Some(matched)))
    }

    /// Order matches by index scores (driver scores or `ZMSCORE`), then fetch the page.
    /// Records are only read to resolve candidates the indexes cannot decide, and for
    /// the returned page.
    async fn sort_by_index(
        &self,
        mut cands: Vec<Candidate>,
        deferred: Vec<(usize, Deferred, u64)>,
        sidx: Option<SortIndex>,
        drivers: &[Driver],
        plans: &[BucketPlan],
    ) -> Result<QueryResult, StoreError> {
        self.resolve_unknown(&mut cands, drivers, plans).await?;
        let deferred_total: u64 = deferred.iter().map(|d| d.2).sum();
        let matched = cands.len() as u64 + deferred_total;
        let (mut s, mut e) = self.page_bounds(matched as usize);
        let Some(sidx) = sidx else {
            let ids: Vec<Box<str>> = cands.drain(s..e).map(|c| c.id).collect();
            let page = self
                .fetch(ids, &self.p.selected_fields, self.p.include_geometry)
                .await?;
            return Ok(self.finish(page, Some(matched)));
        };
        if s >= e {
            return Ok(self.finish(vec![], Some(matched)));
        }
        let desc = self.p.sort[0].1;
        if sidx == SortIndex::Time {
            // Buckets partition time: only buckets overlapping the page need ordering.
            let mut per_bucket = vec![0usize; plans.len()];
            for c in &cands {
                per_bucket[c.bucket] += 1;
            }
            for d in &deferred {
                per_bucket[d.0] += d.2 as usize;
            }
            let order: Vec<usize> = if desc {
                (0..plans.len()).rev().collect()
            } else {
                (0..plans.len()).collect()
            };
            let mut keep = vec![false; plans.len()];
            let mut before = 0usize;
            let mut first = true;
            for b in order {
                let n = per_bucket[b];
                if n == 0 {
                    continue;
                }
                if before + n <= s {
                    before += n;
                    continue;
                }
                if first {
                    s -= before;
                    e -= before;
                    first = false;
                }
                keep[b] = true;
                if before + n >= self.page_bounds(matched as usize).1 {
                    break;
                }
                before += n;
            }
            cands.retain(|c| keep[c.bucket]);
            // List the deferred interior ranges of the buckets on the page.
            let mut pipe = Pipeline::new();
            let mut owners = Vec::new();
            let keys = &self.layer.keys;
            for (b, src, _) in deferred.iter().filter(|d| keep[d.0]) {
                let bucket = plans[*b].id;
                match src {
                    Deferred::Geo(r) => {
                        pipe.cmd("ZRANGEBYSCORE")
                            .arg(keys.geo_index(bucket))
                            .arg(r.lo)
                            .arg(r.hi);
                        owners.push(*b);
                    }
                    Deferred::Numeric(f) => {
                        let r = self.p.hints.range_for(*f);
                        pipe.cmd("ZRANGEBYSCORE")
                            .arg(keys.numeric_index(bucket, &self.layer.def.fields[*f].name))
                            .arg(lo_arg(r.and_then(|r| r.lo)))
                            .arg(hi_arg(r.and_then(|r| r.hi)));
                        owners.push(*b);
                    }
                    Deferred::Tag(f, values) => {
                        for v in values {
                            pipe.cmd("SMEMBERS").arg(keys.tag_index(
                                bucket,
                                &self.layer.def.fields[*f].name,
                                v,
                            ));
                            owners.push(*b);
                        }
                    }
                }
            }
            if !owners.is_empty() {
                let mut conn = self.conn();
                let replies: Vec<RV> = pipe.query_async(&mut conn).await.map_err(backend)?;
                for (reply, bucket) in replies.into_iter().zip(owners) {
                    cands.extend(as_ids(reply).into_iter().map(|id| Candidate {
                        id,
                        bucket,
                        known: true,
                        score: None,
                        tcheck: false,
                        bbox_open: false,
                    }));
                }
            }
        } else if !deferred.is_empty() {
            return Err(StoreError::Backend(
                "internal: deferred ranges without time order".into(),
            ));
        }
        // Scores: from the driver when it is the sort index, else ZMSCORE per bucket.
        let driver_is_sort = |b: usize| match (&drivers[plans[b].best], sidx) {
            (Driver::Time, SortIndex::Time) => true,
            (Driver::Numeric { field }, SortIndex::Numeric(f)) => *field == f,
            _ => false,
        };
        let mut missing: Vec<Vec<usize>> = vec![Vec::new(); plans.len()];
        for (i, c) in cands.iter().enumerate() {
            if !(c.score.is_some() && driver_is_sort(c.bucket)) {
                missing[c.bucket].push(i);
            }
        }
        let mut scores: Vec<Option<f64>> = cands
            .iter()
            .map(|c| {
                if driver_is_sort(c.bucket) {
                    c.score
                } else {
                    None
                }
            })
            .collect();
        let mut pipe = Pipeline::new();
        let mut layout: Vec<&[usize]> = Vec::new();
        for (b, idx) in missing.iter().enumerate() {
            for part in idx.chunks(10_000) {
                let cmd = pipe.cmd("ZMSCORE").arg(self.sort_key(sidx, plans[b].id));
                for &i in part {
                    cmd.arg(&*cands[i].id);
                }
                layout.push(part);
            }
        }
        if !layout.is_empty() {
            let mut conn = self.conn();
            let replies: Vec<RV> = pipe.query_async(&mut conn).await.map_err(backend)?;
            for (reply, part) in replies.into_iter().zip(layout) {
                if let RV::Array(vals) = reply {
                    for (&i, v) in part.iter().zip(vals.iter()) {
                        scores[i] = score_of(v);
                    }
                }
            }
        }
        let mut order: Vec<usize> = (0..cands.len()).collect();
        let cmp = |a: &usize, b: &usize| {
            let o = match (scores[*a], scores[*b]) {
                (None, None) => std::cmp::Ordering::Equal,
                (None, Some(_)) => std::cmp::Ordering::Less,
                (Some(_), None) => std::cmp::Ordering::Greater,
                (Some(x), Some(y)) => x.total_cmp(&y),
            };
            let o = if desc { o.reverse() } else { o };
            o.then_with(|| natural_id_cmp(&cands[*a].id, &cands[*b].id))
        };
        let e = e.min(order.len());
        if e < order.len() / 2 {
            order.select_nth_unstable_by(e, cmp);
            order.truncate(e);
        }
        order.sort_unstable_by(cmp);
        let ids: Vec<Box<str>> = order[s.min(e)..e]
            .iter()
            .map(|&i| cands[i].id.clone())
            .collect();
        let page = self
            .fetch(ids, &self.p.selected_fields, self.p.include_geometry)
            .await?;
        Ok(self.finish(page, Some(matched)))
    }
}

#[async_trait]
impl FeatureStore for RedisStore {
    fn feature_types(&self) -> Vec<Arc<FeatureTypeDef>> {
        self.layers.iter().map(|l| l.def.clone()).collect()
    }

    fn feature_type(&self, name: &str) -> Option<Arc<FeatureTypeDef>> {
        self.by_name.get(name).map(|l| l.def.clone())
    }

    async fn query(&self, q: &Query) -> Result<QueryResult, StoreError> {
        let layer = self.layer(&q.type_name)?;
        let def = &layer.def;
        let mut q2 = q.clone();
        q2.count = Some(
            q.count
                .unwrap_or(self.cfg.default_count)
                .min(self.cfg.max_count),
        );
        if let (Some(ret), Some(tf)) = (layer.cfg.retention_seconds, def.time_field.as_ref()) {
            let cutoff = now_millis() - ret as i64 * 1000;
            q2.filter = Filter::and(vec![
                q.filter.clone(),
                Filter::Compare {
                    property: tf.clone(),
                    op: CmpOp::Ge,
                    literal: cutoff.to_string(),
                    match_case: true,
                },
            ]);
        }
        let mut p = PreparedQuery::prepare(def, &q2, self.cfg.default_count)?;
        let time_field = def.time_index();
        // Default order: chronological (matches the natural order of the time index).
        if p.sort.is_empty()
            && let Some(t) = time_field
        {
            p.sort.push((SortKey::Field(t), false));
            if !p.eval_fields.contains(&t) {
                p.eval_fields.push(t);
                p.eval_fields.sort_unstable();
            }
        }
        let server = self.pool.pick_server();
        if server == 0 {
            return Ctx {
                store: self,
                layer,
                p,
                time_field,
                server,
            }
            .run()
            .await;
        }
        // A replica that is down, loading or resyncing: fall back to the primary.
        match (Ctx {
            store: self,
            layer,
            p: p.clone(),
            time_field,
            server,
        })
        .run()
        .await
        {
            Err(StoreError::Backend(_)) => {
                Ctx {
                    store: self,
                    layer,
                    p,
                    time_field,
                    server: 0,
                }
                .run()
                .await
            }
            r => r,
        }
    }

    async fn health(&self) -> Result<(), StoreError> {
        for server in 0..self.pool.servers() {
            let mut c = self.pool.get_on(server);
            let _: String = redis::cmd("PING")
                .query_async(&mut c)
                .await
                .map_err(backend)?;
        }
        Ok(())
    }

    async fn stats(&self, type_name: &str) -> Result<TypeStats, StoreError> {
        let layer = self.layer(type_name)?;
        let keys = &layer.keys;
        let mut conn = self.pool.get();
        let buckets: Vec<i64> = if keys.bucketed() {
            let raw: RV = redis::cmd("ZRANGE")
                .arg(keys.buckets())
                .arg(0)
                .arg(-1)
                .query_async(&mut conn)
                .await
                .map_err(backend)?;
            as_ids(raw).iter().filter_map(|s| s.parse().ok()).collect()
        } else {
            vec![0]
        };
        let mut pipe = Pipeline::new();
        for &b in &buckets {
            pipe.cmd("ZCARD").arg(keys.time_index(b));
        }
        let counts: Vec<RV> = if pipe.is_empty() {
            vec![]
        } else {
            pipe.query_async(&mut conn).await.map_err(backend)?
        };
        let live: Vec<(i64, i64)> = buckets
            .iter()
            .copied()
            .zip(counts.iter().map(as_i64))
            .filter(|(_, n)| *n > 0)
            .collect();
        Ok(TypeStats {
            feature_count: live.iter().map(|(_, n)| *n as u64).sum(),
            partitions: live.len() as u64,
            oldest: live
                .first()
                .map(|(b, _)| keys.bucket_span(*b).0)
                .filter(|_| keys.bucketed()),
            newest: live
                .last()
                .map(|(b, _)| keys.bucket_span(*b).0)
                .filter(|_| keys.bucketed()),
        })
    }
}
