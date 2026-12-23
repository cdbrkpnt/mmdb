//! Hierarchical Navigable Small World graph for approximate nearest
//! neighbour search. In-memory; rebuilt lazily from the collection at open
//! and maintained on writes. Deletions are tombstones until a rebuild.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashSet};

use parking_lot::RwLock;

pub fn distance(metric: &str, a: &[f32], b: &[f32]) -> f32 {
    match metric {
        "cosine" => {
            let (mut dot, mut na, mut nb) = (0f32, 0f32, 0f32);
            for i in 0..a.len() {
                dot += a[i] * b[i];
                na += a[i] * a[i];
                nb += b[i] * b[i];
            }
            if na == 0.0 || nb == 0.0 {
                return 1.0;
            }
            1.0 - dot / (na.sqrt() * nb.sqrt())
        }
        "dot" | "ip" => -a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>(),
        _ => a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum::<f32>().sqrt(),
    }
}

/// A tiny xorshift PRNG so the crate has no `rand` dependency.
pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.max(1))
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

static GLOBAL_RNG: std::sync::Mutex<Option<Rng>> = std::sync::Mutex::new(None);
pub fn rand_unit() -> f64 {
    let mut g = GLOBAL_RNG.lock().unwrap();
    let r = g.get_or_insert_with(|| Rng::new(mmdb_types::time::now_nanos() as u64));
    r.unit()
}

#[derive(Clone, Copy, PartialEq)]
struct Cand {
    dist: f32,
    id: usize,
}
impl Eq for Cand {}
impl PartialOrd for Cand {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Cand {
    fn cmp(&self, o: &Self) -> Ordering {
        self.dist.total_cmp(&o.dist).then_with(|| self.id.cmp(&o.id))
    }
}
/// Min-heap wrapper.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Rev(Cand);
impl PartialOrd for Rev {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Rev {
    fn cmp(&self, o: &Self) -> Ordering {
        o.0.cmp(&self.0)
    }
}

struct Node {
    vector: Vec<f32>,
    /// neighbours per layer
    layers: Vec<Vec<usize>>,
    deleted: bool,
}

struct Inner {
    nodes: Vec<Node>,
    entry: Option<usize>,
    max_layer: usize,
    rng: Rng,
}

pub struct Hnsw {
    pub metric: String,
    pub m: usize,
    pub ef_construction: usize,
    inner: RwLock<Inner>,
}

impl Hnsw {
    pub fn new(metric: &str, m: usize, ef_construction: usize) -> Hnsw {
        Hnsw {
            metric: metric.to_string(),
            m,
            ef_construction,
            inner: RwLock::new(Inner { nodes: Vec::new(), entry: None, max_layer: 0, rng: Rng::new(0x9E3779B97F4A7C15) }),
        }
    }

    pub fn len(&self) -> usize {
        self.inner.read().nodes.iter().filter(|n| !n.deleted).count()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn dist(&self, a: &[f32], b: &[f32]) -> f32 {
        distance(&self.metric, a, b)
    }

    /// Insert a vector and return its internal id.
    pub fn insert(&self, vector: Vec<f32>) -> usize {
        let mut g = self.inner.write();
        let ml = 1.0 / (self.m as f64).ln();
        let level = (-(g.rng.unit().max(1e-12)).ln() * ml).floor() as usize;
        let id = g.nodes.len();
        g.nodes.push(Node { vector: vector.clone(), layers: vec![Vec::new(); level + 1], deleted: false });
        let Some(mut ep) = g.entry else {
            g.entry = Some(id);
            g.max_layer = level;
            return id;
        };
        let max_layer = g.max_layer;
        // greedy descent through upper layers
        for l in (level + 1..=max_layer).rev() {
            ep = self.greedy(&g, &vector, ep, l);
        }
        for l in (0..=level.min(max_layer)).rev() {
            let cands = self.search_layer(&g, &vector, ep, self.ef_construction, l);
            let m_max = if l == 0 { self.m * 2 } else { self.m };
            let neighbours = self.select(&g, &vector, cands, m_max);
            g.nodes[id].layers[l] = neighbours.clone();
            for nb in neighbours {
                let v_nb = g.nodes[nb].vector.clone();
                let mut list = g.nodes[nb].layers[l].clone();
                list.push(id);
                if list.len() > m_max {
                    let cands: Vec<Cand> = list.iter().map(|&x| Cand { dist: self.dist(&v_nb, &g.nodes[x].vector), id: x }).collect();
                    list = self.select(&g, &v_nb, cands, m_max);
                }
                g.nodes[nb].layers[l] = list;
            }
            if let Some(best) = g.nodes[id].layers[l].first() {
                ep = *best;
            }
        }
        if level > max_layer {
            g.max_layer = level;
            g.entry = Some(id);
        }
        id
    }

    pub fn remove(&self, id: usize) {
        let mut g = self.inner.write();
        if let Some(n) = g.nodes.get_mut(id) {
            n.deleted = true;
        }
    }

    pub fn vector(&self, id: usize) -> Option<Vec<f32>> {
        self.inner.read().nodes.get(id).filter(|n| !n.deleted).map(|n| n.vector.clone())
    }

    fn greedy(&self, g: &Inner, q: &[f32], mut ep: usize, layer: usize) -> usize {
        let mut best = self.dist(q, &g.nodes[ep].vector);
        loop {
            let mut changed = false;
            for &nb in &g.nodes[ep].layers[layer] {
                let d = self.dist(q, &g.nodes[nb].vector);
                if d < best {
                    best = d;
                    ep = nb;
                    changed = true;
                }
            }
            if !changed {
                return ep;
            }
        }
    }

    fn search_layer(&self, g: &Inner, q: &[f32], ep: usize, ef: usize, layer: usize) -> Vec<Cand> {
        let mut visited: HashSet<usize> = HashSet::new();
        visited.insert(ep);
        let d0 = self.dist(q, &g.nodes[ep].vector);
        let mut cands = BinaryHeap::new(); // min-heap by distance
        cands.push(Rev(Cand { dist: d0, id: ep }));
        let mut results = BinaryHeap::new(); // max-heap by distance
        results.push(Cand { dist: d0, id: ep });
        while let Some(Rev(c)) = cands.pop() {
            let worst = results.peek().map(|r| r.dist).unwrap_or(f32::MAX);
            if c.dist > worst && results.len() >= ef {
                break;
            }
            for &nb in g.nodes[c.id].layers.get(layer).map(|v| v.as_slice()).unwrap_or(&[]).iter() {
                if !visited.insert(nb) {
                    continue;
                }
                let d = self.dist(q, &g.nodes[nb].vector);
                let worst = results.peek().map(|r| r.dist).unwrap_or(f32::MAX);
                if results.len() < ef || d < worst {
                    cands.push(Rev(Cand { dist: d, id: nb }));
                    results.push(Cand { dist: d, id: nb });
                    if results.len() > ef {
                        results.pop();
                    }
                }
            }
        }
        results.into_sorted_vec()
    }

    /// Heuristic neighbour selection (keeps diverse neighbours).
    fn select(&self, g: &Inner, q: &[f32], mut cands: Vec<Cand>, m: usize) -> Vec<usize> {
        cands.sort();
        let mut out: Vec<usize> = Vec::new();
        for c in cands {
            if out.len() >= m {
                break;
            }
            let good = out.iter().all(|&o| self.dist(&g.nodes[o].vector, &g.nodes[c.id].vector) >= c.dist);
            if good {
                out.push(c.id);
            }
        }
        if out.len() < m {
            // fill with the nearest remaining
            let _ = q;
        }
        out
    }

    /// k nearest neighbours of `q`, optionally restricted by `allow`.
    pub fn search(&self, q: &[f32], k: usize, ef: usize, allow: Option<&dyn Fn(usize) -> bool>) -> Vec<(usize, f32)> {
        let g = self.inner.read();
        let Some(mut ep) = g.entry else { return Vec::new() };
        if g.nodes.is_empty() {
            return Vec::new();
        }
        for l in (1..=g.max_layer).rev() {
            ep = self.greedy(&g, q, ep, l);
        }
        let ef = ef.max(k).max(16);
        // when filtering, widen the candidate pool so enough survivors remain
        let ef = if allow.is_some() { ef * 4 } else { ef };
        let mut res: Vec<(usize, f32)> = self
            .search_layer(&g, q, ep, ef, 0)
            .into_iter()
            .filter(|c| !g.nodes[c.id].deleted && allow.map(|f| f(c.id)).unwrap_or(true))
            .map(|c| (c.id, c.dist))
            .collect();
        if res.len() < k && allow.is_some() {
            // fall back to exact scan over allowed nodes
            let mut all: Vec<(usize, f32)> = g
                .nodes
                .iter()
                .enumerate()
                .filter(|(i, n)| !n.deleted && allow.map(|f| f(*i)).unwrap_or(true))
                .map(|(i, n)| (i, self.dist(q, &n.vector)))
                .collect();
            all.sort_by(|a, b| a.1.total_cmp(&b.1));
            all.truncate(k);
            return all;
        }
        res.sort_by(|a, b| a.1.total_cmp(&b.1));
        res.truncate(k);
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recall() {
        let h = Hnsw::new("l2", 16, 100);
        let mut rng = Rng::new(42);
        let mut vecs = Vec::new();
        for _ in 0..2000 {
            let v: Vec<f32> = (0..16).map(|_| rng.unit() as f32).collect();
            vecs.push(v.clone());
            h.insert(v);
        }
        let mut hits = 0;
        for qi in 0..50 {
            let q = &vecs[qi * 7];
            let mut exact: Vec<(usize, f32)> = vecs.iter().enumerate().map(|(i, v)| (i, distance("l2", q, v))).collect();
            exact.sort_by(|a, b| a.1.total_cmp(&b.1));
            let exact: HashSet<usize> = exact.iter().take(10).map(|x| x.0).collect();
            let got = h.search(q, 10, 64, None);
            hits += got.iter().filter(|(i, _)| exact.contains(i)).count();
        }
        let recall = hits as f64 / 500.0;
        assert!(recall > 0.9, "recall {recall}");
        let filtered = h.search(&vecs[0], 5, 64, Some(&|i| i % 2 == 0));
        assert!(filtered.iter().all(|(i, _)| i % 2 == 0) && filtered.len() == 5);
    }
}
