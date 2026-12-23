//! Per-connection server cursors for `find`/`aggregate` batching.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use mmdb_types::Value;

pub const IDLE_TIMEOUT: Duration = Duration::from_secs(600);
pub const DEFAULT_FIRST_BATCH: usize = 101;
pub const DEFAULT_NEXT_BATCH: usize = 1000;
/// Soft cap on bytes per batch, approximating MongoDB's 16 MB reply limit.
pub const BATCH_BYTES: usize = 15 << 20;

pub struct Cursor {
    pub ns: String,
    pub docs: VecDeque<Value>,
    pub last_used: Instant,
}

#[derive(Default)]
pub struct CursorTable {
    cursors: HashMap<i64, Cursor>,
    seed: u64,
}

impl CursorTable {
    fn next_id(&mut self) -> i64 {
        if self.seed == 0 {
            self.seed = (mmdb_types::time::now_nanos() as u64) | 1;
        }
        loop {
            // xorshift64*
            let mut x = self.seed;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.seed = x;
            let id = (x.wrapping_mul(0x2545F4914F6CDD1D) >> 1) as i64;
            if id != 0 && !self.cursors.contains_key(&id) {
                return id;
            }
        }
    }

    fn sweep(&mut self) {
        let now = Instant::now();
        self.cursors.retain(|_, c| now.duration_since(c.last_used) < IDLE_TIMEOUT);
    }

    /// Take the first batch from `docs`; if anything remains, store a cursor
    /// and return its id (0 when exhausted or `single_batch`).
    pub fn open(&mut self, ns: String, docs: Vec<Value>, batch_size: Option<usize>, single_batch: bool) -> (Vec<Value>, i64) {
        self.sweep();
        let mut rest: VecDeque<Value> = docs.into();
        let first = take_batch(&mut rest, batch_size.unwrap_or(DEFAULT_FIRST_BATCH));
        if rest.is_empty() || single_batch {
            return (first, 0);
        }
        let id = self.next_id();
        self.cursors.insert(id, Cursor { ns, docs: rest, last_used: Instant::now() });
        (first, id)
    }

    /// Next batch of an open cursor: `None` if the id is unknown.
    pub fn next(&mut self, id: i64, batch_size: Option<usize>) -> Option<(Vec<Value>, i64, String)> {
        self.sweep();
        let c = self.cursors.get_mut(&id)?;
        c.last_used = Instant::now();
        let batch = take_batch(&mut c.docs, batch_size.unwrap_or(DEFAULT_NEXT_BATCH));
        let ns = c.ns.clone();
        if c.docs.is_empty() {
            self.cursors.remove(&id);
            Some((batch, 0, ns))
        } else {
            Some((batch, id, ns))
        }
    }

    pub fn kill(&mut self, id: i64) -> bool {
        self.cursors.remove(&id).is_some()
    }

    pub fn len(&self) -> usize {
        self.cursors.len()
    }
    pub fn is_empty(&self) -> bool {
        self.cursors.is_empty()
    }
}

fn take_batch(q: &mut VecDeque<Value>, max_docs: usize) -> Vec<Value> {
    let mut out = Vec::new();
    let mut bytes = 0usize;
    while out.len() < max_docs.max(1) {
        let Some(front) = q.front() else { break };
        let sz = front.approx_size();
        if !out.is_empty() && bytes + sz > BATCH_BYTES {
            break;
        }
        bytes += sz;
        out.push(q.pop_front().unwrap());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages_and_exhausts() {
        let mut t = CursorTable::default();
        let docs: Vec<Value> = (0..250).map(Value::Int).collect();
        let (first, id) = t.open("db.c".into(), docs, Some(100), false);
        assert_eq!(first.len(), 100);
        assert_ne!(id, 0);
        let (b2, id2, ns) = t.next(id, Some(100)).unwrap();
        assert_eq!((b2.len(), id2, ns.as_str()), (100, id, "db.c"));
        let (b3, id3, _) = t.next(id, Some(100)).unwrap();
        assert_eq!((b3.len(), id3), (50, 0));
        assert!(t.next(id, None).is_none());
        let (_, id) = t.open("db.c".into(), vec![Value::Null; 5], Some(2), true);
        assert_eq!(id, 0);
        assert!(t.is_empty());
    }
}
