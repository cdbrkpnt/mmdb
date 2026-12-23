//! The engine: collections, documents, indexes, transactions, time travel,
//! change streams, live pipelines, CRDT sync and maintenance on top of the
//! storage kernel.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path as FsPath;
use std::sync::Arc;

use mmdb_kernel::{Durability, Store, StoreOptions, Ts, WriteBatch};
use mmdb_types::value::compare;
use mmdb_types::{hlc, json, mcv, time, Document, Hlc, Path, Shape, TypeTag, Value};
use parking_lot::{Mutex, RwLock, RwLockReadGuard};

use crate::catalog::*;
use crate::changes::{decode_change, encode_change, Change, Notifier};
use crate::crdt::{self, Clock, Meta, Op, OpKind, Stamp};
use crate::error::{EngineError, Result};
use crate::expr::{self, Vars};
use crate::filter;
use crate::index::{self, VectorIndex};
use crate::keys;
use crate::live::{Delta, LivePipeline};
use crate::planner::{self, Plan};
use crate::text::{self, Bm25, TextQuery};
use crate::txn::{counter_value, ChangeEvent, Isolation, Txn, WriteOp};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug)]
pub struct EngineOptions {
    pub store: StoreOptions,
    pub cdc_retention_ns: i64,
    pub oplog_retention_ns: i64,
    pub max_version_age_ns: i64,
}

impl Default for EngineOptions {
    fn default() -> Self {
        EngineOptions {
            store: StoreOptions::default(),
            cdc_retention_ns: 24 * 3600 * 1_000_000_000,
            oplog_retention_ns: 30 * 86_400 * 1_000_000_000,
            max_version_age_ns: 10 * 60 * 1_000_000_000,
        }
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct DatabaseInfo {
    pub name: String,
    pub collections: u64,
    pub documents: u64,
}

fn valid_name_part(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub struct CollectionSpec {
    pub name: String,
    pub key: KeyMode,
    pub validation: Option<serde_json::Value>,
    pub history_ns: Option<i64>,
    pub ttl: Option<TtlSpec>,
    pub mergeable: bool,
    pub timeseries: Option<TimeseriesSpec>,
    pub embed: Option<EmbedSpec>,
}

impl CollectionSpec {
    pub fn new(name: &str) -> CollectionSpec {
        CollectionSpec {
            name: name.to_string(),
            key: KeyMode::Id,
            validation: None,
            history_ns: None,
            ttl: None,
            mergeable: false,
            timeseries: None,
            embed: None,
        }
    }
    pub fn from_value(name: &str, options: Option<&Document>) -> Result<CollectionSpec> {
        let mut spec = CollectionSpec::new(name);
        let Some(o) = options else { return Ok(spec) };
        if let Some(k) = o.get("key").and_then(|k| k.as_str()) {
            spec.key = match k {
                "id" | "_id" => KeyMode::Id,
                "bytes" | "kv" => KeyMode::Bytes,
                other => return Err(EngineError::bad(format!("unknown key mode {other}"))),
            };
        }
        if let Some(v) = o.get("validation").or_else(|| o.get("schema")) {
            if !v.is_null() {
                spec.validation = Some(json::to_json(v));
            }
        }
        if let Some(h) = o.get("history") {
            spec.history_ns = Some(match h {
                Value::Text(s) => time::parse_duration(s)?,
                Value::Duration(d) => *d,
                Value::Int(0) => 0,
                Value::Int(n) => *n,
                Value::Bool(false) => 0,
                other => return Err(EngineError::bad(format!("history: expected duration, got {}", other.type_tag().name()))),
            });
        }
        if let Some(Value::Map(t)) = o.get("ttl") {
            let path = t.get("path").and_then(|p| p.as_str()).ok_or_else(|| EngineError::bad("ttl.path"))?.to_string();
            let after = match t.get("after").ok_or_else(|| EngineError::bad("ttl.after"))? {
                Value::Text(s) => time::parse_duration(s)?,
                Value::Duration(d) => *d,
                Value::Int(n) => *n,
                _ => return Err(EngineError::bad("ttl.after")),
            };
            spec.ttl = Some(TtlSpec { path, after_ns: after });
        }
        spec.mergeable = o.get("mergeable").map(|m| m.truthy()).unwrap_or(false);
        if let Some(Value::Map(t)) = o.get("timeseries") {
            let time_field = t.get("timeField").and_then(|p| p.as_str()).unwrap_or("ts").to_string();
            let meta_field = t.get("metaField").and_then(|p| p.as_str()).map(|s| s.to_string());
            let granularity = t.get("granularity").and_then(|g| g.as_str()).unwrap_or("seconds").to_string();
            if !matches!(granularity.as_str(), "seconds" | "minutes" | "hours") {
                return Err(EngineError::bad("timeseries.granularity must be seconds, minutes or hours"));
            }
            let retention_ns = match t.get("retention") {
                None | Some(Value::Null) => None,
                Some(Value::Text(s)) => Some(time::parse_duration(s)?),
                Some(Value::Duration(d)) => Some(*d),
                Some(Value::Int(n)) => Some(*n),
                Some(_) => return Err(EngineError::bad("timeseries.retention must be a duration")),
            };
            if spec.mergeable {
                return Err(EngineError::bad("a collection cannot be both mergeable and timeseries"));
            }
            spec.timeseries = Some(TimeseriesSpec { time_field, meta_field, granularity, retention_ns });
        }
        if let Some(Value::Map(e)) = o.get("embed") {
            let paths: Vec<String> = match e.get("paths").or_else(|| e.get("path")) {
                Some(Value::Array(a)) => a.iter().filter_map(|p| p.as_str().map(|s| s.to_string())).collect(),
                Some(Value::Text(s)) => vec![s.clone()],
                _ => Vec::new(),
            };
            if paths.is_empty() {
                return Err(EngineError::bad("embed.paths must name at least one text path"));
            }
            let into = e.get("into").and_then(|v| v.as_str()).unwrap_or("embedding").to_string();
            if paths.contains(&into) || into == "_embedHash" {
                return Err(EngineError::bad("embed.into must not be one of the embedded paths"));
            }
            let provider = e.get("provider").and_then(|v| v.as_str()).unwrap_or("default").to_string();
            spec.embed = Some(EmbedSpec { paths, into, provider });
        }
        Ok(spec)
    }
}

pub struct IndexSpec {
    pub name: Option<String>,
    pub kind: IndexKind,
}

impl IndexSpec {
    pub fn from_value(v: &Document) -> Result<IndexSpec> {
        let name = v.get("name").and_then(|n| n.as_str()).map(|s| s.to_string());
        let unique = v.get("unique").map(|u| u.truthy()).unwrap_or(false);
        let sparse = v.get("sparse").map(|u| u.truthy()).unwrap_or(false);
        // Mongo style {keys: {a: 1, b: -1}}
        if let Some(Value::Map(keys)) = v.get("keys").or_else(|| v.get("key")) {
            let mut paths = Vec::new();
            let mut kind_override: Option<&str> = None;
            for (k, val) in keys {
                if let Some(s) = val.as_str() {
                    kind_override = Some(match s {
                        "text" => "text",
                        "2dsphere" | "geo" => "geo",
                        "vector" => "vector",
                        _ => "path",
                    });
                }
                paths.push(k.clone());
            }
            let kind = match kind_override {
                Some("text") => IndexKind::Text { paths },
                Some("geo") => IndexKind::Geo { path: paths.into_iter().next().unwrap_or_default() },
                Some("vector") => IndexKind::Vector { path: paths.into_iter().next().unwrap_or_default(), dims: None, metric: "cosine".into() },
                _ => IndexKind::Path { paths, unique, sparse },
            };
            return Ok(IndexSpec { name, kind });
        }
        let kind_s = v.get("kind").or_else(|| v.get("type")).and_then(|k| k.as_str()).unwrap_or("path");
        let paths: Vec<String> = match v.get("paths").or_else(|| v.get("path")).or_else(|| v.get("fields")) {
            Some(Value::Array(a)) => a.iter().filter_map(|p| p.as_str().map(|s| s.to_string())).collect(),
            Some(Value::Text(s)) => vec![s.clone()],
            _ => return Err(EngineError::bad("index needs paths/path")),
        };
        if paths.is_empty() {
            return Err(EngineError::bad("index needs at least one path"));
        }
        let kind = match kind_s {
            "path" | "btree" => IndexKind::Path { paths, unique, sparse },
            "text" | "fulltext" => IndexKind::Text { paths },
            "vector" | "hnsw" => IndexKind::Vector {
                path: paths[0].clone(),
                dims: v.get("dims").or_else(|| v.get("dimensions")).and_then(|d| d.as_i64()).map(|d| d as usize),
                metric: v.get("metric").and_then(|m| m.as_str()).unwrap_or("cosine").to_string(),
            },
            "geo" | "2dsphere" => IndexKind::Geo { path: paths[0].clone() },
            other => return Err(EngineError::bad(format!("unknown index kind {other}"))),
        };
        Ok(IndexSpec { name, kind })
    }
}

#[derive(Default, Clone, Debug)]
pub struct FindOpts {
    pub projection: Option<Document>,
    pub sort: Option<Document>,
    pub limit: Option<usize>,
    pub skip: usize,
}

#[derive(Default, Clone, Debug)]
pub struct UpdateOpts {
    pub upsert: bool,
    pub multi: bool,
    pub return_docs: bool,
}

#[derive(Default, Debug)]
pub struct UpdateResult {
    pub matched: u64,
    pub modified: u64,
    pub upserted_id: Option<Value>,
    pub docs: Vec<Document>,
}

struct CommitState {
    /// Recent commits for serializable validation: (ts, written keys).
    recent: VecDeque<(Ts, Vec<Vec<u8>>)>,
}

pub struct Engine {
    pub store: Store,
    pub notifier: Notifier,
    pub opts: EngineOptions,
    catalog: Arc<RwLock<Catalog>>,
    hlc: Hlc,
    commit: Mutex<CommitState>,
    vectors: RwLock<HashMap<u32, Arc<VectorIndex>>>,
    live: RwLock<BTreeMap<String, Arc<Mutex<LivePipeline>>>>,
    sync_lock: Mutex<()>,
    actor: [u8; 16],
    meta_lock: Mutex<()>,
    commit_hook: RwLock<Option<CommitHook>>,
    read_only: std::sync::atomic::AtomicBool,
    ai: RwLock<Option<Arc<dyn crate::ai::AiProvider>>>,
}

/// Called under the commit lock with the commit timestamp and the batch
/// about to be written. Used by replication: an `Err` aborts the commit
/// before anything is written locally.
pub type CommitHook = Arc<dyn Fn(u64, &WriteBatch) -> Result<()> + Send + Sync>;

const LIVE_PERSIST_PREFIX: &str = "_system.live_";

fn decode_doc_value(b: &[u8]) -> Result<(u32, Document)> {
    if b.len() < 4 {
        return Err(EngineError::Other("document value too short".into()));
    }
    let shape = u32::from_le_bytes(b[..4].try_into().unwrap());
    Ok((shape, mcv::decode_doc(&b[4..])?))
}

/// Decode only `fields` (top-level) of a stored document, using the MCV
/// offset table so untouched fields are skipped rather than parsed.
fn decode_doc_fields(b: &[u8], fields: &[String]) -> Result<Document> {
    if b.len() < 4 {
        return Err(EngineError::Other("document value too short".into()));
    }
    let body = &b[4..];
    let mut d = Document::new();
    for f in fields {
        if let Some(v) = mcv::get_field(body, f)? {
            d.insert(f.clone(), v);
        }
    }
    Ok(d)
}

/// Top-level field names a filter touches, or `None` when the filter
/// needs the whole document (`$expr`, `$text`, `$where`-like operators).
fn filter_top_fields(filter: &Document, out: &mut std::collections::BTreeSet<String>) -> bool {
    for (k, v) in filter {
        match k.as_str() {
            "$and" | "$or" | "$nor" => {
                if let Some(parts) = v.as_array() {
                    for p in parts {
                        if let Some(m) = p.as_map() {
                            if !filter_top_fields(m, out) {
                                return false;
                            }
                        }
                    }
                }
            }
            "$not" => {
                if let Some(m) = v.as_map() {
                    if !filter_top_fields(m, out) {
                        return false;
                    }
                }
            }
            "$comment" => {}
            _ if k.starts_with('$') => return false,
            path => {
                let top = path.split(['.', '[']).next().unwrap_or(path);
                out.insert(top.to_string());
            }
        }
    }
    true
}

fn encode_doc_value(shape: u32, doc: &Document) -> Vec<u8> {
    let mut out = shape.to_le_bytes().to_vec();
    out.extend(mcv::encode_doc(doc));
    out
}

fn new_id() -> Value {
    Value::Text(uuid::Uuid::now_v7().to_string())
}

fn value_from_json<T: serde::Serialize>(t: &T) -> Value {
    serde_json::to_value(t).ok().and_then(|j| json::from_json(&j).ok()).unwrap_or(Value::Null)
}

impl Engine {
    pub fn open(dir: &FsPath, opts: EngineOptions) -> Result<Engine> {
        std::fs::create_dir_all(dir)?;
        let store = Store::open(dir, opts.store.clone())?;
        let catalog = Arc::new(RwLock::new(Catalog::default()));
        // engine meta lives in the manifest
        let mut meta: EngineMeta = serde_json::from_value(store.meta()).unwrap_or_default();
        if meta.actor.is_empty() {
            meta.actor = hex::encode(uuid::Uuid::new_v4().as_bytes());
            meta.next_collection_id = meta.next_collection_id.max(1);
            meta.next_index_id = meta.next_index_id.max(1);
            meta.next_shape_id = meta.next_shape_id.max(1);
            store.set_meta(serde_json::to_value(&meta).unwrap())?;
        }
        let actor: [u8; 16] = hex::decode(&meta.actor).ok().and_then(|b| b.try_into().ok()).ok_or_else(|| EngineError::Other("bad actor id".into()))?;
        let mut floor = store.max_ts();
        {
            let mut cat = catalog.write();
            cat.meta = meta;
            let now = Ts::MAX;
            // collections
            let lo = keys::catalog_prefix(keys::CAT_COLLECTION);
            for e in store.scan(&lo, &keys::prefix_end(&lo), now)?.collect_all()? {
                let c: CollectionMeta = serde_json::from_slice(&e.value).map_err(|e| EngineError::Other(format!("catalog: {e}")))?;
                cat.insert_collection(c);
            }
            let lo = keys::catalog_prefix(keys::CAT_INDEX);
            for e in store.scan(&lo, &keys::prefix_end(&lo), now)?.collect_all()? {
                let ix: IndexMeta = serde_json::from_slice(&e.value).map_err(|e| EngineError::Other(format!("catalog: {e}")))?;
                cat.insert_index(ix);
            }
            let lo = keys::catalog_prefix(keys::CAT_SHAPE);
            for e in store.scan(&lo, &keys::prefix_end(&lo), now)?.collect_all()? {
                let coll = u32::from_be_bytes(e.key[2..6].try_into().unwrap());
                let fp = u64::from_be_bytes(e.key[6..14].try_into().unwrap());
                let se: ShapeEntry = serde_json::from_slice(&e.value).map_err(|e| EngineError::Other(format!("catalog: {e}")))?;
                cat.insert_shape(coll, fp, se);
            }
            let lo = keys::catalog_prefix(keys::CAT_LIVE);
            for e in store.scan(&lo, &keys::prefix_end(&lo), now)?.collect_all()? {
                let lm: LiveMeta = serde_json::from_slice(&e.value).map_err(|e| EngineError::Other(format!("catalog: {e}")))?;
                cat.live.insert(lm.name.clone(), lm);
            }
            // clock floor
            let lo = keys::catalog(keys::CAT_META, b"clock:");
            for e in store.scan(&lo, &keys::prefix_end(&lo), now)?.collect_all()? {
                floor = floor.max(counter_value(&e.value) as u64);
            }
        }
        let engine = Engine {
            store,
            notifier: Notifier::new(),
            opts,
            catalog: catalog.clone(),
            hlc: Hlc::with_floor(floor),
            commit: Mutex::new(CommitState { recent: VecDeque::new() }),
            vectors: RwLock::new(HashMap::new()),
            live: RwLock::new(BTreeMap::new()),
            sync_lock: Mutex::new(()),
            actor,
            meta_lock: Mutex::new(()),
            commit_hook: RwLock::new(None),
            read_only: std::sync::atomic::AtomicBool::new(false),
            ai: RwLock::new(None),
        };
        // GC policy: keep versions inside each collection's history window
        let cat2 = catalog.clone();
        let cdc = engine.opts.cdc_retention_ns;
        let oplog = engine.opts.oplog_retention_ns;
        engine.store.set_gc_policy(Arc::new(move |key: &[u8]| -> Ts {
            let now = time::now_nanos();
            let cat = cat2.read();
            let coll_hist = |coll: u32| -> Ts {
                match cat.collection_by_id(coll) {
                    Some(c) if c.history_ns > 0 => hlc::from_nanos(now - c.history_ns),
                    Some(_) => hlc::from_nanos(now - 60 * 1_000_000_000),
                    None => hlc::from_nanos(now - 3600 * 1_000_000_000),
                }
            };
            let read_u32 = |o: usize| key.get(o..o + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap()));
            match key.first().copied() {
                Some(keys::P_DOC) | Some(keys::P_CRDT_META) | Some(keys::P_TTL) | Some(keys::P_ADJ) => read_u32(1).map(coll_hist).unwrap_or(0),
                Some(keys::P_INDEX) | Some(keys::P_TEXT) | Some(keys::P_TEXT_LEN) | Some(keys::P_TEXT_STATS) => {
                    read_u32(1).and_then(|ix| cat.indexes.get(&ix).map(|i| i.collection)).map(coll_hist).unwrap_or(0)
                }
                Some(keys::P_CHANGES) => hlc::from_nanos(now - cdc),
                Some(keys::P_OPLOG) => hlc::from_nanos(now - oplog),
                _ => hlc::from_nanos(now - 3600 * 1_000_000_000),
            }
        }));
        // restore live pipelines
        let lives: Vec<LiveMeta> = engine.catalog.read().live.values().cloned().collect();
        for lm in lives {
            let req = json::from_json(&lm.request).unwrap_or(Value::Null);
            engine.live.write().insert(lm.name.clone(), Arc::new(Mutex::new(LivePipeline::new(&lm.name, req, lm.persist))));
        }
        Ok(engine)
    }

    pub fn actor(&self) -> [u8; 16] {
        self.actor
    }
    pub fn catalog(&self) -> RwLockReadGuard<'_, Catalog> {
        self.catalog.read()
    }
    pub fn now_ts(&self) -> u64 {
        self.hlc.now()
    }

    /// Install (or clear) the AI provider used by `ask`, `embed`, `recall`
    /// and the embedding runner. See [`crate::ai::AiProvider`].
    pub fn set_ai(&self, p: Option<Arc<dyn crate::ai::AiProvider>>) {
        *self.ai.write() = p;
    }
    pub fn ai(&self) -> Option<Arc<dyn crate::ai::AiProvider>> {
        self.ai.read().clone()
    }

    /// Install (or clear) the replication hook. See [`CommitHook`].
    pub fn set_commit_hook(&self, hook: Option<CommitHook>) {
        *self.commit_hook.write() = hook;
    }

    /// Followers are read-only: every write transaction fails with
    /// `EngineError::ReadOnly` until the flag is cleared.
    pub fn set_read_only(&self, ro: bool) {
        self.read_only.store(ro, std::sync::atomic::Ordering::Release);
    }
    pub fn is_read_only(&self) -> bool {
        self.read_only.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Apply a batch replicated from a leader exactly as it was committed
    /// there: same keys, same timestamp, no conflict checks. Refreshes the
    /// in-memory catalog and invalidates in-memory indexes as needed.
    pub fn apply_replicated(&self, ts: u64, batch: &WriteBatch) -> Result<()> {
        let _g = self.commit.lock();
        self.hlc.observe(ts);
        self.store.write(batch, ts, self.opts.store.durability)?;
        let mut touched_catalog = false;
        let mut touched_docs = false;
        for (k, _) in &batch.ops {
            match k.first().copied() {
                Some(keys::P_CATALOG) => touched_catalog = true,
                Some(keys::P_DOC) => touched_docs = true,
                _ => {}
            }
        }
        if touched_catalog {
            self.reload_catalog()?;
        }
        if touched_docs {
            self.vectors.write().clear();
        }
        self.notifier.notify();
        Ok(())
    }

    /// Rebuild the in-memory catalog from the kernel (after replicated
    /// catalog writes or an external restore).
    pub fn reload_catalog(&self) -> Result<()> {
        let mut fresh = Catalog { meta: serde_json::from_value(self.store.meta()).unwrap_or_default(), ..Default::default() };
        let now = Ts::MAX;
        let lo = keys::catalog_prefix(keys::CAT_COLLECTION);
        for e in self.store.scan(&lo, &keys::prefix_end(&lo), now)?.collect_all()? {
            let c: CollectionMeta = serde_json::from_slice(&e.value).map_err(|e| EngineError::Other(format!("catalog: {e}")))?;
            fresh.insert_collection(c);
        }
        let lo = keys::catalog_prefix(keys::CAT_INDEX);
        for e in self.store.scan(&lo, &keys::prefix_end(&lo), now)?.collect_all()? {
            let ix: IndexMeta = serde_json::from_slice(&e.value).map_err(|e| EngineError::Other(format!("catalog: {e}")))?;
            fresh.insert_index(ix);
        }
        let lo = keys::catalog_prefix(keys::CAT_SHAPE);
        for e in self.store.scan(&lo, &keys::prefix_end(&lo), now)?.collect_all()? {
            let coll = u32::from_be_bytes(e.key[2..6].try_into().unwrap());
            let fp = u64::from_be_bytes(e.key[6..14].try_into().unwrap());
            let se: ShapeEntry = serde_json::from_slice(&e.value).map_err(|e| EngineError::Other(format!("catalog: {e}")))?;
            fresh.insert_shape(coll, fp, se);
        }
        let lo = keys::catalog_prefix(keys::CAT_LIVE);
        for e in self.store.scan(&lo, &keys::prefix_end(&lo), now)?.collect_all()? {
            let lm: LiveMeta = serde_json::from_slice(&e.value).map_err(|e| EngineError::Other(format!("catalog: {e}")))?;
            fresh.live.insert(lm.name.clone(), lm);
        }
        let mut cat = self.catalog.write();
        // keep id counters monotonic
        fresh.meta.next_collection_id =
            fresh.meta.next_collection_id.max(cat.meta.next_collection_id).max(fresh.by_id.keys().max().map(|m| m + 1).unwrap_or(1));
        fresh.meta.next_index_id = fresh.meta.next_index_id.max(cat.meta.next_index_id).max(fresh.indexes.keys().max().map(|m| m + 1).unwrap_or(1));
        fresh.meta.next_shape_id = fresh.meta.next_shape_id.max(cat.meta.next_shape_id).max(fresh.shapes_by_id.keys().max().map(|m| m + 1).unwrap_or(1));
        if fresh.meta.actor.is_empty() {
            fresh.meta.actor = cat.meta.actor.clone();
        }
        *cat = fresh;
        Ok(())
    }

    fn save_meta(&self) -> Result<()> {
        let m = self.catalog.read().meta.clone();
        self.store.set_meta(serde_json::to_value(&m).unwrap())?;
        Ok(())
    }

    // ------------------------------------------------------------ transactions

    pub fn begin(&self) -> Txn {
        let ts = self.hlc.now();
        Txn::new(self.store.snapshot(ts), Isolation::Snapshot)
    }

    pub fn begin_with(&self, isolation: Isolation, as_of_nanos: Option<i64>) -> Result<Txn> {
        match as_of_nanos {
            Some(ns) => {
                let ts = hlc::at_or_before_nanos(ns).min(self.hlc.now());
                let mut t = Txn::new(self.store.snapshot(ts), isolation);
                t.as_of_read_only = true;
                Ok(t)
            }
            None => {
                let ts = self.hlc.now();
                Ok(Txn::new(self.store.snapshot(ts), isolation))
            }
        }
    }

    fn check_age(&self, txn: &Txn, coll: &CollectionMeta) -> Result<()> {
        if !txn.as_of_read_only {
            return Ok(());
        }
        let now = time::now_nanos();
        let floor = if coll.history_ns > 0 { now - coll.history_ns } else { now - 60 * 1_000_000_000 };
        if hlc::to_nanos(txn.ts) < floor {
            return Err(EngineError::SnapshotTooOld);
        }
        Ok(())
    }

    pub fn commit(&self, mut txn: Txn) -> Result<u64> {
        if txn.as_of_read_only && !txn.is_read_only() {
            return Err(EngineError::bad("time-travel transactions are read-only"));
        }
        if txn.is_read_only() && txn.crdt_ops.is_empty() {
            return Ok(txn.ts);
        }
        if self.read_only.load(std::sync::atomic::Ordering::Acquire) {
            return Err(EngineError::ReadOnly);
        }
        let _g = self.commit.lock();
        let mut cs = self.commit.try_lock(); // already held above; keep a handle for recent list
                                             // conflict detection: documents of non-mergeable collections and catalog entries
        {
            let cat = self.catalog.read();
            for (k, op) in &txn.writes {
                if matches!(op, WriteOp::Add(_)) {
                    continue;
                }
                let check = match k.first().copied() {
                    Some(keys::P_DOC) => keys::collection_of(k).and_then(|c| cat.collection_by_id(c)).map(|c| !c.mergeable).unwrap_or(true),
                    Some(keys::P_CATALOG) => !(k.len() > 2 && k[1] == keys::CAT_META && k[2..].starts_with(b"clock:")),
                    _ => false,
                };
                if check {
                    if let Some(lts) = self.store.latest_ts(k)? {
                        if lts > txn.ts {
                            return Err(EngineError::Conflict(format!("key modified at {lts} after snapshot {}", txn.ts)));
                        }
                    }
                }
            }
        }
        if txn.isolation == Isolation::Serializable && !txn.read_ranges.is_empty() {
            let st = self.commit_state();
            for (cts, keys_written) in st.recent.iter() {
                if *cts <= txn.ts {
                    continue;
                }
                for k in keys_written {
                    if txn.read_ranges.iter().any(|(lo, hi)| k.as_slice() >= lo.as_slice() && k.as_slice() < hi.as_slice()) {
                        return Err(EngineError::Conflict("serializable read set invalidated".into()));
                    }
                }
            }
        }
        let commit_ts = self.hlc.now();
        // mergeable collections: re-derive from ops against the latest state
        if !txn.crdt_ops.is_empty() {
            let mergeable_keys = std::mem::take(&mut txn.mergeable_keys);
            for k in &mergeable_keys {
                txn.writes.remove(k);
            }
            let mergeable_ids: std::collections::HashSet<u32> = self.catalog.read().by_id.values().filter(|c| c.mergeable).map(|c| c.id).collect();
            txn.events.retain(|e| !mergeable_ids.contains(&e.collection));
            let ops = std::mem::take(&mut txn.crdt_ops);
            let mut stamped = Vec::with_capacity(ops.len());
            for (i, mut op) in ops.into_iter().enumerate() {
                op.stamp = Stamp { hlc: commit_ts, actor: self.actor };
                op.seq = i as u32;
                stamped.push(op);
            }
            self.apply_ops_latest(&mut txn, &stamped, true)?;
        }
        // change log entries
        let events = std::mem::take(&mut txn.events);
        for e in &events {
            txn.put(keys::change_key(commit_ts, e.collection, &e.id), encode_change(&e.collection_name, e.op, e.doc.as_ref()));
        }
        // build batch
        let mut batch = WriteBatch::new();
        let mut written_keys = Vec::with_capacity(txn.writes.len());
        for (k, op) in &txn.writes {
            match op {
                WriteOp::Put(v) => batch.put(k.clone(), v.clone()),
                WriteOp::Delete => batch.delete(k.clone()),
                WriteOp::Add(d) => {
                    let base = self.store.get(k, Ts::MAX)?.map(|e| counter_value(&e.value)).unwrap_or(0);
                    batch.put(k.clone(), (base + d).to_le_bytes().to_vec());
                }
            }
            written_keys.push(k.clone());
        }
        if let Some(hook) = self.commit_hook.read().clone() {
            hook(commit_ts, &batch)?;
        }
        self.store.write(&batch, commit_ts, self.opts.store.durability)?;
        {
            let st = cs.as_deref_mut();
            if let Some(st) = st {
                st.recent.push_back((commit_ts, written_keys));
                while st.recent.len() > 4096 {
                    st.recent.pop_front();
                }
            }
        }
        drop(cs);
        // vector indexes
        if !txn.vector_updates.is_empty() {
            let vecs = self.vectors.read();
            for (ix, id, v) in txn.vector_updates.drain(..) {
                if let Some(vi) = vecs.get(&ix) {
                    if vi.is_built() {
                        vi.upsert(&id, v);
                    }
                }
            }
        }
        self.notifier.notify();
        Ok(commit_ts)
    }

    fn commit_state(&self) -> parking_lot::MappedMutexGuard<'_, CommitState> {
        // Called while the commit lock is held by the same thread; parking_lot
        // mutexes are not reentrant, so we keep a separate structure.
        parking_lot::MutexGuard::map(self.commit_recent(), |c| c)
    }
    fn commit_recent(&self) -> parking_lot::MutexGuard<'_, CommitState> {
        // The commit lock protects both ordering and `recent`; callers of
        // commit_state already hold the lock via `_g`, so use try_lock to
        // avoid deadlock and fall back to a fresh empty guard-less view.
        match self.commit.try_lock() {
            Some(g) => g,
            None => unreachable!("commit state accessed without lock"),
        }
    }

    // --------------------------------------------------------------- catalog

    fn alloc_collection_id(&self) -> Result<u32> {
        let _g = self.meta_lock.lock();
        let id = {
            let mut cat = self.catalog.write();
            let id = cat.meta.next_collection_id.max(1);
            cat.meta.next_collection_id = id + 1;
            id
        };
        self.save_meta()?;
        Ok(id)
    }
    fn alloc_index_id(&self) -> Result<u32> {
        let _g = self.meta_lock.lock();
        let id = {
            let mut cat = self.catalog.write();
            let id = cat.meta.next_index_id.max(1);
            cat.meta.next_index_id = id + 1;
            id
        };
        self.save_meta()?;
        Ok(id)
    }

    /// Qualify a collection name with a database: `orders` + `shop` →
    /// `shop.orders`; a name that already contains a dot is kept. Validates
    /// both parts (`[A-Za-z0-9_-]{1,64}`).
    pub fn qualify(db: Option<&str>, name: &str) -> Result<String> {
        let full = match name.split_once('.') {
            Some(_) => name.to_string(),
            None => format!("{}.{}", db.unwrap_or(DEFAULT_DB), name),
        };
        let (d, c) = full.split_once('.').unwrap();
        if !valid_name_part(d) {
            return Err(EngineError::bad(format!("invalid database name '{d}': use 1-64 of [A-Za-z0-9_-]")));
        }
        if !valid_name_part(c) {
            return Err(EngineError::bad(format!("invalid collection name '{c}': use 1-64 of [A-Za-z0-9_-]")));
        }
        Ok(full)
    }

    /// Databases present in the catalog (from collections and explicit
    /// markers), with collection and document counts.
    pub fn list_databases(&self, include_system: bool) -> Result<Vec<DatabaseInfo>> {
        let mut map: BTreeMap<String, DatabaseInfo> = BTreeMap::new();
        let lo = keys::catalog(keys::CAT_META, b"db:");
        for e in self.store.scan(&lo, &keys::prefix_end(&lo), Ts::MAX)?.collect_all()? {
            let name = String::from_utf8_lossy(&e.key[lo.len()..]).to_string();
            map.entry(name.clone()).or_insert(DatabaseInfo { name, collections: 0, documents: 0 });
        }
        let cols = self.list_collections();
        let mut txn = self.begin();
        for c in cols {
            let db = c.database().to_string();
            let entry = map.entry(db.clone()).or_insert(DatabaseInfo { name: db, collections: 0, documents: 0 });
            entry.collections += 1;
            let lo = keys::doc_prefix(c.id);
            entry.documents += txn.count_range(&self.store, &lo, &keys::prefix_end(&lo))? as u64;
        }
        Ok(map.into_values().filter(|d| include_system || d.name != SYSTEM_DB).collect())
    }

    pub fn create_database(&self, name: &str) -> Result<()> {
        if !valid_name_part(name) {
            return Err(EngineError::bad(format!("invalid database name '{name}': use 1-64 of [A-Za-z0-9_-]")));
        }
        let mut txn = self.begin();
        txn.put(keys::catalog(keys::CAT_META, format!("db:{name}").as_bytes()), b"{}".to_vec());
        self.commit(txn)?;
        Ok(())
    }

    /// Drop every collection of a database and its marker. Returns the
    /// number of collections dropped.
    pub fn drop_database(&self, name: &str) -> Result<usize> {
        if !valid_name_part(name) {
            return Err(EngineError::bad(format!("invalid database name '{name}'")));
        }
        let names: Vec<String> = self.list_collections().into_iter().filter(|c| c.database() == name).map(|c| c.name).collect();
        for n in &names {
            self.drop_collection(n)?;
        }
        let mut txn = self.begin();
        txn.delete(keys::catalog(keys::CAT_META, format!("db:{name}").as_bytes()));
        self.commit(txn)?;
        Ok(names.len())
    }

    pub fn list_collections_in(&self, db: &str) -> Vec<CollectionMeta> {
        self.list_collections().into_iter().filter(|c| c.database() == db).collect()
    }

    pub fn create_collection(&self, mut spec: CollectionSpec) -> Result<CollectionMeta> {
        spec.name = Self::qualify(None, &spec.name)?;
        if self.catalog.read().by_name.contains_key(&spec.name) {
            return Err(EngineError::CollectionExists(spec.name));
        }
        let id = self.alloc_collection_id()?;
        let meta = CollectionMeta {
            id,
            name: spec.name.clone(),
            key: spec.key,
            validation: spec.validation,
            history_ns: spec.history_ns.unwrap_or_else(default_history),
            ttl: spec.ttl,
            mergeable: spec.mergeable,
            timeseries: spec.timeseries,
            embed: spec.embed,
            created_ns: time::now_nanos(),
        };
        let mut txn = self.begin();
        txn.put(keys::catalog(keys::CAT_COLLECTION, spec.name.as_bytes()), serde_json::to_vec(&meta).unwrap());
        self.commit(txn)?;
        self.catalog.write().insert_collection(meta.clone());
        if let Some(embed) = &meta.embed {
            // vectors written by the embedding runner get an ANN index right away
            let has_vector = self.catalog.read().indexes_of(meta.id).iter().any(|i| matches!(&i.kind, IndexKind::Vector { path, .. } if *path == embed.into));
            if !has_vector {
                self.create_index(
                    &meta.name,
                    IndexSpec { name: None, kind: IndexKind::Vector { path: embed.into.clone(), dims: None, metric: "cosine".into() } },
                )?;
            }
        }
        Ok(meta)
    }

    pub fn ensure_collection(&self, name: &str) -> Result<CollectionMeta> {
        let full = Self::qualify(None, name)?;
        if let Some(c) = self.catalog.read().by_name.get(&full) {
            return Ok(c.clone());
        }
        match self.create_collection(CollectionSpec::new(&full)) {
            Ok(c) => Ok(c),
            Err(EngineError::CollectionExists(_)) | Err(EngineError::Conflict(_)) => self.resolve_collection(&full),
            Err(e) => Err(e),
        }
    }

    pub fn resolve_collection(&self, name: &str) -> Result<CollectionMeta> {
        let full = Self::qualify(None, name)?;
        self.catalog.read().collection(&full).cloned()
    }

    pub fn drop_collection(&self, name: &str) -> Result<()> {
        let coll = self.resolve_collection(name)?;
        let indexes: Vec<IndexMeta> = self.catalog.read().indexes_of(coll.id).into_iter().cloned().collect();
        // delete data in chunks
        loop {
            let mut txn = self.begin();
            let lo = keys::doc_prefix(coll.id);
            let entries = txn.scan(&self.store, &lo, &keys::prefix_end(&lo))?;
            if entries.is_empty() {
                break;
            }
            for (k, v) in entries.into_iter().take(2000) {
                let id = keys::doc_id_from_key(&k).ok_or_else(|| EngineError::Other("bad doc key".into()))?;
                let (_, doc) = decode_doc_value(&v)?;
                self.write_doc(&mut txn, &coll, &id, Some(&doc), None, "delete")?;
            }
            self.commit(txn)?;
        }
        let mut txn = self.begin();
        txn.delete(keys::catalog(keys::CAT_COLLECTION, coll.name.as_bytes()));
        for ix in &indexes {
            txn.delete(keys::catalog(keys::CAT_INDEX, &ix.id.to_be_bytes()));
        }
        let lo = keys::shape_prefix(coll.id);
        for (k, _) in txn.scan(&self.store, &lo, &keys::prefix_end(&lo))? {
            txn.delete(k);
        }
        if coll.mergeable {
            // Forget the collection's CRDT state and its sync op log, so a
            // collection recreated under the same name starts clean for replicas.
            let mut meta_lo = vec![keys::P_CRDT_META];
            meta_lo.extend_from_slice(&coll.id.to_be_bytes());
            for (k, _) in txn.scan(&self.store, &meta_lo, &keys::prefix_end(&meta_lo))? {
                txn.delete(k);
            }
            let lo = vec![keys::P_OPLOG];
            for (k, v) in txn.scan(&self.store, &lo, &keys::prefix_end(&lo))? {
                let belongs = mcv::decode(&v).ok().and_then(|val| Op::from_value(&val).ok()).map(|op| op.collection == coll.name).unwrap_or(false);
                if belongs {
                    txn.delete(k);
                }
            }
        }
        self.commit(txn)?;
        let mut cat = self.catalog.write();
        cat.remove_collection(coll.id);
        for ix in indexes {
            self.vectors.write().remove(&ix.id);
        }
        Ok(())
    }

    pub fn list_collections(&self) -> Vec<CollectionMeta> {
        self.catalog.read().by_name.values().cloned().collect()
    }

    pub fn create_index(&self, coll_name: &str, spec: IndexSpec) -> Result<IndexMeta> {
        let coll = self.resolve_collection(coll_name)?;
        let name = spec.name.unwrap_or_else(|| {
            let paths = match &spec.kind {
                IndexKind::Path { paths, .. } | IndexKind::Text { paths } => paths.join("_"),
                IndexKind::Vector { path, .. } | IndexKind::Geo { path } => path.clone(),
            };
            let kind = match &spec.kind {
                IndexKind::Path { .. } => "idx",
                IndexKind::Text { .. } => "text",
                IndexKind::Vector { .. } => "vec",
                IndexKind::Geo { .. } => "geo",
            };
            format!("{kind}_{paths}")
        });
        if let Some(existing) = self.catalog.read().find_index(coll.id, &name) {
            if existing.kind == spec.kind {
                return Ok(existing.clone());
            }
            return Err(EngineError::bad(format!("index {name} exists with a different definition")));
        }
        let id = self.alloc_index_id()?;
        let meta = IndexMeta { id, name: name.clone(), collection: coll.id, kind: spec.kind };
        // make it visible first so concurrent writers maintain it, then backfill
        let mut txn = self.begin();
        txn.put(keys::catalog(keys::CAT_INDEX, &id.to_be_bytes()), serde_json::to_vec(&meta).unwrap());
        self.commit(txn)?;
        self.catalog.write().insert_index(meta.clone());
        if let IndexKind::Vector { .. } = meta.kind {
            self.vectors.write().insert(id, Arc::new(VectorIndex::new(meta.clone())));
        }
        // backfill: one streaming pass at a pinned snapshot, committed in chunks
        let snap_ts = self.hlc.now();
        let _pin = self.store.snapshot(snap_ts);
        let lo = keys::doc_prefix(coll.id);
        let hi = keys::prefix_end(&lo);
        let mut it = self.store.scan(&lo, &hi, snap_ts)?;
        let mut txn = self.begin();
        let mut in_chunk = 0usize;
        let mut dup: Option<EngineError> = None;
        while let Some(e) = it.next_entry()? {
            let id = keys::doc_id_from_key(&e.key).ok_or_else(|| EngineError::Other("bad doc key".into()))?;
            let (_, doc) = decode_doc_value(&e.value)?;
            if let Err(err) = self.index_doc(&mut txn, &coll, &meta, &id, None, Some(&doc)) {
                dup = Some(err);
                break;
            }
            in_chunk += 1;
            if in_chunk >= 5000 {
                self.commit(txn)?;
                txn = self.begin();
                in_chunk = 0;
            }
        }
        let commit_result = if dup.is_none() { self.commit(txn).err() } else { None };
        if let Some(err) = dup.or(commit_result) {
            if let EngineError::Duplicate { .. } = err {
                self.drop_index(coll_name, &name)?;
            }
            return Err(err);
        }
        Ok(meta)
    }

    pub fn drop_index(&self, coll_name: &str, name: &str) -> Result<()> {
        let coll = self.resolve_collection(coll_name)?;
        let ix = self.catalog.read().find_index(coll.id, name).cloned().ok_or_else(|| EngineError::NoIndex(name.to_string()))?;
        let mut txn = self.begin();
        txn.delete(keys::catalog(keys::CAT_INDEX, &ix.id.to_be_bytes()));
        for prefix in [keys::index_prefix(ix.id), keys::text_prefix(ix.id)] {
            for (k, _) in txn.scan(&self.store, &prefix, &keys::prefix_end(&prefix))? {
                txn.delete(k);
            }
        }
        let mut lp = vec![keys::P_TEXT_LEN];
        lp.extend_from_slice(&ix.id.to_be_bytes());
        for (k, _) in txn.scan(&self.store, &lp, &keys::prefix_end(&lp))? {
            txn.delete(k);
        }
        for suffix in *b"nl" {
            let mut sk = keys::text_stats_key(ix.id);
            sk.push(suffix);
            txn.delete(sk);
        }
        self.commit(txn)?;
        self.catalog.write().remove_index(ix.id);
        self.vectors.write().remove(&ix.id);
        Ok(())
    }

    pub fn list_indexes(&self, coll: &str) -> Result<Vec<IndexMeta>> {
        let c = self.resolve_collection(coll)?;
        Ok(self.catalog.read().indexes_of(c.id).into_iter().cloned().collect())
    }

    fn intern_shape(&self, txn: &mut Txn, coll: u32, doc: &Document) -> Result<u32> {
        let shape = Shape::of(doc);
        let fp = shape.fingerprint();
        if let Some(id) = self.catalog.read().shape_id(coll, fp) {
            return Ok(id);
        }
        let _g = self.meta_lock.lock();
        if let Some(id) = self.catalog.read().shape_id(coll, fp) {
            return Ok(id);
        }
        let id = {
            let mut cat = self.catalog.write();
            let id = cat.meta.next_shape_id.max(1);
            cat.meta.next_shape_id = id + 1;
            cat.insert_shape(coll, fp, ShapeEntry { id, shape: shape.clone() });
            id
        };
        self.save_meta()?;
        txn.put(keys::shape_key(coll, fp), serde_json::to_vec(&ShapeEntry { id, shape }).unwrap());
        Ok(id)
    }

    // ------------------------------------------------------------- documents

    pub fn get_doc(&self, txn: &mut Txn, coll: &CollectionMeta, id: &Value) -> Result<Option<Document>> {
        self.check_age(txn, coll)?;
        match txn.get(&self.store, &keys::doc_key(coll.id, id))? {
            Some(v) => Ok(Some(decode_doc_value(&v)?.1)),
            None => Ok(None),
        }
    }

    fn validate(&self, coll: &CollectionMeta, doc: &Document) -> Result<()> {
        if let Some(schema) = &coll.validation {
            let errs = crate::schema::validate(schema, &Value::Map(doc.clone()));
            if !errs.is_empty() {
                return Err(EngineError::Validation(errs.join("; ")));
            }
        }
        Ok(())
    }

    /// Maintain one index for a document transition old -> new.
    fn index_doc(&self, txn: &mut Txn, coll: &CollectionMeta, ix: &IndexMeta, id: &Value, old: Option<&Document>, new: Option<&Document>) -> Result<()> {
        match &ix.kind {
            IndexKind::Path { unique, .. } => {
                let old_keys = old.map(|d| index::path_index_keys(ix, &Value::Map(d.clone()), id)).transpose()?.unwrap_or_default();
                let new_keys = new.map(|d| index::path_index_keys(ix, &Value::Map(d.clone()), id)).transpose()?.unwrap_or_default();
                for (_, k) in &old_keys {
                    if !new_keys.iter().any(|(_, nk)| nk == k) {
                        txn.delete(k.clone());
                    }
                }
                for (vals, k) in &new_keys {
                    if *unique && !vals.iter().all(|v| v.is_null()) {
                        let lo = keys::index_lookup_prefix(ix.id, vals);
                        for (ek, _) in txn.scan(&self.store, &lo, &keys::prefix_end(&lo))? {
                            if let Some(other) = keys::index_entry_id(&ek, vals.len()) {
                                if compare(&other, id) != std::cmp::Ordering::Equal {
                                    return Err(EngineError::Duplicate { index: ix.name.clone(), value: json::to_string(&Value::Array(vals.clone())) });
                                }
                            }
                        }
                    }
                    txn.put(k.clone(), Vec::new());
                }
            }
            IndexKind::Text { paths } => {
                let (old_tf, old_len) = old.map(|d| text::term_freqs(&Value::Map(d.clone()), paths)).unwrap_or_default();
                let (new_tf, new_len) = new.map(|d| text::term_freqs(&Value::Map(d.clone()), paths)).unwrap_or_default();
                for term in old_tf.keys() {
                    if !new_tf.contains_key(term) {
                        txn.delete(keys::text_key(ix.id, term, id));
                    }
                }
                for (term, tf) in &new_tf {
                    // posting value: [tf u32 LE][doc_len u32 LE]; older stores hold tf as a
                    // u64 whose high half is zero and fall back to the length key.
                    let mut pv = (*tf).to_le_bytes().to_vec();
                    pv.extend_from_slice(&new_len.to_le_bytes());
                    txn.put(keys::text_key(ix.id, term, id), pv);
                }
                let mut nk = keys::text_stats_key(ix.id);
                nk.push(b'n');
                let mut lk = keys::text_stats_key(ix.id);
                lk.push(b'l');
                let had = old.map(|_| old_len > 0).unwrap_or(false);
                let has = new.map(|_| new_len > 0).unwrap_or(false);
                if had != has {
                    txn.add(nk, if has { 1 } else { -1 });
                }
                if old_len != new_len {
                    txn.add(lk, new_len as i64 - old_len as i64);
                }
                if has {
                    txn.put(keys::text_len_key(ix.id, id), (new_len as i64).to_le_bytes().to_vec());
                } else if had {
                    txn.delete(keys::text_len_key(ix.id, id));
                }
            }
            IndexKind::Vector { path, dims, .. } => {
                let p = Path::parse(path)?;
                let v = new.and_then(|d| p.get(&Value::Map(d.clone())).and_then(|v| v.to_vector()));
                if let (Some(v), Some(d)) = (&v, dims) {
                    if v.len() != *d {
                        return Err(EngineError::Validation(format!("vector at {path} has {} dims, index expects {d}", v.len())));
                    }
                }
                txn.vector_updates.push((ix.id, id.clone(), v));
            }
            IndexKind::Geo { path } => {
                let p = Path::parse(path)?;
                let cells_of = |d: Option<&Document>| -> Vec<String> {
                    let Some(d) = d else { return Vec::new() };
                    let root = Value::Map(d.clone());
                    let mut vals = Vec::new();
                    p.get_all(&root, &mut vals);
                    let mut cells: Vec<String> = Vec::new();
                    for v in vals {
                        let geoms: Vec<mmdb_types::Geometry> = match v {
                            Value::Array(a) if filter::geo_of(v).is_none() => a.iter().filter_map(filter::geo_of).collect(),
                            other => filter::geo_of(other).into_iter().collect(),
                        };
                        for g in geoms {
                            cells.extend(crate::geo_index::doc_cells(&g));
                        }
                    }
                    cells.sort();
                    cells.dedup();
                    cells
                };
                let old_cells = cells_of(old);
                let new_cells = cells_of(new);
                for c in &old_cells {
                    if !new_cells.contains(c) {
                        txn.delete(keys::index_key(ix.id, &[Value::Text(c.clone())], id));
                    }
                }
                for c in &new_cells {
                    txn.put(keys::index_key(ix.id, &[Value::Text(c.clone())], id), Vec::new());
                }
            }
        }
        let _ = coll;
        Ok(())
    }

    /// The single write path for a document transition.
    fn write_doc(&self, txn: &mut Txn, coll: &CollectionMeta, id: &Value, old: Option<&Document>, new: Option<&Document>, op: &'static str) -> Result<()> {
        let indexes: Vec<IndexMeta> = self.catalog.read().indexes_of(coll.id).into_iter().cloned().collect();
        for ix in &indexes {
            self.index_doc(txn, coll, ix, id, old, new)?;
        }
        // adjacency (refs)
        let old_refs = old.map(|d| index::refs_in(&Value::Map(d.clone()))).unwrap_or_default();
        let new_refs = new.map(|d| index::refs_in(&Value::Map(d.clone()))).unwrap_or_default();
        // An unqualified ref collection means "the same database as this document".
        let cat = self.catalog.read();
        let target = |r: &mmdb_types::Ref| Self::qualify(Some(coll.database()), &r.collection).ok().and_then(|full| cat.by_name.get(&full).cloned());
        for (path, r) in &old_refs {
            if !new_refs.contains(&(path.clone(), r.clone())) {
                if let Some(tc) = target(r) {
                    txn.delete(keys::adj_key(tc.id, &r.id, coll.id, path, id));
                }
            }
        }
        for (path, r) in &new_refs {
            if let Some(tc) = target(r) {
                txn.put(keys::adj_key(tc.id, &r.id, coll.id, path, id), Vec::new());
            }
        }
        drop(cat);
        // blob references
        let old_blobs = old.map(|d| index::blobs_in(&Value::Map(d.clone()))).unwrap_or_default();
        let new_blobs = new.map(|d| index::blobs_in(&Value::Map(d.clone()))).unwrap_or_default();
        for h in &old_blobs {
            if !new_blobs.contains(h) {
                txn.add(keys::blob_ref_key(h), -1);
            }
        }
        for h in &new_blobs {
            if !old_blobs.contains(h) {
                txn.add(keys::blob_ref_key(h), 1);
            }
        }
        // ttl
        if let Some(ttl) = &coll.ttl {
            let p = Path::parse(&ttl.path)?;
            let exp = |d: &Document| p.get(&Value::Map(d.clone())).and_then(|v| if let Value::Timestamp(t) = v { Some(t + ttl.after_ns) } else { None });
            let oe = old.and_then(exp);
            let ne = new.and_then(exp);
            if oe != ne {
                if let Some(e) = oe {
                    txn.delete(keys::ttl_key(coll.id, e, id));
                }
                if let Some(e) = ne {
                    txn.put(keys::ttl_key(coll.id, e, id), Vec::new());
                }
            }
        }
        // the document itself
        match new {
            Some(d) => {
                let shape = self.intern_shape(txn, coll.id, d)?;
                txn.put(keys::doc_key(coll.id, id), encode_doc_value(shape, d));
            }
            None => txn.delete(keys::doc_key(coll.id, id)),
        }
        txn.events.push(ChangeEvent { collection: coll.id, collection_name: coll.name.clone(), id: id.clone(), op, doc: new.cloned() });
        if !txn.touched.contains(&coll.id) {
            txn.touched.push(coll.id);
        }
        Ok(())
    }

    fn normalize_id(&self, coll: &CollectionMeta, mut doc: Document) -> Result<(Value, Document)> {
        if let Some(ts_spec) = &coll.timeseries {
            let p = Path::parse(&ts_spec.time_field)?;
            let root = Value::Map(doc.clone());
            let ts = match p.get(&root) {
                Some(Value::Timestamp(t)) => *t,
                Some(other) => {
                    return Err(EngineError::Validation(format!(
                        "timeseries field '{}' must be a timestamp, got {}",
                        ts_spec.time_field,
                        other.type_tag().name()
                    )))
                }
                None => return Err(EngineError::Validation(format!("timeseries document is missing its time field '{}'", ts_spec.time_field))),
            };
            if !doc.contains_key("_id") {
                // [timestamp, uuid7]: memcomparable order is time order
                let id = Value::Array(vec![Value::Timestamp(ts), new_id()]);
                doc.insert("_id".into(), id.clone());
                return Ok((id, doc));
            }
        }
        let id = match doc.get("_id") {
            Some(v) => v.clone(),
            None => {
                let id = new_id();
                doc.insert("_id".into(), id.clone());
                id
            }
        };
        Ok((id, doc))
    }

    pub fn insert_doc(&self, txn: &mut Txn, coll: &CollectionMeta, doc: Document) -> Result<Value> {
        let (id, doc) = self.normalize_id(coll, doc)?;
        self.validate(coll, &doc)?;
        if coll.mergeable {
            self.record_ops(txn, coll, &id, vec![OpKind::Insert { doc: doc.clone() }])?;
            return Ok(id);
        }
        if self.get_doc(txn, coll, &id)?.is_some() {
            return Err(EngineError::Duplicate { index: "_id".into(), value: json::to_string(&id) });
        }
        self.write_doc(txn, coll, &id, None, Some(&doc), "insert")?;
        Ok(id)
    }

    pub fn replace_doc(&self, txn: &mut Txn, coll: &CollectionMeta, id: &Value, mut doc: Document) -> Result<()> {
        doc.insert("_id".into(), id.clone());
        self.validate(coll, &doc)?;
        if coll.mergeable {
            // replace = delete fields no longer present + set the rest
            let old = self.get_doc(txn, coll, id)?.unwrap_or_default();
            let mut ops = Vec::new();
            for k in old.keys() {
                if k != "_id" && !doc.contains_key(k) {
                    ops.push(OpKind::Unset { path: k.clone() });
                }
            }
            ops.push(OpKind::Insert { doc: doc.clone() });
            return self.record_ops(txn, coll, id, ops);
        }
        let old = self.get_doc(txn, coll, id)?;
        let op = if old.is_some() { "update" } else { "insert" };
        self.write_doc(txn, coll, id, old.as_ref(), Some(&doc), op)
    }

    pub fn delete_doc(&self, txn: &mut Txn, coll: &CollectionMeta, id: &Value) -> Result<bool> {
        if coll.mergeable {
            if self.get_doc(txn, coll, id)?.is_none() {
                return Ok(false);
            }
            self.record_ops(txn, coll, id, vec![OpKind::Delete])?;
            return Ok(true);
        }
        match self.get_doc(txn, coll, id)? {
            Some(old) => {
                self.write_doc(txn, coll, id, Some(&old), None, "delete")?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    fn fetch_candidates(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document) -> Result<Vec<Document>> {
        self.fetch_candidates_with(txn, coll, filter, None)
    }

    /// `needed`: when given, a full scan decodes only these top-level fields
    /// (plus `_id`) from each stored document.
    fn fetch_candidates_with(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document, needed: Option<&[String]>) -> Result<Vec<Document>> {
        let plan = planner::plan(self, txn, coll, filter)?;
        let mut out = Vec::new();
        match plan {
            Plan::Ids { ids, scores, .. } => {
                for (i, id) in ids.iter().enumerate() {
                    if let Some(d) = self.get_doc(txn, coll, id)? {
                        let root = Value::Map(d);
                        if filter::matches(filter, &root)? {
                            let Value::Map(mut d) = root else { unreachable!() };
                            if let Some(s) = &scores {
                                d.insert("_score".into(), Value::Float(s[i]));
                            }
                            out.push(d);
                        }
                    }
                }
            }
            Plan::Scan => {
                let lo = keys::doc_prefix(coll.id);
                let hi = keys::prefix_end(&lo);
                let has_text = filter.contains_key("$text");
                // Phase 1 fields: what the filter needs. Phase 2: the projection's fields or everything.
                let mut probe_set = std::collections::BTreeSet::new();
                let probe: Option<Vec<String>> =
                    if !has_text && !filter.is_empty() && filter_top_fields(filter, &mut probe_set) { Some(probe_set.into_iter().collect()) } else { None };
                let partial: Option<Vec<String>> = needed.filter(|_| !has_text).map(|n| {
                    let mut v: Vec<String> = n.to_vec();
                    if !v.iter().any(|f| f == "_id") {
                        v.push("_id".into());
                    }
                    v
                });
                let cat = self.catalog.read();
                let mut err: Option<EngineError> = None;
                txn.scan_stream(&self.store, &lo, &hi, |_, v| {
                    let mut step = || -> Result<()> {
                        let shape_id = u32::from_le_bytes(v[..4].try_into().unwrap());
                        let width = cat.shapes_by_id.get(&shape_id).map(|s| s.fields.len()).unwrap_or(usize::MAX);
                        // phase 1: match on the filter's fields only when that is cheaper than a full decode
                        let mut full: Option<Document> = None;
                        if let Some(pf) = &probe {
                            if width > pf.len() * 2 {
                                let probe_doc = Value::Map(decode_doc_fields(v, pf)?);
                                if !filter::matches(filter, &probe_doc)? {
                                    return Ok(());
                                }
                            } else {
                                let d = decode_doc_value(v)?.1;
                                let root = Value::Map(d);
                                if !filter::matches(filter, &root)? {
                                    return Ok(());
                                }
                                let Value::Map(d) = root else { unreachable!() };
                                full = Some(d);
                            }
                        }
                        // phase 2: produce the document (partially when a projection allows it)
                        let mut d = match (full, &partial) {
                            (Some(d), Some(fields)) if width > fields.len() * 2 => {
                                let mut keep = Document::new();
                                for f in fields {
                                    if let Some(x) = d.get(f) {
                                        keep.insert(f.clone(), x.clone());
                                    }
                                }
                                keep
                            }
                            (Some(d), _) => d,
                            (None, Some(fields)) if width > fields.len() * 2 && probe.is_some() => decode_doc_fields(v, fields)?,
                            (None, _) => {
                                let d = decode_doc_value(v)?.1;
                                if probe.is_none() {
                                    let root = Value::Map(d);
                                    if !filter::matches(filter, &root)? {
                                        return Ok(());
                                    }
                                    let Value::Map(d) = root else { unreachable!() };
                                    d
                                } else {
                                    d
                                }
                            }
                        };
                        if has_text {
                            d.insert("_score".into(), Value::Float(1.0));
                        }
                        out.push(d);
                        Ok(())
                    };
                    match step() {
                        Ok(()) => Ok(true),
                        Err(e) => {
                            err = Some(e);
                            Ok(false)
                        }
                    }
                })?;
                if let Some(e) = err {
                    return Err(e);
                }
            }
        }
        Ok(out)
    }

    pub fn find_docs(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document, opts: &FindOpts) -> Result<Vec<Document>> {
        self.check_age(txn, coll)?;
        // Projection pushdown: with a plain inclusive projection we only need
        // the projected, filtered and sorted top-level fields.
        let needed: Option<Vec<String>> = opts.projection.as_ref().and_then(|p| {
            let mut set = std::collections::BTreeSet::new();
            for (k, v) in p {
                match v {
                    Value::Int(i) if *i != 0 => {}
                    Value::Bool(true) => {}
                    Value::Int(0) | Value::Bool(false) if k == "_id" => continue,
                    _ => return None, // exclusion or computed projection: need everything
                }
                set.insert(k.split(['.', '[']).next().unwrap_or(k).to_string());
            }
            if !filter_top_fields(filter, &mut set) {
                return None;
            }
            if let Some(sort) = &opts.sort {
                for k in sort.keys() {
                    set.insert(k.trim_start_matches('$').split(['.', '[']).next().unwrap_or(k).to_string());
                }
            }
            Some(set.into_iter().collect())
        });
        let mut docs = self.fetch_candidates_with(txn, coll, filter, needed.as_deref())?;
        if let Some(sort) = &opts.sort {
            sort_docs(&mut docs, sort)?;
        }
        if opts.skip > 0 {
            docs = docs.into_iter().skip(opts.skip).collect();
        }
        if let Some(l) = opts.limit {
            docs.truncate(l);
        }
        if let Some(p) = &opts.projection {
            docs = docs.iter().map(|d| apply_projection(d, p)).collect::<Result<_>>()?;
        }
        Ok(docs)
    }

    pub fn count_docs(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document) -> Result<u64> {
        if filter.is_empty() {
            let lo = keys::doc_prefix(coll.id);
            return Ok(txn.count_range(&self.store, &lo, &keys::prefix_end(&lo))? as u64);
        }
        let mut set = std::collections::BTreeSet::new();
        let needed: Option<Vec<String>> = if filter_top_fields(filter, &mut set) { Some(set.into_iter().collect()) } else { None };
        Ok(self.fetch_candidates_with(txn, coll, filter, needed.as_deref())?.len() as u64)
    }

    pub fn update_docs(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document, update: &Document, opts: &UpdateOpts) -> Result<UpdateResult> {
        let mut res = UpdateResult::default();
        let mut targets = self.fetch_candidates(txn, coll, filter)?;
        if !opts.multi {
            targets.truncate(1);
        }
        let is_ops = crate::update::is_operator_update(update);
        if targets.is_empty() && opts.upsert {
            let mut seed = if is_ops { crate::update::seed_from_filter(filter) } else { update.clone() };
            if is_ops {
                let mut root = Value::Map(std::mem::take(&mut seed));
                crate::update::apply(&mut root, update)?;
                crate::update::apply_set_on_insert(&mut root, update)?;
                seed = root.as_map().cloned().unwrap_or_default();
            }
            if let Some(Value::Map(_)) = seed.get("_id") {}
            let id = self.insert_doc(txn, coll, seed)?;
            res.upserted_id = Some(id.clone());
            if opts.return_docs {
                if let Some(d) = self.get_doc(txn, coll, &id)? {
                    res.docs.push(d);
                }
            }
            return Ok(res);
        }
        for old in targets {
            res.matched += 1;
            let id = old.get("_id").cloned().ok_or_else(|| EngineError::Other("document without _id".into()))?;
            let mut old_clean = old.clone();
            old_clean.remove("_score");
            let mut root = Value::Map(old_clean.clone());
            let changes = if is_ops {
                crate::update::apply(&mut root, update)?
            } else {
                let mut repl = update.clone();
                repl.insert("_id".into(), id.clone());
                root = Value::Map(repl);
                Vec::new()
            };
            let new_doc = root.as_map().cloned().unwrap_or_default();
            if new_doc == old_clean {
                if opts.return_docs {
                    res.docs.push(new_doc);
                }
                continue;
            }
            self.validate(coll, &new_doc)?;
            if coll.mergeable {
                let ops = if is_ops { ops_from_update(update, &changes, &old_clean)? } else { replace_ops(&old_clean, &new_doc) };
                self.record_ops(txn, coll, &id, ops)?;
            } else {
                self.write_doc(txn, coll, &id, Some(&old_clean), Some(&new_doc), "update")?;
            }
            res.modified += 1;
            if opts.return_docs {
                res.docs.push(self.get_doc(txn, coll, &id)?.unwrap_or(new_doc));
            }
        }
        Ok(res)
    }

    pub fn delete_docs(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document, multi: bool) -> Result<u64> {
        let mut targets = self.fetch_candidates(txn, coll, filter)?;
        if !multi {
            targets.truncate(1);
        }
        let mut n = 0;
        for d in targets {
            let id = d.get("_id").cloned().ok_or_else(|| EngineError::Other("document without _id".into()))?;
            if self.delete_doc(txn, coll, &id)? {
                n += 1;
            }
        }
        Ok(n)
    }

    pub fn scan_docs(
        &self,
        txn: &mut Txn,
        coll: &CollectionMeta,
        from: Option<&Value>,
        to: Option<&Value>,
        limit: usize,
        reverse: bool,
    ) -> Result<Vec<(Value, Document)>> {
        self.check_age(txn, coll)?;
        let prefix = keys::doc_prefix(coll.id);
        let lo = from.map(|v| keys::doc_key(coll.id, v)).unwrap_or_else(|| prefix.clone());
        let hi = to.map(|v| keys::doc_key(coll.id, v)).unwrap_or_else(|| keys::prefix_end(&prefix));
        let mut out = Vec::new();
        if reverse {
            // reverse order needs the range; keep only the last `limit` entries
            let mut ring: std::collections::VecDeque<(Vec<u8>, Vec<u8>)> = std::collections::VecDeque::new();
            txn.scan_stream(&self.store, &lo, &hi, |k, v| {
                ring.push_back((k.to_vec(), v.to_vec()));
                if ring.len() > limit {
                    ring.pop_front();
                }
                Ok(true)
            })?;
            for (k, v) in ring.into_iter().rev() {
                let id = keys::doc_id_from_key(&k).ok_or_else(|| EngineError::Other("bad doc key".into()))?;
                out.push((id, decode_doc_value(&v)?.1));
            }
            return Ok(out);
        }
        let mut err = None;
        txn.scan_stream(&self.store, &lo, &hi, |k, v| {
            if out.len() >= limit {
                return Ok(false);
            }
            match (keys::doc_id_from_key(k).ok_or_else(|| EngineError::Other("bad doc key".into())), decode_doc_value(v)) {
                (Ok(id), Ok((_, d))) => {
                    out.push((id, d));
                    Ok(true)
                }
                (Err(e), _) | (_, Err(e)) => {
                    err = Some(e);
                    Ok(false)
                }
            }
        })?;
        if let Some(e) = err {
            return Err(e);
        }
        Ok(out)
    }

    pub fn candidates(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document) -> Result<Plan> {
        planner::plan(self, txn, coll, filter)
    }

    pub fn adjacency_in(&self, txn: &mut Txn, coll: &CollectionMeta, id: &Value) -> Result<Vec<(String, String, Value)>> {
        let lo = keys::adj_prefix(coll.id, id);
        let entries = txn.scan(&self.store, &lo, &keys::prefix_end(&lo))?;
        let cat = self.catalog.read();
        let mut out = Vec::new();
        for (k, _) in entries {
            if let Some((sc, path, sid)) = keys::adj_decode(&k) {
                if let Some(c) = cat.collection_by_id(sc) {
                    out.push((c.name.clone(), path, sid));
                }
            }
        }
        Ok(out)
    }

    pub fn text_search(&self, txn: &mut Txn, coll: &CollectionMeta, query: &TextQuery, limit: usize) -> Result<Vec<(Value, f64)>> {
        let ix = self.catalog.read().indexes_of(coll.id).into_iter().find(|i| matches!(i.kind, IndexKind::Text { .. })).cloned();
        if let Some(ix) = ix {
            return self.text_search_index(txn, &ix, query, limit);
        }
        // naive: scan and rank by term frequency
        let lo = keys::doc_prefix(coll.id);
        let mut out = Vec::new();
        for (_, v) in txn.scan(&self.store, &lo, &keys::prefix_end(&lo))? {
            let (_, d) = decode_doc_value(&v)?;
            let txt = text::all_text(&Value::Map(d.clone()));
            if query.matches_text(&txt) {
                let toks = text::tokenize(&txt);
                let score = query.terms.iter().map(|t| toks.iter().filter(|x| *x == t).count() as f64).sum::<f64>() / (toks.len().max(1) as f64).sqrt();
                if let Some(id) = d.get("_id") {
                    out.push((id.clone(), score));
                }
            }
        }
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        out.truncate(limit);
        Ok(out)
    }

    pub fn text_search_index(&self, txn: &mut Txn, ix: &IndexMeta, query: &TextQuery, limit: usize) -> Result<Vec<(Value, f64)>> {
        let IndexKind::Text { paths } = &ix.kind else { return Err(EngineError::bad("not a text index")) };
        if query.terms.is_empty() {
            return Ok(Vec::new());
        }
        let mut nk = keys::text_stats_key(ix.id);
        nk.push(b'n');
        let mut lk = keys::text_stats_key(ix.id);
        lk.push(b'l');
        let n_docs = txn.get_counter(&self.store, &nk)?.max(0) as u64;
        let total_len = txn.get_counter(&self.store, &lk)?.max(0) as u64;
        let bm = Bm25::new(n_docs, total_len);

        // posting value decoding (new [tf u32][len u32] or old tf u64)
        fn decode_posting(v: &[u8]) -> (u32, Option<u32>) {
            if v.len() >= 8 {
                let tf = u32::from_le_bytes(v[..4].try_into().unwrap());
                let hi = u32::from_le_bytes(v[4..8].try_into().unwrap());
                if hi == 0 {
                    (tf, None)
                } else {
                    (tf, Some(hi))
                }
            } else {
                (1, None)
            }
        }
        let doc_len = |txn: &mut Txn, id: &Value, from_posting: Option<u32>| -> Result<u32> {
            match from_posting {
                Some(l) => Ok(l),
                None => Ok(txn.get(&self.store, &keys::text_len_key(ix.id, id))?.map(|b| counter_value(&b) as u32).unwrap_or(1)),
            }
        };

        // pass 1: document frequency per term (no allocation per posting)
        let mut dfs: Vec<(usize, u64)> = Vec::with_capacity(query.terms.len());
        for (ti, term) in query.terms.iter().enumerate() {
            let lo = keys::text_term_prefix(ix.id, term);
            let df = txn.count_range(&self.store, &lo, &keys::prefix_end(&lo))? as u64;
            if df == 0 {
                return Ok(Vec::new()); // AND semantics: a missing term empties the result
            }
            dfs.push((ti, df));
        }
        dfs.sort_by_key(|(_, df)| *df);
        let (rare_ti, rare_df) = dfs[0];

        // pass 2: candidates from the rarest term
        struct Cand {
            id: Value,
            score: f64,
            len: Option<u32>,
        }
        let mut cands: Vec<Cand> = Vec::with_capacity(rare_df as usize);
        {
            let lo = keys::text_term_prefix(ix.id, &query.terms[rare_ti]);
            txn.scan_stream(&self.store, &lo, &keys::prefix_end(&lo), |k, v| {
                if let Some(id) = keys::index_entry_id(k, 1) {
                    let (tf, len) = decode_posting(v);
                    cands.push(Cand { id, score: tf as f64, len });
                }
                Ok(true)
            })?;
        }
        // resolve lengths and turn tf into BM25 for the rarest term
        for c in cands.iter_mut() {
            let dl = doc_len(txn, &c.id, c.len)?;
            c.len = Some(dl);
            c.score = bm.score(c.score as u32, rare_df, dl);
        }
        // remaining terms: probe per candidate when the candidate set is small,
        // otherwise merge-intersect with the term's posting list
        for &(ti, df) in &dfs[1..] {
            let term = &query.terms[ti];
            if cands.len() < 2000 {
                let mut kept = Vec::with_capacity(cands.len());
                for mut c in cands {
                    if let Some(v) = txn.get(&self.store, &keys::text_key(ix.id, term, &c.id))? {
                        let (tf, _) = decode_posting(&v);
                        c.score += bm.score(tf, df, c.len.unwrap_or(1));
                        kept.push(c);
                    }
                }
                cands = kept;
            } else {
                let mut by_key: HashMap<Vec<u8>, usize> = HashMap::with_capacity(cands.len());
                for (i, c) in cands.iter().enumerate() {
                    by_key.insert(mmdb_types::key::encode(&c.id), i);
                }
                let mut hit = vec![false; cands.len()];
                let lo = keys::text_term_prefix(ix.id, term);
                let mut adds: Vec<(usize, u32)> = Vec::new();
                txn.scan_stream(&self.store, &lo, &keys::prefix_end(&lo), |k, v| {
                    if let Some((_, id)) = keys::index_entry_values(k, 0) {
                        if let Some(&i) = by_key.get(&mmdb_types::key::encode(&id)) {
                            hit[i] = true;
                            adds.push((i, decode_posting(v).0));
                        }
                    }
                    Ok(true)
                })?;
                for (i, tf) in adds {
                    let dl = cands[i].len.unwrap_or(1);
                    cands[i].score += bm.score(tf, df, dl);
                }
                let mut kept = Vec::with_capacity(cands.len());
                for (i, c) in cands.into_iter().enumerate() {
                    if hit[i] {
                        kept.push(c);
                    }
                }
                cands = kept;
            }
            if cands.is_empty() {
                return Ok(Vec::new());
            }
        }
        cands.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| compare(&a.id, &b.id)));

        // phrases and exclusions need the text itself: check the top candidates only
        if !query.phrases.is_empty() || !query.excluded.is_empty() {
            let coll = self.catalog.read().collection_by_id(ix.collection).cloned();
            let Some(coll) = coll else { return Ok(Vec::new()) };
            let mut out: Vec<(Value, f64)> = Vec::new();
            let budget = limit.saturating_mul(4).max(limit).min(cands.len());
            for c in cands.iter().take(budget) {
                if let Some(d) = self.get_doc(txn, &coll, &c.id)? {
                    let root = Value::Map(d);
                    let mut txt = String::new();
                    for p in paths {
                        if let Ok(path) = Path::parse(p) {
                            let mut vals = Vec::new();
                            path.get_all(&root, &mut vals);
                            for v in vals {
                                txt.push_str(&text::all_text(v));
                                txt.push(' ');
                            }
                        }
                    }
                    if query.matches_text(&txt) {
                        out.push((c.id.clone(), c.score));
                        if out.len() >= limit {
                            break;
                        }
                    }
                }
            }
            return Ok(out);
        }
        cands.truncate(limit);
        Ok(cands.into_iter().map(|c| (c.id, c.score)).collect())
    }

    fn vector_index_for(&self, txn: &mut Txn, coll: &CollectionMeta, path: &str) -> Result<Option<Arc<VectorIndex>>> {
        let ix = self.catalog.read().indexes_of(coll.id).into_iter().find(|i| matches!(&i.kind, IndexKind::Vector { path: p, .. } if p == path)).cloned();
        let Some(ix) = ix else { return Ok(None) };
        let vi = {
            let mut vecs = self.vectors.write();
            vecs.entry(ix.id).or_insert_with(|| Arc::new(VectorIndex::new(ix.clone()))).clone()
        };
        if !vi.is_built() {
            let p = Path::parse(path)?;
            let lo = keys::doc_prefix(coll.id);
            let mut it = self.store.scan(&lo, &keys::prefix_end(&lo), txn.ts)?;
            while let Some(e) = it.next_entry()? {
                let (_, d) = decode_doc_value(&e.value)?;
                let root = Value::Map(d);
                if let (Some(id), Some(vec)) = (root.as_map().and_then(|m| m.get("_id")), p.get(&root).and_then(|v| v.to_vector())) {
                    vi.upsert(id, Some(vec));
                }
            }
            vi.mark_built();
        }
        Ok(Some(vi))
    }

    pub fn vector_search(&self, txn: &mut Txn, coll: &CollectionMeta, path: &str, q: &[f32], k: usize, filter: Option<&Document>) -> Result<Vec<(Value, f32)>> {
        self.check_age(txn, coll)?;
        if let Some(vi) = self.vector_index_for(txn, coll, path)? {
            let allowed: Option<std::collections::HashSet<Vec<u8>>> = match filter {
                Some(f) if !f.is_empty() => {
                    Some(self.fetch_candidates(txn, coll, f)?.iter().filter_map(|d| d.get("_id")).map(mmdb_types::key::encode).collect())
                }
                _ => None,
            };
            let res = match &allowed {
                Some(set) => vi.search(q, k, Some(&|id: &Value| set.contains(&mmdb_types::key::encode(id)))),
                None => vi.search(q, k, None),
            };
            return Ok(res);
        }
        // brute force
        let p = Path::parse(path)?;
        let docs = self.fetch_candidates(txn, coll, filter.cloned().as_ref().unwrap_or(&Document::new()))?;
        let mut out: Vec<(Value, f32)> = docs
            .iter()
            .filter_map(|d| {
                let v = p.get(&Value::Map(d.clone())).and_then(|v| v.to_vector())?;
                if v.len() != q.len() {
                    return None;
                }
                Some((d.get("_id")?.clone(), crate::hnsw::distance("cosine", q, &v)))
            })
            .collect();
        out.sort_by(|a, b| a.1.total_cmp(&b.1));
        out.truncate(k);
        Ok(out)
    }

    // ------------------------------------------------- time travel & introspection

    pub fn history(&self, coll_name: &str, id: &Value, limit: usize) -> Result<Vec<(u64, Option<Document>)>> {
        let coll = self.resolve_collection(coll_name)?;
        let versions = self.store.versions(&keys::doc_key(coll.id, id))?;
        let mut out = Vec::new();
        for (ts, v) in versions.into_iter().take(limit) {
            out.push((ts, v.map(|b| decode_doc_value(&b).map(|x| x.1)).transpose()?));
        }
        Ok(out)
    }

    pub fn shapes(&self, coll_name: &str) -> Result<Value> {
        let coll = self.resolve_collection(coll_name)?;
        let mut txn = self.begin();
        let lo = keys::doc_prefix(coll.id);
        let mut counts: BTreeMap<u32, u64> = BTreeMap::new();
        let mut total = 0u64;
        for (_, v) in txn.scan(&self.store, &lo, &keys::prefix_end(&lo))? {
            let shape = u32::from_le_bytes(v[..4].try_into().unwrap());
            *counts.entry(shape).or_default() += 1;
            total += 1;
        }
        let cat = self.catalog.read();
        let mut shapes = Vec::new();
        let mut stats = mmdb_types::shape::ShapeStats::default();
        for (sid, n) in &counts {
            if let Some(shape) = cat.shapes_by_id.get(sid) {
                stats.add(shape, *n);
                let mut m = Document::new();
                m.insert("id".into(), Value::Int(*sid as i64));
                m.insert("count".into(), Value::Int(*n as i64));
                m.insert(
                    "fields".into(),
                    Value::Array(
                        shape
                            .fields
                            .iter()
                            .map(|f| {
                                Value::Map(Document::from([
                                    ("path".to_string(), Value::Text(f.path.clone())),
                                    ("type".to_string(), Value::Text(f.ty.name().to_string())),
                                ]))
                            })
                            .collect(),
                    ),
                );
                shapes.push(Value::Map(m));
            }
        }
        let mut paths = Document::new();
        for (p, tys) in &stats.paths {
            paths.insert(p.clone(), Value::Map(tys.iter().map(|(t, n)| (t.name().to_string(), Value::Int(*n as i64))).collect()));
        }
        let mut out = Document::new();
        out.insert("collection".into(), Value::Text(coll.name.clone()));
        out.insert("documents".into(), Value::Int(total as i64));
        out.insert("shapes".into(), Value::Array(shapes));
        out.insert("paths".into(), Value::Map(paths));
        Ok(Value::Map(out))
    }

    /// Statistics for a time-series collection: count, time range, bytes
    /// and the number of granularity buckets that hold data.
    pub fn timeseries_stats(&self, coll_name: &str) -> Result<Value> {
        let coll = self.resolve_collection(coll_name)?;
        let ts_spec = coll.timeseries.clone().ok_or_else(|| EngineError::bad(format!("{coll_name} is not a timeseries collection")))?;
        let p = Path::parse(&ts_spec.time_field)?;
        let gran = ts_spec.granularity_ns();
        let mut txn = self.begin();
        let lo = keys::doc_prefix(coll.id);
        let mut count = 0i64;
        let mut bytes = 0i64;
        let mut min_ts: Option<i64> = None;
        let mut max_ts: Option<i64> = None;
        let mut buckets: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
        let mut series: std::collections::BTreeSet<Vec<u8>> = std::collections::BTreeSet::new();
        let meta_path = ts_spec.meta_field.as_deref().map(Path::parse).transpose()?;
        for (k, v) in txn.scan(&self.store, &lo, &keys::prefix_end(&lo))? {
            count += 1;
            bytes += (k.len() + v.len()) as i64;
            let (_, d) = decode_doc_value(&v)?;
            let root = Value::Map(d);
            if let Some(Value::Timestamp(t)) = p.get(&root) {
                min_ts = Some(min_ts.map_or(*t, |m| m.min(*t)));
                max_ts = Some(max_ts.map_or(*t, |m| m.max(*t)));
                buckets.insert(time::bucket(*t, gran));
            }
            if let Some(mp) = &meta_path {
                if let Some(mv) = mp.get(&root) {
                    series.insert(mmdb_types::key::encode(mv));
                }
            }
        }
        let mut m = Document::new();
        m.insert("collection".into(), Value::Text(coll.name.clone()));
        m.insert("timeField".into(), Value::Text(ts_spec.time_field.clone()));
        m.insert("granularity".into(), Value::Text(ts_spec.granularity.clone()));
        m.insert("documents".into(), Value::Int(count));
        m.insert("approxBytes".into(), Value::Int(bytes));
        m.insert("from".into(), min_ts.map(Value::Timestamp).unwrap_or(Value::Null));
        m.insert("to".into(), max_ts.map(Value::Timestamp).unwrap_or(Value::Null));
        m.insert("buckets".into(), Value::Int(buckets.len() as i64));
        if meta_path.is_some() {
            m.insert("series".into(), Value::Int(series.len() as i64));
        }
        m.insert("retention".into(), ts_spec.retention_ns.map(Value::Duration).unwrap_or(Value::Null));
        Ok(Value::Map(m))
    }

    pub fn changes_since(&self, ts: u64, coll: Option<&str>, limit: usize) -> Result<Vec<Change>> {
        let lo = keys::change_from(ts.saturating_add(1));
        let hi = keys::prefix_end(&keys::change_prefix());
        let mut it = self.store.scan(&lo, &hi, Ts::MAX)?;
        let mut out = Vec::new();
        while let Some(e) = it.next_entry()? {
            let Some((cts, _cid, id)) = keys::change_decode(&e.key) else { continue };
            if let Some(c) = decode_change(cts, id, &e.value) {
                if coll.map(|n| n == c.collection).unwrap_or(true) {
                    out.push(c);
                    if out.len() >= limit {
                        break;
                    }
                }
            }
        }
        Ok(out)
    }

    pub fn explain(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document) -> Result<Value> {
        let plan = planner::plan(self, txn, coll, filter)?;
        let mut m = Document::new();
        m.insert("collection".into(), Value::Text(coll.name.clone()));
        m.insert("plan".into(), Value::Text(plan.describe()));
        m.insert("indexes".into(), Value::Array(self.catalog.read().indexes_of(coll.id).into_iter().map(value_from_json).collect()));
        Ok(Value::Map(m))
    }

    // ----------------------------------------------------------------- blobs

    pub fn put_blob(&self, data: &[u8]) -> Result<Value> {
        let (hash, len) = self.store.blobs().put(data)?;
        Ok(Value::Blob { hash, len })
    }
    pub fn put_blob_stream(&self, r: &mut dyn std::io::Read) -> Result<Value> {
        let mut r = r;
        let (hash, len) = self.store.blobs().put_stream(&mut r)?;
        Ok(Value::Blob { hash, len })
    }
    pub fn get_blob(&self, hash: &[u8; 32]) -> Result<Vec<u8>> {
        self.store.blobs().get(hash).map_err(|e| match e {
            mmdb_kernel::KernelError::BlobNotFound => EngineError::BlobNotFound,
            other => other.into(),
        })
    }
    pub fn open_blob(&self, hash: &[u8; 32]) -> Result<std::fs::File> {
        self.store.blobs().open_read(hash).map_err(|e| match e {
            mmdb_kernel::KernelError::BlobNotFound => EngineError::BlobNotFound,
            other => other.into(),
        })
    }

    // ------------------------------------------------------------------ live

    fn run_request_fresh(&self, request: &Value) -> Result<Vec<Document>> {
        let mut txn = self.begin();
        let v = crate::request::execute_in(self, &mut txn, request)?;
        let docs = v.as_map().and_then(|m| m.get("docs")).and_then(|d| d.as_array()).cloned().unwrap_or_default();
        Ok(docs.into_iter().filter_map(|d| d.as_map().cloned()).collect())
    }

    pub fn live_register(&self, name: &str, request: Value, persist: bool) -> Result<Value> {
        let lp = {
            let mut lives = self.live.write();
            lives.entry(name.to_string()).or_insert_with(|| Arc::new(Mutex::new(LivePipeline::new(name, request.clone(), persist)))).clone()
        };
        if !self.catalog.read().live.contains_key(name) {
            let lm = LiveMeta { name: name.to_string(), request: json::to_json(&request), persist, created_ns: time::now_nanos() };
            let mut txn = self.begin();
            txn.put(keys::catalog(keys::CAT_LIVE, name.as_bytes()), serde_json::to_vec(&lm).unwrap());
            self.commit(txn)?;
            self.catalog.write().live.insert(name.to_string(), lm);
        }
        let (_, _) = self.live_poll(name)?;
        let docs = lp.lock().snapshot();
        let mut m = Document::new();
        m.insert("name".into(), Value::Text(name.to_string()));
        m.insert("docs".into(), Value::Array(docs.into_iter().map(Value::Map).collect()));
        Ok(Value::Map(m))
    }

    pub fn live_poll(&self, name: &str) -> Result<(u64, Vec<Delta>)> {
        let lp = self.live.read().get(name).cloned().ok_or(EngineError::NotFound)?;
        let gen_now = self.notifier.generation();
        let (request, needs) = {
            let g = lp.lock();
            (g.request.clone(), !g.initialised || g.refreshed_at_gen < gen_now)
        };
        if !needs {
            let g = lp.lock();
            return Ok((g.generation, Vec::new()));
        }
        let fresh = self.run_request_fresh(&request)?;
        let (generation, deltas, persist) = {
            let mut g = lp.lock();
            let deltas = g.absorb(fresh);
            g.refreshed_at_gen = gen_now;
            (g.generation, deltas, g.persist)
        };
        if persist && !deltas.is_empty() {
            let coll = self.ensure_collection(&format!("{LIVE_PERSIST_PREFIX}{name}"))?;
            let mut txn = self.begin();
            for d in &deltas {
                let id = Value::Text(d.key.clone());
                match &d.doc {
                    Some(doc) => {
                        let mut doc = doc.clone();
                        doc.insert("_id".into(), id.clone());
                        self.replace_doc(&mut txn, &coll, &id, doc)?;
                    }
                    None => {
                        self.delete_doc(&mut txn, &coll, &id)?;
                    }
                }
            }
            // avoid re-triggering ourselves forever: persisted writes bump the
            // generation, but the next poll will find no changes and stop.
            self.commit(txn)?;
        }
        Ok((generation, deltas))
    }

    pub fn live_snapshot(&self, name: &str) -> Result<Vec<Document>> {
        let lp = self.live.read().get(name).cloned().ok_or(EngineError::NotFound)?;
        let _ = self.live_poll(name)?;
        let g = lp.lock();
        Ok(g.snapshot())
    }

    pub fn live_list(&self) -> Vec<Value> {
        self.catalog.read().live.values().map(value_from_json).collect()
    }

    pub fn live_drop(&self, name: &str) -> Result<()> {
        self.live.write().remove(name).ok_or(EngineError::NotFound)?;
        let mut txn = self.begin();
        txn.delete(keys::catalog(keys::CAT_LIVE, name.as_bytes()));
        self.commit(txn)?;
        self.catalog.write().live.remove(name);
        Ok(())
    }

    // ------------------------------------------------------------------ sync

    fn record_ops(&self, txn: &mut Txn, coll: &CollectionMeta, id: &Value, kinds: Vec<OpKind>) -> Result<()> {
        // provisional application for read-your-writes; re-derived at commit
        let provisional = Stamp { hlc: self.hlc.now(), actor: self.actor };
        let ops: Vec<Op> = kinds
            .into_iter()
            .enumerate()
            .map(|(i, kind)| Op { stamp: provisional, seq: i as u32, collection: coll.name.clone(), doc_id: id.clone(), kind })
            .collect();
        txn.track_mergeable = true;
        let r = self.apply_ops_to_txn(txn, coll, id, &ops, false);
        txn.track_mergeable = false;
        r?;
        txn.crdt_ops.extend(ops);
        Ok(())
    }

    /// Apply ops for one document using the transaction's view.
    fn apply_ops_to_txn(&self, txn: &mut Txn, coll: &CollectionMeta, id: &Value, ops: &[Op], log: bool) -> Result<bool> {
        let old = self.get_doc(txn, coll, id)?;
        let mut meta = match txn.get(&self.store, &keys::crdt_meta_key(coll.id, id))? {
            Some(b) => Meta::from_bytes(&b)?,
            None => Meta::default(),
        };
        let mut doc = old.clone().unwrap_or_default();
        doc.remove("_id");
        let mut changed = false;
        for op in ops {
            changed |= crdt::apply(&mut doc, &mut meta, op)?;
            if log {
                txn.put(keys::oplog_key(&op.stamp.actor, op.stamp.hlc, op.seq), mcv::encode(&op.to_value()));
            }
        }
        if !changed {
            return Ok(false);
        }
        txn.put(keys::crdt_meta_key(coll.id, id), meta.to_bytes());
        if meta.is_deleted() {
            if let Some(o) = &old {
                self.write_doc(txn, coll, id, Some(o), None, "delete")?;
            }
        } else {
            doc.insert("_id".into(), id.clone());
            let op = if old.is_some() { "update" } else { "insert" };
            self.write_doc(txn, coll, id, old.as_ref(), Some(&doc), op)?;
        }
        Ok(true)
    }

    /// At commit: apply stamped ops against the latest state (not the snapshot).
    fn apply_ops_latest(&self, txn: &mut Txn, ops: &[Op], local: bool) -> Result<()> {
        // Group by (collection, id) preserving order.
        let mut groups: Vec<((String, Vec<u8>), Vec<&Op>)> = Vec::new();
        for op in ops {
            let key = (op.collection.clone(), mmdb_types::key::encode(&op.doc_id));
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, v)) => v.push(op),
                None => groups.push((key, vec![op])),
            }
        }
        // Reads must see the latest committed state, so temporarily lift the snapshot.
        let saved_ts = txn.ts;
        txn.ts = Ts::MAX;
        let mut result = Ok(());
        for ((coll_name, _), group) in groups {
            let coll = match self.resolve_collection(&coll_name) {
                Ok(c) => c,
                Err(e) => {
                    result = Err(e);
                    break;
                }
            };
            let id = group[0].doc_id.clone();
            let owned: Vec<Op> = group.into_iter().cloned().collect();
            if let Err(e) = self.apply_ops_to_txn(txn, &coll, &id, &owned, true) {
                result = Err(e);
                break;
            }
        }
        txn.ts = saved_ts;
        result?;
        // clock
        let mut per_actor: BTreeMap<[u8; 16], u64> = BTreeMap::new();
        for op in ops {
            let e = per_actor.entry(op.stamp.actor).or_insert(0);
            *e = (*e).max(op.stamp.hlc);
        }
        for (actor, hlc_max) in per_actor {
            let k = keys::catalog(keys::CAT_META, format!("clock:{}", hex::encode(actor)).as_bytes());
            txn.put(k, (hlc_max as i64).to_le_bytes().to_vec());
        }
        let _ = local;
        Ok(())
    }

    pub fn clock(&self) -> Result<Clock> {
        let lo = keys::catalog(keys::CAT_META, b"clock:");
        let mut c = Clock::new();
        for e in self.store.scan(&lo, &keys::prefix_end(&lo), Ts::MAX)?.collect_all()? {
            let actor = String::from_utf8_lossy(&e.key[lo.len()..]).to_string();
            c.insert(actor, counter_value(&e.value) as u64);
        }
        Ok(c)
    }

    pub fn ops_since(&self, since: &Clock, collections: Option<&[String]>, filter: Option<&Document>, limit: usize) -> Result<Vec<Op>> {
        let clock = self.clock()?;
        let mut out = Vec::new();
        let mut txn = self.begin();
        for (actor_hex, have) in &clock {
            let from = since.get(actor_hex).copied().unwrap_or(0);
            if *have <= from {
                continue;
            }
            let actor: [u8; 16] = match hex::decode(actor_hex).ok().and_then(|b| b.try_into().ok()) {
                Some(a) => a,
                None => continue,
            };
            let lo = keys::oplog_from(&actor, from);
            let hi = keys::prefix_end(&keys::oplog_actor_prefix(&actor));
            let mut it = self.store.scan(&lo, &hi, Ts::MAX)?;
            while let Some(e) = it.next_entry()? {
                let op = Op::from_value(&mcv::decode(&e.value)?)?;
                if let Some(cs) = collections {
                    if !cs.contains(&op.collection) {
                        continue;
                    }
                }
                if let Some(f) = filter {
                    if !matches!(op.kind, OpKind::Delete) {
                        if let Ok(coll) = self.resolve_collection(&op.collection) {
                            let keep = match self.get_doc(&mut txn, &coll, &op.doc_id)? {
                                Some(d) => filter::matches(f, &Value::Map(d))?,
                                None => false,
                            };
                            if !keep {
                                continue;
                            }
                        }
                    }
                }
                out.push(op);
                if out.len() >= limit {
                    return Ok(out);
                }
            }
        }
        Ok(out)
    }

    pub fn apply_remote_ops(&self, ops: &[Op]) -> Result<usize> {
        let _g = self.sync_lock.lock();
        let clock = self.clock()?;
        let mut fresh: Vec<Op> = Vec::new();
        for op in ops {
            let have = clock.get(&hex::encode(op.stamp.actor)).copied().unwrap_or(0);
            if op.stamp.hlc <= have || op.stamp.actor == self.actor {
                continue;
            }
            self.hlc.observe(op.stamp.hlc);
            fresh.push(op.clone());
        }
        if fresh.is_empty() {
            return Ok(0);
        }
        fresh.sort_by(|a, b| a.stamp.cmp(&b.stamp).then(a.seq.cmp(&b.seq)));
        for op in &fresh {
            if !self.catalog.read().by_name.contains_key(&op.collection) {
                let mut spec = CollectionSpec::new(&op.collection);
                spec.mergeable = true;
                let _ = self.create_collection(spec);
            }
        }
        let n = fresh.len();
        for attempt in 0..5 {
            let mut txn = self.begin();
            self.apply_ops_latest(&mut txn, &fresh, false)?;
            match self.commit(txn) {
                Ok(_) => return Ok(n),
                Err(EngineError::Conflict(_)) if attempt < 4 => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(n)
    }

    // ----------------------------------------------------------- maintenance

    pub fn maintenance(&self) -> Result<Value> {
        let now = time::now_nanos();
        let mut expired = 0u64;
        let colls = self.list_collections();
        for coll in &colls {
            if coll.ttl.is_none() {
                continue;
            }
            let lo = keys::ttl_prefix(coll.id);
            let hi = keys::ttl_key(coll.id, now, &Value::Null);
            let mut txn = self.begin();
            let entries = txn.scan(&self.store, &lo, &hi)?;
            for (k, _) in entries.into_iter().take(1000) {
                if let Some((_, id)) = keys::ttl_decode(&k) {
                    if self.delete_doc(&mut txn, coll, &id)? {
                        expired += 1;
                    }
                    txn.delete(k);
                }
            }
            self.commit(txn)?;
        }
        // time-series retention: ids sort by time, so this is one key range
        let mut retention_deleted = 0u64;
        for coll in &colls {
            let Some(ts) = &coll.timeseries else { continue };
            let Some(ret) = ts.retention_ns else { continue };
            let cutoff = now - ret;
            loop {
                let mut txn = self.begin();
                let lo = keys::doc_prefix(coll.id);
                let hi = keys::doc_key(coll.id, &Value::Array(vec![Value::Timestamp(cutoff)]));
                let entries = txn.scan(&self.store, &lo, &hi)?;
                if entries.is_empty() {
                    break;
                }
                let n = entries.len().min(2000);
                for (k, v) in entries.into_iter().take(n) {
                    let id = keys::doc_id_from_key(&k).ok_or_else(|| EngineError::Other("bad doc key".into()))?;
                    let (_, old) = decode_doc_value(&v)?;
                    self.write_doc(&mut txn, coll, &id, Some(&old), None, "delete")?;
                    retention_deleted += 1;
                }
                self.commit(txn)?;
            }
        }
        let mut trimmed = 0u64;
        {
            let cutoff = hlc::from_nanos(now - self.opts.cdc_retention_ns);
            let lo = keys::change_prefix();
            let hi = keys::change_from(cutoff);
            let mut txn = self.begin();
            for (k, _) in txn.scan(&self.store, &lo, &hi)?.into_iter().take(5000) {
                txn.delete(k);
                trimmed += 1;
            }
            self.commit(txn)?;
        }
        let mut oplog_trimmed = 0u64;
        {
            let cutoff = hlc::from_nanos(now - self.opts.oplog_retention_ns);
            let mut txn = self.begin();
            for actor_hex in self.clock()?.keys() {
                if let Some(actor) = hex::decode(actor_hex).ok().and_then(|b| <[u8; 16]>::try_from(b).ok()) {
                    let lo = keys::oplog_actor_prefix(&actor);
                    let hi = keys::oplog_from(&actor, cutoff);
                    for (k, _) in txn.scan(&self.store, &lo, &hi)?.into_iter().take(5000) {
                        txn.delete(k);
                        oplog_trimmed += 1;
                    }
                }
            }
            self.commit(txn)?;
        }
        // unreferenced blobs
        let mut blobs_removed = 0u64;
        for h in self.store.blobs().list()? {
            let refs = self.store.get(&keys::blob_ref_key(&h), Ts::MAX)?.map(|e| counter_value(&e.value)).unwrap_or(0);
            if refs <= 0 {
                let age_ok = self
                    .store
                    .blobs()
                    .open_read(&h)
                    .and_then(|f| f.metadata().map_err(Into::into))
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .map(|t| t.elapsed().map(|d| d.as_secs() > 3600).unwrap_or(false))
                    .unwrap_or(false);
                if age_ok {
                    self.store.blobs().delete(&h)?;
                    blobs_removed += 1;
                }
            }
        }
        let mut m = Document::new();
        m.insert("expired".into(), Value::Int(expired as i64));
        m.insert("retentionDeleted".into(), Value::Int(retention_deleted as i64));
        m.insert("changesTrimmed".into(), Value::Int(trimmed as i64));
        m.insert("oplogTrimmed".into(), Value::Int(oplog_trimmed as i64));
        m.insert("blobsRemoved".into(), Value::Int(blobs_removed as i64));
        Ok(Value::Map(m))
    }

    pub fn stats(&self) -> Value {
        let s = self.store.stats();
        let mut m = json::from_json(&serde_json::to_value(&s).unwrap_or_default()).unwrap_or(Value::Null).as_map().cloned().unwrap_or_default();
        let cat = self.catalog.read();
        m.insert("collections".into(), Value::Int(cat.by_name.len() as i64));
        m.insert("indexes".into(), Value::Int(cat.indexes.len() as i64));
        m.insert("livePipelines".into(), Value::Int(cat.live.len() as i64));
        m.insert("actor".into(), Value::Text(hex::encode(self.actor)));
        m.insert("version".into(), Value::Text(VERSION.into()));
        m.insert("hlc".into(), Value::Int(self.hlc.last() as i64));
        let mut ai = Document::new();
        match self.ai() {
            Some(p) => {
                ai.insert("askProvider".into(), Value::Text(p.name()));
                ai.insert("embedProvider".into(), Value::Text(p.embed_name()));
                ai.insert("dims".into(), Value::Int(p.embed_dims() as i64));
                ai.insert("askAvailable".into(), Value::Bool(p.ask_available()));
                ai.insert("askProviders".into(), Value::Array(p.ask_providers()));
            }
            None => {
                ai.insert("askProvider".into(), Value::Null);
                ai.insert("embedProvider".into(), Value::Null);
                ai.insert("dims".into(), Value::Int(0));
                ai.insert("askAvailable".into(), Value::Bool(false));
                ai.insert("askProviders".into(), Value::Array(Vec::new()));
            }
        }
        m.insert("ai".into(), Value::Map(ai));
        Value::Map(m)
    }

    pub fn verify(&self) -> Result<Vec<String>> {
        Ok(self.store.verify()?)
    }
    pub fn backup_to(&self, dest: &FsPath) -> Result<()> {
        Ok(self.store.backup_to(dest)?)
    }
    pub fn flush(&self) -> Result<()> {
        Ok(self.store.flush()?)
    }
}

/// Translate update operators into CRDT ops. Operators without a CRDT
/// counterpart become `Set` of the resulting value.
fn ops_from_update(update: &Document, changes: &[(String, Option<Value>)], old: &Document) -> Result<Vec<OpKind>> {
    let mut ops = Vec::new();
    let mut covered: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (op, arg) in update {
        let Some(fields) = arg.as_map() else { continue };
        for (path, v) in fields {
            match op.as_str() {
                "$inc" => {
                    if let Some(d) = v.as_f64() {
                        ops.push(OpKind::Inc { path: path.clone(), delta: d });
                        covered.insert(path.clone());
                    }
                }
                "$addToSet" => {
                    let items = match v {
                        Value::Map(m) if m.contains_key("$each") => m.get("$each").and_then(|e| e.as_array()).cloned().unwrap_or_default(),
                        other => vec![other.clone()],
                    };
                    for it in items {
                        ops.push(OpKind::AddToSet { path: path.clone(), elem: it });
                    }
                    covered.insert(path.clone());
                }
                "$pull" if !matches!(v, Value::Map(_)) => {
                    ops.push(OpKind::RemoveFromSet { path: path.clone(), elem: v.clone() });
                    covered.insert(path.clone());
                }
                "$pullAll" => {
                    for it in v.as_array().cloned().unwrap_or_default() {
                        ops.push(OpKind::RemoveFromSet { path: path.clone(), elem: it });
                    }
                    covered.insert(path.clone());
                }
                "$unset" => {
                    ops.push(OpKind::Unset { path: path.clone() });
                    covered.insert(path.clone());
                }
                _ => {}
            }
        }
    }
    for (path, nv) in changes {
        if covered.contains(path) {
            continue;
        }
        match nv {
            Some(v) => ops.push(OpKind::Set { path: path.clone(), value: v.clone() }),
            None => ops.push(OpKind::Unset { path: path.clone() }),
        }
    }
    let _ = old;
    Ok(ops)
}

fn replace_ops(old: &Document, new: &Document) -> Vec<OpKind> {
    let mut ops = Vec::new();
    for k in old.keys() {
        if k != "_id" && !new.contains_key(k) {
            ops.push(OpKind::Unset { path: k.clone() });
        }
    }
    for (k, v) in new {
        if k != "_id" && old.get(k) != Some(v) {
            ops.push(OpKind::Set { path: k.clone(), value: v.clone() });
        }
    }
    ops
}

// ------------------------------------------------------------ projections & sort

pub fn apply_projection(doc: &Document, proj: &Document) -> Result<Document> {
    if proj.is_empty() {
        return Ok(doc.clone());
    }
    let root = Value::Map(doc.clone());
    let vars = Vars::new();
    let mut inclusive: Option<bool> = None;
    let mut computed: Vec<(&String, &Value)> = Vec::new();
    let mut plain: Vec<(&String, bool)> = Vec::new();
    let mut id_excluded = false;
    for (k, v) in proj {
        let flag = match v {
            Value::Int(0) | Value::Bool(false) => Some(false),
            Value::Int(_) | Value::Bool(true) => Some(true),
            Value::Float(f) => Some(*f != 0.0),
            _ => None,
        };
        match flag {
            Some(false) if k == "_id" => id_excluded = true,
            Some(f) => {
                if let Some(prev) = inclusive {
                    if prev != f && k != "_id" {
                        return Err(EngineError::bad("cannot mix inclusion and exclusion in a projection"));
                    }
                }
                inclusive = Some(f);
                plain.push((k, f));
            }
            None => computed.push((k, v)),
        }
    }
    let include_mode = inclusive.unwrap_or(true) || !computed.is_empty();
    let mut out = Value::Map(Document::new());
    if include_mode && inclusive != Some(false) {
        if !id_excluded {
            if let Some(id) = doc.get("_id") {
                out.as_map_mut().unwrap().insert("_id".into(), id.clone());
            }
        }
        for (k, _) in &plain {
            let p = Path::parse(k)?;
            if let Some(v) = p.get(&root) {
                p.set(&mut out, v.clone())?;
            }
        }
    } else {
        out = root.clone();
        for (k, _) in &plain {
            Path::parse(k)?.remove(&mut out);
        }
        if id_excluded {
            out.as_map_mut().unwrap().remove("_id");
        }
    }
    for (k, e) in computed {
        let v = if let Value::Map(m) = e {
            if m.len() == 1 && m.contains_key("$meta") {
                root.as_map().and_then(|r| r.get("_score")).cloned().unwrap_or(Value::Null)
            } else {
                expr::eval(e, &root, &vars)?
            }
        } else {
            expr::eval(e, &root, &vars)?
        };
        Path::parse(k)?.set(&mut out, v)?;
    }
    Ok(out.as_map().cloned().unwrap_or_default())
}

pub fn sort_docs(docs: &mut [Document], sort: &Document) -> Result<()> {
    let keys: Vec<(Path, bool)> = sort
        .iter()
        .map(|(k, v)| {
            let desc = match v {
                Value::Int(i) => *i < 0,
                Value::Float(f) => *f < 0.0,
                Value::Text(s) => s == "desc",
                Value::Map(m) => m.contains_key("$meta"), // text score: descending
                _ => false,
            };
            let path = if k == "$score" { "_score".to_string() } else { k.clone() };
            Ok((Path::parse(&path)?, desc))
        })
        .collect::<Result<_>>()?;
    docs.sort_by(|a, b| {
        let (ra, rb) = (Value::Map(a.clone()), Value::Map(b.clone()));
        for (p, desc) in &keys {
            let x = p.get(&ra).unwrap_or(&Value::Null);
            let y = p.get(&rb).unwrap_or(&Value::Null);
            let c = if *desc { compare(y, x) } else { compare(x, y) };
            if c != std::cmp::Ordering::Equal {
                return c;
            }
        }
        std::cmp::Ordering::Equal
    });
    Ok(())
}

#[allow(dead_code)]
fn _unused(_: TypeTag, _: Durability) {}
