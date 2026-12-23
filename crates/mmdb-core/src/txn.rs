//! Transactions: a snapshot plus a buffered write set with read-your-writes.

use std::collections::BTreeMap;
use std::sync::Arc;

use mmdb_kernel::{Snapshot, Store, Ts};
use mmdb_types::{Document, Value};

use crate::crdt::Op;
use crate::error::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isolation {
    Snapshot,
    Serializable,
}

#[derive(Clone, Debug)]
pub enum WriteOp {
    Put(Vec<u8>),
    Delete,
    /// Commutative counter add; never conflicts. Value is a little-endian i64.
    Add(i64),
}

/// A change event recorded at commit in the change log.
#[derive(Clone, Debug)]
pub struct ChangeEvent {
    pub collection: u32,
    pub collection_name: String,
    pub id: Value,
    pub op: &'static str,
    pub doc: Option<Document>,
}

pub struct Txn {
    pub snapshot: Snapshot,
    pub ts: Ts,
    pub isolation: Isolation,
    pub writes: BTreeMap<Vec<u8>, WriteOp>,
    pub read_ranges: Vec<(Vec<u8>, Vec<u8>)>,
    pub events: Vec<ChangeEvent>,
    pub crdt_ops: Vec<Op>,
    /// Touched collection ids (for live pipeline invalidation).
    pub touched: Vec<u32>,
    /// Vector index updates to apply once the transaction commits.
    pub vector_updates: Vec<(u32, Value, Option<Vec<f32>>)>,
    /// Keys written on behalf of mergeable documents (re-derived at commit).
    pub mergeable_keys: std::collections::BTreeSet<Vec<u8>>,
    /// When set, `put`/`delete` record their keys in `mergeable_keys`.
    pub track_mergeable: bool,
    /// Optional explicit commit timestamp (used when replaying).
    pub as_of_read_only: bool,
}

impl Txn {
    pub fn new(snapshot: Snapshot, isolation: Isolation) -> Txn {
        let ts = snapshot.ts;
        Txn {
            snapshot,
            ts,
            isolation,
            writes: BTreeMap::new(),
            read_ranges: Vec::new(),
            events: Vec::new(),
            crdt_ops: Vec::new(),
            touched: Vec::new(),
            vector_updates: Vec::new(),
            mergeable_keys: Default::default(),
            track_mergeable: false,
            as_of_read_only: false,
        }
    }

    pub fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        if self.track_mergeable {
            self.mergeable_keys.insert(key.clone());
        }
        self.writes.insert(key, WriteOp::Put(value));
    }
    pub fn delete(&mut self, key: Vec<u8>) {
        if self.track_mergeable {
            self.mergeable_keys.insert(key.clone());
        }
        self.writes.insert(key, WriteOp::Delete);
    }
    pub fn add(&mut self, key: Vec<u8>, delta: i64) {
        match self.writes.get_mut(&key) {
            Some(WriteOp::Add(d)) => *d += delta,
            Some(WriteOp::Put(v)) => {
                let base = counter_value(v);
                *v = (base + delta).to_le_bytes().to_vec();
            }
            Some(WriteOp::Delete) => {
                self.writes.insert(key, WriteOp::Put(delta.to_le_bytes().to_vec()));
            }
            None => {
                self.writes.insert(key, WriteOp::Add(delta));
            }
        }
    }

    fn note_read(&mut self, lo: &[u8], hi: &[u8]) {
        if self.isolation == Isolation::Serializable {
            self.read_ranges.push((lo.to_vec(), hi.to_vec()));
        }
    }

    /// Read a key as of this transaction, seeing its own writes.
    pub fn get(&mut self, store: &Store, key: &[u8]) -> Result<Option<Arc<[u8]>>> {
        let mut hi = key.to_vec();
        hi.push(0);
        self.note_read(key, &hi);
        match self.writes.get(key) {
            Some(WriteOp::Put(v)) => return Ok(Some(Arc::from(v.as_slice()))),
            Some(WriteOp::Delete) => return Ok(None),
            Some(WriteOp::Add(d)) => {
                let base = store.get(key, self.ts)?.map(|e| counter_value(&e.value)).unwrap_or(0);
                return Ok(Some(Arc::from((base + d).to_le_bytes().as_slice())));
            }
            None => {}
        }
        Ok(store.get(key, self.ts)?.map(|e| e.value))
    }

    /// Read a counter key.
    pub fn get_counter(&mut self, store: &Store, key: &[u8]) -> Result<i64> {
        Ok(self.get(store, key)?.map(|v| counter_value(&v)).unwrap_or(0))
    }

    /// Scan `[lo, hi)` as of this transaction, merged with its own writes.
    pub fn scan(&mut self, store: &Store, lo: &[u8], hi: &[u8]) -> Result<Vec<(Vec<u8>, Arc<[u8]>)>> {
        self.note_read(lo, hi);
        let mut out = Vec::new();
        let mut it = store.scan(lo, hi, self.ts)?;
        let mut pending: Vec<(&Vec<u8>, &WriteOp)> = self.writes.range::<[u8], _>((std::ops::Bound::Included(lo), std::ops::Bound::Excluded(hi))).collect();
        pending.reverse(); // pop from the end = smallest key first
        while let Some(e) = it.next_entry()? {
            // emit pending writes with keys smaller than e.key
            while let Some((wk, wop)) = pending.last() {
                if wk.as_slice() < e.key.as_slice() {
                    if let WriteOp::Put(v) = wop {
                        out.push(((*wk).clone(), Arc::from(v.as_slice())));
                    }
                    pending.pop();
                } else {
                    break;
                }
            }
            if let Some((wk, wop)) = pending.last() {
                if wk.as_slice() == e.key.as_slice() {
                    match wop {
                        WriteOp::Put(v) => out.push((e.key.clone(), Arc::from(v.as_slice()))),
                        WriteOp::Delete => {}
                        WriteOp::Add(d) => out.push((e.key.clone(), Arc::from((counter_value(&e.value) + d).to_le_bytes().as_slice()))),
                    }
                    pending.pop();
                    continue;
                }
            }
            out.push((e.key, e.value));
        }
        while let Some((wk, wop)) = pending.pop() {
            match wop {
                WriteOp::Put(v) => out.push((wk.clone(), Arc::from(v.as_slice()))),
                WriteOp::Add(d) => out.push((wk.clone(), Arc::from(d.to_le_bytes().as_slice()))),
                WriteOp::Delete => {}
            }
        }
        Ok(out)
    }

    /// Stream `[lo, hi)` as of this transaction, merged with its own writes,
    /// without materialising the range. The callback returns `false` to stop.
    pub fn scan_stream<F>(&mut self, store: &Store, lo: &[u8], hi: &[u8], mut f: F) -> Result<()>
    where
        F: FnMut(&[u8], &[u8]) -> Result<bool>,
    {
        self.note_read(lo, hi);
        let mut it = store.scan(lo, hi, self.ts)?;
        let mut pending = self.writes.range::<[u8], _>((std::ops::Bound::Included(lo), std::ops::Bound::Excluded(hi))).peekable();
        while let Some(e) = it.next_entry()? {
            // writes with smaller keys come first
            while let Some((wk, wop)) = pending.peek() {
                if wk.as_slice() < e.key.as_slice() {
                    if let WriteOp::Put(v) = wop {
                        if !f(wk, v)? {
                            return Ok(());
                        }
                    }
                    pending.next();
                } else {
                    break;
                }
            }
            if let Some((wk, wop)) = pending.peek() {
                if wk.as_slice() == e.key.as_slice() {
                    let cont = match wop {
                        WriteOp::Put(v) => f(&e.key, v)?,
                        WriteOp::Delete => true,
                        WriteOp::Add(d) => f(&e.key, &(counter_value(&e.value) + d).to_le_bytes())?,
                    };
                    pending.next();
                    if !cont {
                        return Ok(());
                    }
                    continue;
                }
            }
            if !f(&e.key, &e.value)? {
                return Ok(());
            }
        }
        for (wk, wop) in pending {
            let cont = match wop {
                WriteOp::Put(v) => f(wk, v)?,
                WriteOp::Add(d) => f(wk, &d.to_le_bytes())?,
                WriteOp::Delete => true,
            };
            if !cont {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Count entries in `[lo, hi)` without decoding anything.
    pub fn count_range(&mut self, store: &Store, lo: &[u8], hi: &[u8]) -> Result<usize> {
        let mut n = 0usize;
        self.scan_stream(store, lo, hi, |_, _| {
            n += 1;
            Ok(true)
        })?;
        Ok(n)
    }

    pub fn is_read_only(&self) -> bool {
        self.writes.is_empty()
    }
}

pub fn counter_value(v: &[u8]) -> i64 {
    if v.len() >= 8 {
        i64::from_le_bytes(v[..8].try_into().unwrap())
    } else {
        0
    }
}
