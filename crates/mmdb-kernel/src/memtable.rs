//! In-memory sorted table of internal keys. A `BTreeMap` under a reader-
//! writer lock: simple, correct, and fast enough for the memtable sizes
//! we use (tens of MB). Values are `None` for tombstones.

use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::Arc;

use parking_lot::RwLock;

#[derive(Default)]
pub struct Memtable {
    map: RwLock<BTreeMap<Vec<u8>, Option<Arc<[u8]>>>>,
    bytes: std::sync::atomic::AtomicUsize,
}

impl Memtable {
    pub fn new() -> Memtable {
        Memtable::default()
    }

    pub fn insert_batch(&self, entries: Vec<(Vec<u8>, Option<Arc<[u8]>>)>) {
        let mut m = self.map.write();
        let mut added = 0;
        for (k, v) in entries {
            added += k.len() + v.as_ref().map(|v| v.len()).unwrap_or(0) + 16;
            m.insert(k, v);
        }
        self.bytes.fetch_add(added, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn approx_bytes(&self) -> usize {
        self.bytes.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn len(&self) -> usize {
        self.map.read().len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.read().is_empty()
    }

    /// Snapshot of entries in `[lo, hi)` of internal keys.
    pub fn range(&self, lo: &[u8], hi: &[u8]) -> Vec<(Vec<u8>, Option<Arc<[u8]>>)> {
        let m = self.map.read();
        m.range::<[u8], _>((Bound::Included(lo), Bound::Excluded(hi))).map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// The first entry at or after `lo` and before `hi`.
    pub fn first_in(&self, lo: &[u8], hi: &[u8]) -> Option<(Vec<u8>, Option<Arc<[u8]>>)> {
        let m = self.map.read();
        m.range::<[u8], _>((Bound::Included(lo), Bound::Excluded(hi))).next().map(|(k, v)| (k.clone(), v.clone()))
    }

    pub fn drain_sorted(&self) -> Vec<(Vec<u8>, Option<Arc<[u8]>>)> {
        let m = self.map.read();
        m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}
