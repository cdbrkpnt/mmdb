//! Block cache: a byte-bounded LRU keyed by (segment id, block number).
//! Deliberately simple; S3-FIFO is a later optimisation.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use parking_lot::Mutex;

use crate::segment::Block;

struct Inner {
    map: HashMap<(u64, u32), (Arc<Block>, u64)>, // value, generation
    order: VecDeque<((u64, u32), u64)>,
    bytes: usize,
    gen: u64,
}

pub struct BlockCache {
    inner: Mutex<Inner>,
    cap: usize,
    hits: std::sync::atomic::AtomicU64,
    misses: std::sync::atomic::AtomicU64,
}

impl BlockCache {
    pub fn new(cap_bytes: usize) -> BlockCache {
        BlockCache {
            inner: Mutex::new(Inner { map: HashMap::new(), order: VecDeque::new(), bytes: 0, gen: 0 }),
            cap: cap_bytes,
            hits: Default::default(),
            misses: Default::default(),
        }
    }

    pub fn get(&self, seg: u64, block: u32) -> Option<Arc<Block>> {
        let mut g = self.inner.lock();
        g.gen += 1;
        let gen = g.gen;
        if let Some((v, g_old)) = g.map.get_mut(&(seg, block)) {
            *g_old = gen;
            let v = v.clone();
            g.order.push_back(((seg, block), gen));
            self.hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Some(v);
        }
        self.misses.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        None
    }

    pub fn insert(&self, seg: u64, block: u32, v: Arc<Block>) {
        let mut g = self.inner.lock();
        if v.weight() > self.cap {
            return;
        }
        g.gen += 1;
        let gen = g.gen;
        if let Some((old, _)) = g.map.insert((seg, block), (v.clone(), gen)) {
            g.bytes -= old.weight();
        }
        g.bytes += v.weight();
        g.order.push_back(((seg, block), gen));
        while g.bytes > self.cap {
            let Some((key, gen)) = g.order.pop_front() else { break };
            let stale = g.map.get(&key).map(|(_, cur)| *cur != gen).unwrap_or(true);
            if stale {
                continue;
            }
            if let Some((old, _)) = g.map.remove(&key) {
                g.bytes -= old.weight();
            }
        }
        // bound the order queue
        if g.order.len() > g.map.len() * 4 + 1024 {
            let live: Vec<_> = g.map.iter().map(|(k, (_, gen))| (*k, *gen)).collect();
            g.order = live.into_iter().collect();
        }
    }

    pub fn evict_segment(&self, seg: u64) {
        let mut g = self.inner.lock();
        let keys: Vec<_> = g.map.keys().filter(|(s, _)| *s == seg).cloned().collect();
        for k in keys {
            if let Some((old, _)) = g.map.remove(&k) {
                g.bytes -= old.weight();
            }
        }
    }

    pub fn stats(&self) -> (u64, u64, usize) {
        let g = self.inner.lock();
        (self.hits.load(std::sync::atomic::Ordering::Relaxed), self.misses.load(std::sync::atomic::Ordering::Relaxed), g.bytes)
    }
}
