//! Live pipelines: a registered request whose result is kept current.
//! On each refresh the engine re-runs the request at the latest snapshot
//! and diffs against the previous result, emitting only the deltas.
//! (Differential maintenance per stage is the planned optimisation; the
//! contract, "result equals a from-scratch recomputation", is the same.)

use std::collections::BTreeMap;

use mmdb_types::{json, Document, Value};

#[derive(Clone, Debug)]
pub struct Delta {
    pub kind: &'static str, // "add" | "change" | "remove"
    pub key: String,
    pub doc: Option<Document>,
}

impl Delta {
    pub fn to_value(&self) -> Value {
        let mut m = Document::new();
        m.insert("kind".into(), Value::Text(self.kind.to_string()));
        m.insert("key".into(), Value::Text(self.key.clone()));
        if let Some(d) = &self.doc {
            m.insert("doc".into(), Value::Map(d.clone()));
        }
        Value::Map(m)
    }
}

pub struct LivePipeline {
    pub name: String,
    pub request: Value,
    pub persist: bool,
    pub last: BTreeMap<String, Document>,
    pub generation: u64,
    pub refreshed_at_gen: u64,
    pub initialised: bool,
}

pub fn result_key(d: &Document) -> String {
    if let Some(id) = d.get("_id") {
        return json::to_string(id);
    }
    let bytes = mmdb_types::mcv::encode(&Value::Map(d.clone()));
    hex::encode(&blake3::hash(&bytes).as_bytes()[..16])
}

impl LivePipeline {
    pub fn new(name: &str, request: Value, persist: bool) -> LivePipeline {
        LivePipeline { name: name.to_string(), request, persist, last: BTreeMap::new(), generation: 0, refreshed_at_gen: 0, initialised: false }
    }

    /// Diff a fresh result against the previous one and store it.
    pub fn absorb(&mut self, fresh: Vec<Document>) -> Vec<Delta> {
        let mut next: BTreeMap<String, Document> = BTreeMap::new();
        for d in fresh {
            next.insert(result_key(&d), d);
        }
        let mut deltas = Vec::new();
        for (k, d) in &next {
            match self.last.get(k) {
                None => deltas.push(Delta { kind: "add", key: k.clone(), doc: Some(d.clone()) }),
                Some(old) if old != d => deltas.push(Delta { kind: "change", key: k.clone(), doc: Some(d.clone()) }),
                _ => {}
            }
        }
        for k in self.last.keys() {
            if !next.contains_key(k) {
                deltas.push(Delta { kind: "remove", key: k.clone(), doc: None });
            }
        }
        self.last = next;
        self.initialised = true;
        if !deltas.is_empty() {
            self.generation += 1;
        }
        deltas
    }

    pub fn snapshot(&self) -> Vec<Document> {
        self.last.values().cloned().collect()
    }
}
