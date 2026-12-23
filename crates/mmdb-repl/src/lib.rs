//! mmdb-repl: Raft replication of the kernel write stream.
//!
//! The leader's engine runs every commit through a hook that appends the
//! batch to the Raft log and waits until a majority has it; followers apply
//! committed batches with `Engine::apply_replicated` and stay read-only.
//! Transport is length-prefixed JSON over TCP.
//!
//! Log compaction: every node drops the log prefix below
//! `min(applied index, match index of every live peer) - keep_tail`,
//! rewriting `raft/log.bin` atomically. A peer that has not answered for a
//! while does not hold compaction back; when it returns and needs entries
//! that are gone, the leader streams it a state snapshot (InstallSnapshot):
//! the whole key space as visible at one timestamp, applied through
//! `Engine::apply_replicated` without reopening the engine. The follower
//! then holds the current state but loses per-key version history older
//! than the snapshot (time travel on it starts at the snapshot timestamp).
//!
//! The applied index is persisted, so a restarted node resumes from it
//! instead of replaying its whole log. Membership is static.

mod log;
mod node;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use mmdb_core::Engine;

pub use node::RaftHandle;

#[derive(Clone, Debug)]
pub struct RaftConfig {
    pub node_id: u64,
    pub listen: SocketAddr,
    /// Other members: (id, address). Must not include this node.
    pub peers: Vec<(u64, SocketAddr)>,
    /// Directory for `raft/` state (normally the store directory).
    pub data_dir: PathBuf,
    /// Entries kept behind the compaction floor so slow peers can catch up
    /// by AppendEntries instead of a snapshot.
    pub keep_tail: usize,
}

impl Default for RaftConfig {
    fn default() -> Self {
        RaftConfig { node_id: 1, listen: "127.0.0.1:0".parse().unwrap(), peers: Vec::new(), data_dir: PathBuf::from("."), keep_tail: 1000 }
    }
}

/// Start Raft for an engine. Installs the commit hook and manages the
/// engine's read-only flag for the lifetime of the returned handle.
pub async fn start(engine: Arc<Engine>, cfg: RaftConfig) -> anyhow::Result<RaftHandle> {
    node::start(engine, cfg).await
}
