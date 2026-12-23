//! Change log entries and the commit notifier used by change streams and
//! live pipelines.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use mmdb_types::{Document, Value};
use parking_lot::{Condvar, Mutex};

pub struct Notifier {
    gen: AtomicU64,
    lock: Mutex<()>,
    cv: Condvar,
}

impl Default for Notifier {
    fn default() -> Self {
        Self::new()
    }
}

impl Notifier {
    pub fn new() -> Notifier {
        Notifier { gen: AtomicU64::new(0), lock: Mutex::new(()), cv: Condvar::new() }
    }
    pub fn generation(&self) -> u64 {
        self.gen.load(Ordering::Acquire)
    }
    pub fn notify(&self) {
        self.gen.fetch_add(1, Ordering::AcqRel);
        let _g = self.lock.lock();
        self.cv.notify_all();
    }
    /// Block until the generation moves past `seen` or the timeout elapses.
    /// Returns the current generation.
    pub fn wait_past(&self, seen: u64, timeout: Duration) -> u64 {
        let deadline = std::time::Instant::now() + timeout;
        let mut g = self.lock.lock();
        while self.generation() <= seen {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            self.cv.wait_for(&mut g, deadline - now);
        }
        self.generation()
    }
}

/// A committed change as exposed to clients.
#[derive(Clone, Debug)]
pub struct Change {
    pub ts: u64,
    pub collection: String,
    pub id: Value,
    pub op: String,
    pub doc: Option<Document>,
}

impl Change {
    pub fn to_value(&self) -> Value {
        let mut m = Document::new();
        m.insert("ts".into(), Value::Int(self.ts as i64));
        m.insert("time".into(), Value::Timestamp(mmdb_types::hlc::to_nanos(self.ts)));
        m.insert("collection".into(), Value::Text(self.collection.clone()));
        m.insert("id".into(), self.id.clone());
        m.insert("op".into(), Value::Text(self.op.clone()));
        if let Some(d) = &self.doc {
            m.insert("doc".into(), Value::Map(d.clone()));
        }
        Value::Map(m)
    }
}

/// Encoded change-log value: `{op, coll, doc?}`.
pub fn encode_change(coll_name: &str, op: &str, doc: Option<&Document>) -> Vec<u8> {
    let mut m = Document::new();
    m.insert("op".into(), Value::Text(op.to_string()));
    m.insert("coll".into(), Value::Text(coll_name.to_string()));
    if let Some(d) = doc {
        m.insert("doc".into(), Value::Map(d.clone()));
    }
    mmdb_types::mcv::encode(&Value::Map(m))
}

pub fn decode_change(ts: u64, id: Value, b: &[u8]) -> Option<Change> {
    let v = mmdb_types::mcv::decode(b).ok()?;
    let m = v.as_map()?;
    Some(Change {
        ts,
        collection: m.get("coll")?.as_str()?.to_string(),
        id,
        op: m.get("op")?.as_str()?.to_string(),
        doc: m.get("doc").and_then(|d| d.as_map().cloned()),
    })
}
