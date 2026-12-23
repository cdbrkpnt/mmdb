//! Catalog: collections, indexes, shapes and engine metadata. Persisted in
//! the kernel's catalog key space, cached in memory.

use std::collections::{BTreeMap, HashMap};

use mmdb_types::Shape;
use serde::{Deserialize, Serialize};

use crate::error::{EngineError, Result};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
pub enum KeyMode {
    /// Documents keyed by `_id` (any value; generated UUIDv7 text if absent).
    #[default]
    Id,
    /// Key-value mode: keys are arbitrary bytes or text, values are documents or scalars.
    Bytes,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TtlSpec {
    /// Path of a timestamp field.
    pub path: String,
    /// Nanoseconds after that timestamp at which the document expires.
    pub after_ns: i64,
}

/// Time-series collection settings.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TimeseriesSpec {
    /// Path of the timestamp every document must carry.
    pub time_field: String,
    /// Optional path of the series tags (used as the default `$downsample` partition).
    #[serde(default)]
    pub meta_field: Option<String>,
    /// Bucket size used by `timeseries stats`: "seconds" | "minutes" | "hours".
    #[serde(default = "default_granularity")]
    pub granularity: String,
    /// Documents older than this (by time field) are deleted by maintenance.
    #[serde(default)]
    pub retention_ns: Option<i64>,
}

pub fn default_granularity() -> String {
    "seconds".into()
}

impl TimeseriesSpec {
    pub fn granularity_ns(&self) -> i64 {
        match self.granularity.as_str() {
            "hours" => 3_600_000_000_000,
            "minutes" => 60_000_000_000,
            _ => 1_000_000_000,
        }
    }
}

/// Automatic embedding of text fields into a vector field, maintained by
/// the background embedding runner (`ai::start_embedding_runner`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct EmbedSpec {
    /// Paths whose text is concatenated and embedded.
    pub paths: Vec<String>,
    /// Path that receives the vector (default "embedding").
    #[serde(default = "default_embed_into")]
    pub into: String,
    /// Provider name; "default" uses the engine's configured provider.
    #[serde(default = "default_embed_provider")]
    pub provider: String,
}

pub fn default_embed_into() -> String {
    "embedding".into()
}
pub fn default_embed_provider() -> String {
    "default".into()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CollectionMeta {
    pub id: u32,
    pub name: String,
    #[serde(default)]
    pub key: KeyMode,
    /// JSON Schema (subset) enforced on write.
    #[serde(default)]
    pub validation: Option<serde_json::Value>,
    /// Time-travel history window in nanoseconds; 0 keeps only the latest.
    #[serde(default = "default_history")]
    pub history_ns: i64,
    #[serde(default)]
    pub ttl: Option<TtlSpec>,
    /// Documents are CRDTs and the collection takes part in sync.
    #[serde(default)]
    pub mergeable: bool,
    /// Present for time-series collections.
    #[serde(default)]
    pub timeseries: Option<TimeseriesSpec>,
    /// Automatic embeddings of text paths into a vector field.
    #[serde(default)]
    pub embed: Option<EmbedSpec>,
    #[serde(default)]
    pub created_ns: i64,
}

impl CollectionMeta {
    /// Database part of the full name (`shop` for `shop.orders`).
    pub fn database(&self) -> &str {
        split_name(&self.name).0
    }
    /// Collection part of the full name (`orders` for `shop.orders`).
    pub fn short_name(&self) -> &str {
        split_name(&self.name).1
    }
}

/// Split a full collection name into (database, collection). A name
/// without a dot belongs to the `default` database.
pub fn split_name(full: &str) -> (&str, &str) {
    match full.split_once('.') {
        Some((db, c)) => (db, c),
        None => (DEFAULT_DB, full),
    }
}

pub const DEFAULT_DB: &str = "default";
pub const SYSTEM_DB: &str = "_system";

pub fn default_history() -> i64 {
    7 * 86_400 * 1_000_000_000
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum IndexKind {
    Path {
        paths: Vec<String>,
        #[serde(default)]
        unique: bool,
        #[serde(default)]
        sparse: bool,
    },
    Text {
        paths: Vec<String>,
    },
    Vector {
        path: String,
        #[serde(default)]
        dims: Option<usize>,
        #[serde(default = "default_metric")]
        metric: String,
    },
    Geo {
        path: String,
    },
}

fn default_metric() -> String {
    "cosine".into()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct IndexMeta {
    pub id: u32,
    pub name: String,
    pub collection: u32,
    #[serde(flatten)]
    pub kind: IndexKind,
}

impl IndexMeta {
    pub fn paths(&self) -> Vec<&str> {
        match &self.kind {
            IndexKind::Path { paths, .. } | IndexKind::Text { paths } => paths.iter().map(|s| s.as_str()).collect(),
            IndexKind::Vector { path, .. } | IndexKind::Geo { path } => vec![path.as_str()],
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShapeEntry {
    pub id: u32,
    pub shape: Shape,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LiveMeta {
    pub name: String,
    pub request: serde_json::Value,
    pub persist: bool,
    pub created_ns: i64,
}

/// Engine-level metadata stored in the kernel manifest.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct EngineMeta {
    pub next_collection_id: u32,
    pub next_index_id: u32,
    pub next_shape_id: u32,
    /// This store's CRDT actor id (hex of 16 bytes).
    pub actor: String,
}

#[derive(Default)]
pub struct Catalog {
    pub by_name: BTreeMap<String, CollectionMeta>,
    pub by_id: HashMap<u32, CollectionMeta>,
    pub indexes: HashMap<u32, IndexMeta>,
    /// collection id -> index ids
    pub coll_indexes: HashMap<u32, Vec<u32>>,
    /// collection id -> (fingerprint -> shape)
    pub shapes: HashMap<u32, HashMap<u64, ShapeEntry>>,
    pub shapes_by_id: HashMap<u32, Shape>,
    pub live: BTreeMap<String, LiveMeta>,
    pub meta: EngineMeta,
}

impl Catalog {
    pub fn collection(&self, name: &str) -> Result<&CollectionMeta> {
        self.by_name.get(name).ok_or_else(|| EngineError::NoCollection(name.to_string()))
    }
    pub fn collection_by_id(&self, id: u32) -> Option<&CollectionMeta> {
        self.by_id.get(&id)
    }
    pub fn insert_collection(&mut self, c: CollectionMeta) {
        self.by_id.insert(c.id, c.clone());
        self.by_name.insert(c.name.clone(), c);
    }
    pub fn remove_collection(&mut self, id: u32) {
        if let Some(c) = self.by_id.remove(&id) {
            self.by_name.remove(&c.name);
        }
        if let Some(ixs) = self.coll_indexes.remove(&id) {
            for ix in ixs {
                self.indexes.remove(&ix);
            }
        }
        self.shapes.remove(&id);
    }
    pub fn insert_index(&mut self, ix: IndexMeta) {
        self.coll_indexes.entry(ix.collection).or_default().push(ix.id);
        self.indexes.insert(ix.id, ix);
    }
    pub fn remove_index(&mut self, id: u32) -> Option<IndexMeta> {
        let ix = self.indexes.remove(&id)?;
        if let Some(v) = self.coll_indexes.get_mut(&ix.collection) {
            v.retain(|x| *x != id);
        }
        Some(ix)
    }
    pub fn indexes_of(&self, coll: u32) -> Vec<&IndexMeta> {
        self.coll_indexes.get(&coll).map(|v| v.iter().filter_map(|i| self.indexes.get(i)).collect()).unwrap_or_default()
    }
    pub fn find_index(&self, coll: u32, name: &str) -> Option<&IndexMeta> {
        self.indexes_of(coll).into_iter().find(|i| i.name == name)
    }
    pub fn insert_shape(&mut self, coll: u32, fp: u64, entry: ShapeEntry) {
        self.shapes_by_id.insert(entry.id, entry.shape.clone());
        self.shapes.entry(coll).or_default().insert(fp, entry);
    }
    pub fn shape_id(&self, coll: u32, fp: u64) -> Option<u32> {
        self.shapes.get(&coll).and_then(|m| m.get(&fp)).map(|e| e.id)
    }
}
