//! Merging iterators over memtables and segments.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::Arc;

use crate::segment::SegmentIter;
use crate::{split_internal, Result, Ts};

pub type Item = (Vec<u8>, Option<Arc<[u8]>>);

pub enum Source {
    Vec { items: Vec<Item>, pos: usize },
    Segment(SegmentIter),
}

impl Source {
    fn next(&mut self) -> Result<Option<Item>> {
        match self {
            Source::Vec { items, pos } => {
                if *pos < items.len() {
                    let it = std::mem::take(&mut items[*pos]);
                    *pos += 1;
                    Ok(Some(it))
                } else {
                    Ok(None)
                }
            }
            Source::Segment(s) => s.next_entry(),
        }
    }
}

struct HeapItem {
    key: Vec<u8>,
    value: Option<Arc<[u8]>>,
    src: usize,
}

impl PartialEq for HeapItem {
    fn eq(&self, o: &Self) -> bool {
        self.key == o.key && self.src == o.src
    }
}
impl Eq for HeapItem {}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for HeapItem {
    // BinaryHeap is a max-heap; invert so the smallest key (then lowest
    // source index, i.e. newest source) pops first.
    fn cmp(&self, o: &Self) -> Ordering {
        o.key.cmp(&self.key).then_with(|| o.src.cmp(&self.src))
    }
}

/// Merges sorted sources in key order. Sources must be given newest first;
/// on identical internal keys the newest source wins and the rest are
/// dropped.
pub struct MergeIter {
    sources: Vec<Source>,
    heap: BinaryHeap<HeapItem>,
    last_key: Option<Vec<u8>>,
}

impl MergeIter {
    pub fn new(mut sources: Vec<Source>) -> Result<MergeIter> {
        let mut heap = BinaryHeap::new();
        for (i, s) in sources.iter_mut().enumerate() {
            if let Some((key, value)) = s.next()? {
                heap.push(HeapItem { key, value, src: i });
            }
        }
        Ok(MergeIter { sources, heap, last_key: None })
    }

    pub fn next_entry(&mut self) -> Result<Option<Item>> {
        loop {
            let Some(top) = self.heap.pop() else { return Ok(None) };
            if let Some((key, value)) = self.sources[top.src].next()? {
                self.heap.push(HeapItem { key, value, src: top.src });
            }
            if self.last_key.as_deref() == Some(top.key.as_slice()) {
                continue; // duplicate internal key from an older source
            }
            self.last_key = Some(top.key.clone());
            return Ok(Some((top.key, top.value)));
        }
    }
}

/// Collapses versions to what a snapshot at `ts` sees: for each user key
/// the newest version with commit ts <= snapshot, skipping tombstones.
pub struct SnapshotIter {
    inner: MergeIter,
    ts: Ts,
    skip_user: Option<Vec<u8>>,
}

impl SnapshotIter {
    pub fn new(inner: MergeIter, ts: Ts) -> SnapshotIter {
        SnapshotIter { inner, ts, skip_user: None }
    }

    /// Returns (user key, value, version ts).
    pub fn next_visible(&mut self) -> Result<Option<(Vec<u8>, Arc<[u8]>, Ts)>> {
        while let Some((ikey, value)) = self.inner.next_entry()? {
            let (ukey, vts) = split_internal(&ikey);
            if self.skip_user.as_deref() == Some(ukey) {
                continue;
            }
            if vts > self.ts {
                continue; // newer than the snapshot; keep looking for an older version
            }
            self.skip_user = Some(ukey.to_vec());
            if let Some(v) = value {
                return Ok(Some((ukey.to_vec(), v, vts)));
            }
            // tombstone: key is deleted at this snapshot
        }
        Ok(None)
    }
}
