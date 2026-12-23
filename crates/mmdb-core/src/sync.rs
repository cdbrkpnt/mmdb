//! Peer sync for mergeable collections. A peer is anything that can
//! report its clock, serve operations since a clock, and accept
//! operations: another engine in the same process, an HTTP server, or a
//! client SDK. The exchange is symmetric and idempotent.

use mmdb_types::{Document, Value};

use crate::crdt::{clock_from_value, clock_to_value, Clock, Op};
use crate::engine::Engine;
use crate::error::Result;

pub trait SyncPeer {
    fn clock(&self) -> Result<Clock>;
    /// Ops with stamps beyond `since`, oldest first, at most `limit`.
    fn pull(&self, since: &Clock, collections: Option<&[String]>, limit: usize) -> Result<Vec<Op>>;
    /// Apply ops; returns the peer's clock afterwards.
    fn push(&self, ops: &[Op]) -> Result<Clock>;
}

/// Direct in-process peer.
pub struct LocalPeer<'a>(pub &'a Engine);

impl SyncPeer for LocalPeer<'_> {
    fn clock(&self) -> Result<Clock> {
        self.0.clock()
    }
    fn pull(&self, since: &Clock, collections: Option<&[String]>, limit: usize) -> Result<Vec<Op>> {
        self.0.ops_since(since, collections, None, limit)
    }
    fn push(&self, ops: &[Op]) -> Result<Clock> {
        self.0.apply_remote_ops(ops)?;
        self.0.clock()
    }
}

#[derive(Debug, Default, Clone)]
pub struct SyncReport {
    pub pushed: usize,
    pub pulled: usize,
    pub rounds: usize,
}

/// Bidirectional sync: send what the peer lacks, receive what we lack.
pub fn sync_with(engine: &Engine, peer: &dyn SyncPeer, collections: Option<&[String]>, batch: usize) -> Result<SyncReport> {
    let mut report = SyncReport::default();
    // push
    let mut their_clock = peer.clock()?;
    loop {
        let ops = engine.ops_since(&their_clock, collections, None, batch)?;
        if ops.is_empty() {
            break;
        }
        report.pushed += ops.len();
        their_clock = peer.push(&ops)?;
        report.rounds += 1;
        if report.rounds > 10_000 {
            break;
        }
    }
    // pull
    let mut our_clock = engine.clock()?;
    loop {
        let ops = peer.pull(&our_clock, collections, batch)?;
        if ops.is_empty() {
            break;
        }
        report.pulled += ops.len();
        engine.apply_remote_ops(&ops)?;
        for op in &ops {
            let a = hex::encode(op.stamp.actor);
            let e = our_clock.entry(a).or_insert(0);
            *e = (*e).max(op.stamp.hlc);
        }
        report.rounds += 1;
        if report.rounds > 20_000 {
            break;
        }
    }
    Ok(report)
}

// ---- wire helpers shared by server and clients

pub fn ops_to_value(ops: &[Op]) -> Value {
    Value::Array(ops.iter().map(|o| o.to_value()).collect())
}
pub fn ops_from_value(v: &Value) -> Result<Vec<Op>> {
    v.as_array().ok_or_else(|| crate::error::EngineError::bad("ops must be an array"))?.iter().map(Op::from_value).collect()
}
pub fn pull_response(ops: &[Op], clock: &Clock) -> Value {
    let mut m = Document::new();
    m.insert("ops".into(), ops_to_value(ops));
    m.insert("clock".into(), clock_to_value(clock));
    Value::Map(m)
}
pub fn clock_of(v: &Value) -> Clock {
    clock_from_value(v)
}
