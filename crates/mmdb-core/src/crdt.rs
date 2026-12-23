//! Mergeable documents: per-field last-writer-wins registers, PN-counters
//! and add-wins sets, driven by an operation log. Two replicas that apply
//! the same set of operations in any order reach the same document.

use std::collections::BTreeMap;

use mmdb_types::{json, Document, Path, Value};
use serde::{Deserialize, Serialize};

use crate::error::{EngineError, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub struct Stamp {
    pub hlc: u64,
    #[serde(with = "hex_actor")]
    pub actor: [u8; 16],
}

mod hex_actor {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(a: &[u8; 16], s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&hex::encode(a))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<[u8; 16], D::Error> {
        let s = String::deserialize(d)?;
        let b = hex::decode(&s).map_err(serde::de::Error::custom)?;
        b.try_into().map_err(|_| serde::de::Error::custom("actor must be 16 bytes"))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum OpKind {
    Set { path: String, value: Value },
    Unset { path: String },
    Inc { path: String, delta: f64 },
    AddToSet { path: String, elem: Value },
    RemoveFromSet { path: String, elem: Value },
    Insert { doc: Document },
    Delete,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Op {
    pub stamp: Stamp,
    pub seq: u32,
    pub collection: String,
    pub doc_id: Value,
    pub kind: OpKind,
}

impl Op {
    pub fn to_value(&self) -> Value {
        let mut m = Document::new();
        m.insert("hlc".into(), Value::Int(self.stamp.hlc as i64));
        m.insert("actor".into(), Value::Text(hex::encode(self.stamp.actor)));
        m.insert("seq".into(), Value::Int(self.seq as i64));
        m.insert("coll".into(), Value::Text(self.collection.clone()));
        m.insert("id".into(), self.doc_id.clone());
        let (op, path, val) = match &self.kind {
            OpKind::Set { path, value } => ("set", Some(path), Some(value.clone())),
            OpKind::Unset { path } => ("unset", Some(path), None),
            OpKind::Inc { path, delta } => ("inc", Some(path), Some(Value::Float(*delta))),
            OpKind::AddToSet { path, elem } => ("add", Some(path), Some(elem.clone())),
            OpKind::RemoveFromSet { path, elem } => ("rem", Some(path), Some(elem.clone())),
            OpKind::Insert { doc } => ("insert", None, Some(Value::Map(doc.clone()))),
            OpKind::Delete => ("delete", None, None),
        };
        m.insert("op".into(), Value::Text(op.into()));
        if let Some(p) = path {
            m.insert("path".into(), Value::Text(p.clone()));
        }
        if let Some(v) = val {
            m.insert("value".into(), v);
        }
        Value::Map(m)
    }

    pub fn from_value(v: &Value) -> Result<Op> {
        let m = v.as_map().ok_or_else(|| EngineError::bad("op must be a document"))?;
        let get = |k: &str| m.get(k).ok_or_else(|| EngineError::bad(format!("op missing {k}")));
        let hlc = parse_u64(get("hlc")?).ok_or_else(|| EngineError::bad("op.hlc"))?;
        let actor_hex = get("actor")?.as_str().ok_or_else(|| EngineError::bad("op.actor"))?;
        let actor: [u8; 16] = hex::decode(actor_hex).ok().and_then(|b| b.try_into().ok()).ok_or_else(|| EngineError::bad("op.actor hex"))?;
        let seq = m.get("seq").and_then(|s| s.as_i64()).unwrap_or(0) as u32;
        let collection = get("coll")?.as_str().ok_or_else(|| EngineError::bad("op.coll"))?.to_string();
        let doc_id = get("id")?.clone();
        let op = get("op")?.as_str().ok_or_else(|| EngineError::bad("op.op"))?;
        let path = || m.get("path").and_then(|p| p.as_str()).map(|s| s.to_string()).ok_or_else(|| EngineError::bad("op.path"));
        let value = || m.get("value").cloned().ok_or_else(|| EngineError::bad("op.value"));
        let kind = match op {
            "set" => OpKind::Set { path: path()?, value: value()? },
            "unset" => OpKind::Unset { path: path()? },
            "inc" => OpKind::Inc { path: path()?, delta: value()?.as_f64().unwrap_or(0.0) },
            "add" => OpKind::AddToSet { path: path()?, elem: value()? },
            "rem" => OpKind::RemoveFromSet { path: path()?, elem: value()? },
            "insert" => OpKind::Insert { doc: value()?.as_map().cloned().ok_or_else(|| EngineError::bad("insert value"))? },
            "delete" => OpKind::Delete,
            other => return Err(EngineError::bad(format!("unknown op {other}"))),
        };
        Ok(Op { stamp: Stamp { hlc, actor }, seq, collection, doc_id, kind })
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SetEntry {
    pub added: u64,
    pub removed: u64,
    pub elem: serde_json::Value,
}

/// Per-document merge metadata.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Meta {
    /// Last-writer stamps per path.
    pub fields: BTreeMap<String, Stamp>,
    /// path -> actor hex -> contribution; "_base" holds the value of the last Set.
    pub counters: BTreeMap<String, BTreeMap<String, f64>>,
    /// path -> element key -> entry
    pub sets: BTreeMap<String, BTreeMap<String, SetEntry>>,
    /// path -> newest Inc stamp seen (to order Sets against Incs)
    #[serde(default)]
    pub counter_hlc: BTreeMap<String, u64>,
    pub deleted: Option<u64>,
}

impl Meta {
    pub fn to_bytes(&self) -> Vec<u8> {
        let j = serde_json::to_value(self).unwrap_or(serde_json::Value::Null);
        mmdb_types::mcv::encode(&json::from_json(&j).unwrap_or(Value::Null))
    }
    pub fn from_bytes(b: &[u8]) -> Result<Meta> {
        let v = mmdb_types::mcv::decode(b)?;
        let j = json::to_json(&v);
        serde_json::from_value(j).map_err(|e| EngineError::Other(format!("crdt meta: {e}")))
    }

    pub fn max_field_hlc(&self) -> u64 {
        self.fields.values().map(|s| s.hlc).max().unwrap_or(0)
    }
    pub fn is_deleted(&self) -> bool {
        match self.deleted {
            Some(d) => d >= self.max_field_hlc(),
            None => false,
        }
    }

    fn ancestor_stamp(&self, path: &str) -> Option<Stamp> {
        let mut best: Option<Stamp> = None;
        let mut cur = path;
        while let Some(i) = cur.rfind('.') {
            cur = &cur[..i];
            if let Some(s) = self.fields.get(cur) {
                best = Some(best.map(|b| b.max(*s)).unwrap_or(*s));
            }
        }
        best
    }

    fn clear_descendants(&mut self, path: &str, below: Stamp) {
        let prefix = format!("{path}.");
        let doomed: Vec<String> = self.fields.iter().filter(|(k, s)| k.starts_with(&prefix) && **s < below).map(|(k, _)| k.clone()).collect();
        for k in doomed {
            self.fields.remove(&k);
        }
        let doomed: Vec<String> = self.counters.keys().filter(|k| k.starts_with(&prefix)).cloned().collect();
        for k in doomed {
            self.counters.remove(&k);
            self.counter_hlc.remove(&k);
        }
        let doomed: Vec<String> = self.sets.keys().filter(|k| k.starts_with(&prefix)).cloned().collect();
        for k in doomed {
            self.sets.remove(&k);
        }
    }
}

fn elem_key(v: &Value) -> String {
    json::to_string(v)
}

/// Apply one operation. Returns true if the document changed.
pub fn apply(doc: &mut Document, meta: &mut Meta, op: &Op) -> Result<bool> {
    let stamp = op.stamp;
    // resurrection: a write newer than a delete drops the fields the delete covered
    if let Some(d) = meta.deleted {
        if stamp.hlc > d && !matches!(op.kind, OpKind::Delete) {
            let stale: Vec<String> = meta.fields.iter().filter(|(_, s)| s.hlc <= d).map(|(k, _)| k.clone()).collect();
            if !stale.is_empty() || !doc.is_empty() {
                let mut root = Value::Map(std::mem::take(doc));
                for k in &stale {
                    if let Ok(p) = Path::parse(k) {
                        p.remove(&mut root);
                    }
                    meta.fields.remove(k);
                    meta.counters.remove(k);
                    meta.sets.remove(k);
                }
                if let Value::Map(m) = root {
                    *doc = m;
                }
            }
            meta.deleted = None;
        }
    }
    let mut root = Value::Map(std::mem::take(doc));
    let changed = match &op.kind {
        OpKind::Set { path, value } => set_field(&mut root, meta, path, Some(value.clone()), stamp)?,
        OpKind::Unset { path } => set_field(&mut root, meta, path, None, stamp)?,
        OpKind::Insert { doc: d } => {
            let mut any = false;
            for (k, v) in d {
                if k == "_id" {
                    continue;
                }
                any |= set_field(&mut root, meta, k, Some(v.clone()), stamp)?;
            }
            any
        }
        OpKind::Inc { path, delta } => {
            let reset_at = meta.fields.get(path).map(|s| s.hlc).unwrap_or(0);
            if stamp.hlc < reset_at {
                false
            } else {
                let p = Path::parse(path)?;
                let ctr = meta.counters.entry(path.clone()).or_default();
                if !ctr.contains_key("_base") {
                    let base = p.get(&root).and_then(|v| v.as_f64()).unwrap_or(0.0);
                    ctr.insert("_base".into(), base);
                }
                *ctr.entry(hex::encode(stamp.actor)).or_default() += delta;
                let total: f64 = ctr.values().sum();
                let h = meta.counter_hlc.entry(path.clone()).or_insert(0);
                *h = (*h).max(stamp.hlc);
                let nv = if total.fract() == 0.0 && total.abs() < 9e15 { Value::Int(total as i64) } else { Value::Float(total) };
                p.set(&mut root, nv)?;
                true
            }
        }
        OpKind::AddToSet { path, elem } | OpKind::RemoveFromSet { path, elem } => {
            let reset_at = meta.fields.get(path).map(|s| s.hlc).unwrap_or(0);
            if stamp.hlc < reset_at {
                false
            } else {
                let p = Path::parse(path)?;
                let adding = matches!(op.kind, OpKind::AddToSet { .. });
                let set = meta.sets.entry(path.clone()).or_default();
                if set.is_empty() {
                    // seed from the current array so local state is preserved
                    if let Some(Value::Array(a)) = p.get(&root) {
                        for e in a {
                            set.insert(elem_key(e), SetEntry { added: reset_at, removed: 0, elem: json::to_json(e) });
                        }
                    }
                }
                let entry = set.entry(elem_key(elem)).or_insert_with(|| SetEntry { added: 0, removed: 0, elem: json::to_json(elem) });
                if adding {
                    entry.added = entry.added.max(stamp.hlc);
                } else {
                    entry.removed = entry.removed.max(stamp.hlc);
                }
                let mut present: Vec<(&SetEntry, Value)> = set
                    .values()
                    .filter(|e| e.added > e.removed || (e.added == e.removed && e.added > 0 && adding))
                    .map(|e| (e, json::from_json(&e.elem).unwrap_or(Value::Null)))
                    .collect();
                present.sort_by_key(|(e, _)| e.added);
                p.set(&mut root, Value::Array(present.into_iter().map(|(_, v)| v).collect()))?;
                true
            }
        }
        OpKind::Delete => {
            let was = meta.is_deleted();
            meta.deleted = Some(meta.deleted.unwrap_or(0).max(stamp.hlc));
            meta.is_deleted() != was
        }
    };
    if let Value::Map(m) = root {
        *doc = m;
    }
    Ok(changed)
}

fn set_field(root: &mut Value, meta: &mut Meta, path: &str, value: Option<Value>, stamp: Stamp) -> Result<bool> {
    let existing = meta.fields.get(path).copied().unwrap_or_default();
    let ancestor = meta.ancestor_stamp(path).unwrap_or_default();
    if stamp <= existing || stamp <= ancestor {
        return Ok(false);
    }
    let p = Path::parse(path)?;
    let mut effective = value.clone();
    // Counters: a Set newer than every Inc resets the counter; an older Set
    // only redefines the base the contributions are added to.
    if let Some(ctr) = meta.counters.get_mut(path) {
        let newest_inc = meta.counter_hlc.get(path).copied().unwrap_or(0);
        if stamp.hlc >= newest_inc {
            meta.counters.remove(path);
            meta.counter_hlc.remove(path);
        } else {
            let base = value.as_ref().and_then(|v| v.as_f64()).unwrap_or(0.0);
            ctr.insert("_base".into(), base);
            let total: f64 = ctr.values().sum();
            effective = Some(if total.fract() == 0.0 && total.abs() < 9e15 { Value::Int(total as i64) } else { Value::Float(total) });
        }
    }
    // Sets: the Set defines the membership at its time; adds and removes
    // stamped later still apply on top.
    if let Some(set) = meta.sets.get_mut(path) {
        set.retain(|_, e| e.added > stamp.hlc || e.removed > stamp.hlc);
        if let Some(Value::Array(items)) = &value {
            for it in items {
                let k = elem_key(it);
                let e = set.entry(k).or_insert_with(|| SetEntry { added: 0, removed: 0, elem: json::to_json(it) });
                e.added = e.added.max(stamp.hlc);
            }
        }
        if set.is_empty() || !matches!(value, Some(Value::Array(_))) {
            meta.sets.remove(path);
        } else {
            let mut present: Vec<(&SetEntry, Value)> =
                set.values().filter(|e| e.added > e.removed).map(|e| (e, json::from_json(&e.elem).unwrap_or(Value::Null))).collect();
            present.sort_by_key(|(e, _)| e.added);
            effective = Some(Value::Array(present.into_iter().map(|(_, v)| v).collect()));
        }
    }
    match effective {
        Some(v) => p.set(root, v)?,
        None => {
            p.remove(root);
        }
    }
    meta.fields.insert(path.to_string(), stamp);
    meta.clear_descendants(path, stamp);
    Ok(true)
}

/// Vector clock: actor hex -> highest HLC applied from that actor.
pub type Clock = BTreeMap<String, u64>;

pub fn clock_to_value(c: &Clock) -> Value {
    Value::Map(c.iter().map(|(k, v)| (k.clone(), Value::Int(*v as i64))).collect())
}
pub fn clock_from_value(v: &Value) -> Clock {
    v.as_map().map(|m| m.iter().filter_map(|(k, v)| parse_u64(v).map(|i| (k.clone(), i))).collect()).unwrap_or_default()
}

/// Accept integers or decimal strings (JavaScript clients send values above
/// 2^53 as strings).
pub fn parse_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Int(i) if *i >= 0 => Some(*i as u64),
        Value::Float(f) if *f >= 0.0 => Some(*f as u64),
        Value::Text(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn op(hlc: u64, actor: u8, kind: OpKind) -> Op {
        Op { stamp: Stamp { hlc, actor: [actor; 16] }, seq: 0, collection: "c".into(), doc_id: Value::Text("d".into()), kind }
    }
    fn run(ops: &[Op]) -> Document {
        let mut d = Document::new();
        let mut m = Meta::default();
        for o in ops {
            apply(&mut d, &mut m, o).unwrap();
        }
        d
    }
    #[test]
    fn converges_in_any_order() {
        let ops = vec![
            op(1, 1, OpKind::Insert { doc: mmdb_types::doc! {"title" => "a", "n" => 0i64} }),
            op(5, 2, OpKind::Set { path: "title".into(), value: "b".into() }),
            op(3, 1, OpKind::Set { path: "title".into(), value: "c".into() }),
            op(4, 1, OpKind::Inc { path: "n".into(), delta: 2.0 }),
            op(6, 2, OpKind::Inc { path: "n".into(), delta: 3.0 }),
            op(7, 1, OpKind::AddToSet { path: "tags".into(), elem: "x".into() }),
            op(8, 2, OpKind::AddToSet { path: "tags".into(), elem: "y".into() }),
            op(9, 2, OpKind::RemoveFromSet { path: "tags".into(), elem: "x".into() }),
        ];
        let a = run(&ops);
        let mut rev = ops.clone();
        rev.reverse();
        let b = run(&rev);
        let mut shuffled = ops.clone();
        shuffled.swap(0, 4);
        shuffled.swap(2, 6);
        let c = run(&shuffled);
        assert_eq!(a, b);
        assert_eq!(a, c);
        assert_eq!(a.get("title"), Some(&Value::Text("b".into())));
        assert_eq!(a.get("n"), Some(&Value::Int(5)));
        assert_eq!(a.get("tags"), Some(&Value::Array(vec!["y".into()])));
        let v = op(9, 2, OpKind::Set { path: "x.y".into(), value: 1i64.into() }).to_value();
        assert_eq!(Op::from_value(&v).unwrap().kind, OpKind::Set { path: "x.y".into(), value: 1i64.into() });
    }
    #[test]
    fn delete_and_resurrect() {
        let ops = [
            op(1, 1, OpKind::Insert { doc: mmdb_types::doc! {"a" => 1i64} }),
            op(2, 2, OpKind::Delete),
            op(3, 1, OpKind::Set { path: "b".into(), value: 2i64.into() }),
        ];
        let mut d = Document::new();
        let mut m = Meta::default();
        for o in &ops[..2] {
            apply(&mut d, &mut m, o).unwrap();
        }
        assert!(m.is_deleted());
        apply(&mut d, &mut m, &ops[2]).unwrap();
        assert!(!m.is_deleted());
        assert_eq!(d, mmdb_types::doc! {"b" => 2i64});
    }
}
