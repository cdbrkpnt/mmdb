//! Index maintenance helpers: which kernel keys a document contributes to
//! each index, plus the in-memory vector index registry.

use std::collections::HashMap;

use mmdb_types::{Path, Value};
use parking_lot::RwLock;

use crate::catalog::{IndexKind, IndexMeta};
use crate::error::Result;
use crate::hnsw::Hnsw;
use crate::keys;

/// Key sets a document contributes to a path index (multikey expands
/// arrays; compound indexes take the cartesian product, capped).
pub fn path_index_keys(ix: &IndexMeta, doc: &Value, id: &Value) -> Result<Vec<(Vec<Value>, Vec<u8>)>> {
    let IndexKind::Path { paths, sparse, .. } = &ix.kind else { return Ok(Vec::new()) };
    let mut combos: Vec<Vec<Value>> = vec![Vec::new()];
    for p in paths {
        let path = Path::parse(p)?;
        let mut vals: Vec<&Value> = Vec::new();
        path.get_all(doc, &mut vals);
        let mut leaves: Vec<Value> = Vec::new();
        for v in vals {
            match v {
                Value::Array(a) => {
                    if a.is_empty() {
                        leaves.push(Value::Array(Vec::new()));
                    }
                    leaves.extend(a.iter().cloned());
                }
                other => leaves.push(other.clone()),
            }
        }
        if leaves.is_empty() {
            if *sparse {
                return Ok(Vec::new());
            }
            leaves.push(Value::Null);
        }
        leaves.sort();
        leaves.dedup();
        let mut next = Vec::new();
        for c in &combos {
            for l in &leaves {
                let mut c2 = c.clone();
                c2.push(l.clone());
                next.push(c2);
                if next.len() > 4096 {
                    break;
                }
            }
        }
        combos = next;
    }
    Ok(combos
        .into_iter()
        .map(|vals| {
            let k = keys::index_key(ix.id, &vals, id);
            (vals, k)
        })
        .collect())
}

/// `(path, ref)` pairs for every `ref` value in a document.
pub fn refs_in(doc: &Value) -> Vec<(String, mmdb_types::Ref)> {
    let mut out = Vec::new();
    fn walk(path: &str, v: &Value, out: &mut Vec<(String, mmdb_types::Ref)>) {
        match v {
            Value::Ref(r) => out.push((path.to_string(), r.clone())),
            Value::Map(m) => {
                for (k, c) in m {
                    let p = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                    walk(&p, c, out);
                }
            }
            Value::Array(a) => {
                for c in a {
                    walk(path, c, out);
                }
            }
            _ => {}
        }
    }
    walk("", doc, &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.collection.cmp(&b.1.collection)).then_with(|| a.1.id.cmp(&b.1.id)));
    out.dedup();
    out
}

/// Blob hashes referenced by a document.
pub fn blobs_in(doc: &Value) -> Vec<[u8; 32]> {
    let mut out = Vec::new();
    fn walk(v: &Value, out: &mut Vec<[u8; 32]>) {
        match v {
            Value::Blob { hash, .. } => out.push(*hash),
            Value::Map(m) => m.values().for_each(|c| walk(c, out)),
            Value::Array(a) => a.iter().for_each(|c| walk(c, out)),
            _ => {}
        }
    }
    walk(doc, &mut out);
    out.sort();
    out.dedup();
    out
}

/// In-memory HNSW over one vector index. Internal ids map to document ids.
pub struct VectorIndex {
    pub meta: IndexMeta,
    pub hnsw: Hnsw,
    state: RwLock<VecState>,
}

#[derive(Default)]
struct VecState {
    ids: Vec<Value>,
    by_key: HashMap<Vec<u8>, usize>,
    built: bool,
}

impl VectorIndex {
    pub fn new(meta: IndexMeta) -> VectorIndex {
        let metric = match &meta.kind {
            IndexKind::Vector { metric, .. } => metric.clone(),
            _ => "cosine".into(),
        };
        VectorIndex { meta, hnsw: Hnsw::new(&metric, 16, 200), state: RwLock::new(VecState::default()) }
    }
    pub fn path(&self) -> &str {
        match &self.meta.kind {
            IndexKind::Vector { path, .. } => path,
            _ => "",
        }
    }
    pub fn is_built(&self) -> bool {
        self.state.read().built
    }
    pub fn mark_built(&self) {
        self.state.write().built = true;
    }
    pub fn upsert(&self, id: &Value, vector: Option<Vec<f32>>) {
        let key = mmdb_types::key::encode(id);
        let mut st = self.state.write();
        if let Some(old) = st.by_key.remove(&key) {
            self.hnsw.remove(old);
        }
        if let Some(v) = vector {
            let internal = self.hnsw.insert(v);
            if st.ids.len() <= internal {
                st.ids.resize(internal + 1, Value::Null);
            }
            st.ids[internal] = id.clone();
            st.by_key.insert(key, internal);
        }
    }
    pub fn remove(&self, id: &Value) {
        self.upsert(id, None);
    }
    pub fn search(&self, q: &[f32], k: usize, allow: Option<&dyn Fn(&Value) -> bool>) -> Vec<(Value, f32)> {
        let st = self.state.read();
        let ids = &st.ids;
        let f = allow.map(|a| move |i: usize| ids.get(i).map(a).unwrap_or(false));
        let res = match &f {
            Some(f) => self.hnsw.search(q, k, k.max(64), Some(f)),
            None => self.hnsw.search(q, k, k.max(64), None),
        };
        res.into_iter().filter_map(|(i, d)| ids.get(i).map(|id| (id.clone(), d))).collect()
    }
    pub fn len(&self) -> usize {
        self.hnsw.len()
    }
    pub fn is_empty(&self) -> bool {
        self.hnsw.is_empty()
    }
}
