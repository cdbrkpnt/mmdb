use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use mmdb_core::{Engine, EngineError};
use mmdb_kernel::WriteBatch;
use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};

use crate::log::{Entry, RaftLog};
use crate::RaftConfig;

const HEARTBEAT: Duration = Duration::from_millis(50);
const ELECTION_MIN_MS: u64 = 150;
const ELECTION_MAX_MS: u64 = 300;
const PROPOSE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ENTRIES_PER_APPEND: usize = 128;
const RPC_TIMEOUT: Duration = Duration::from_millis(1000);
const SNAPSHOT_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const SNAPSHOT_CHUNK_BYTES: usize = 4 << 20;
/// Peers silent for longer than this do not hold compaction back.
const PEER_LIVENESS: Duration = Duration::from_secs(5);
/// Persist the applied index every this many applied entries.
const APPLIED_PERSIST_EVERY: u64 = 64;

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
struct WireEntry {
    term: u64,
    index: u64,
    ts: u64,
    ops: Vec<(String, Option<String>)>,
}

impl WireEntry {
    fn from_entry(e: &Entry) -> WireEntry {
        let b = base64::engine::general_purpose::STANDARD;
        WireEntry { term: e.term, index: e.index, ts: e.ts, ops: e.batch.ops.iter().map(|(k, v)| (b.encode(k), v.as_ref().map(|v| b.encode(v)))).collect() }
    }
    fn to_entry(&self) -> anyhow::Result<Entry> {
        let b = base64::engine::general_purpose::STANDARD;
        let mut batch = WriteBatch::new();
        for (k, v) in &self.ops {
            batch.ops.push((b.decode(k)?, v.as_ref().map(|v| b.decode(v)).transpose()?));
        }
        Ok(Entry { term: self.term, index: self.index, ts: self.ts, batch })
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
#[serde(tag = "t")]
enum Msg {
    RequestVote {
        term: u64,
        candidate: u64,
        last_log_index: u64,
        last_log_term: u64,
    },
    Vote {
        term: u64,
        granted: bool,
    },
    /// Pre-vote: "would you vote for me at `term`?" without changing any state.
    PreVote {
        term: u64,
        candidate: u64,
        last_log_index: u64,
        last_log_term: u64,
    },
    PreVoteReply {
        term: u64,
        granted: bool,
    },
    Append {
        term: u64,
        leader: u64,
        prev_index: u64,
        prev_term: u64,
        entries: Vec<WireEntry>,
        leader_commit: u64,
    },
    AppendOk {
        term: u64,
        success: bool,
        match_index: u64,
    },
    /// One chunk of a state snapshot: key/value pairs visible at `ts`.
    InstallSnapshot {
        term: u64,
        leader: u64,
        last_index: u64,
        last_term: u64,
        ts: u64,
        chunk_no: u64,
        done: bool,
        entries: Vec<(String, Option<String>)>,
    },
    SnapshotOk {
        term: u64,
        success: bool,
        last_index: u64,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Follower,
    Candidate,
    Leader,
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn election_timeout(&mut self) -> Duration {
        Duration::from_millis(ELECTION_MIN_MS + self.next() % (ELECTION_MAX_MS - ELECTION_MIN_MS))
    }
}

type Waiter = std::sync::mpsc::Sender<mmdb_core::Result<()>>;

struct Raft {
    id: u64,
    peers: Vec<(u64, SocketAddr)>,
    role: Role,
    term: u64,
    voted_for: Option<u64>,
    leader: Option<u64>,
    log: RaftLog,
    commit_index: u64,
    applied_index: u64,
    election_deadline: Instant,
    votes: HashSet<u64>,
    /// Pre-votes collected for `term + 1` during the current timeout.
    prevotes: HashSet<u64>,
    /// Set when a pre-vote round succeeded: the ticker must send real votes.
    needs_vote_round: bool,
    next_index: HashMap<u64, u64>,
    match_index: HashMap<u64, u64>,
    in_flight: HashSet<u64>,
    pending: HashMap<u64, Waiter>,
    rng: Rng,
    engine: Arc<Engine>,
    apply_tx: mpsc::UnboundedSender<Entry>,
    last_heartbeat: Instant,
    keep_tail: usize,
    /// Last successful AppendOk per peer, for the compaction floor.
    last_ok: HashMap<u64, Instant>,
    /// Index of the newest locally proposed entry whose waiter was released
    /// (its store write may still be in progress on this node).
    last_local_applied: Option<u64>,
    /// Entries applied by the applier task since the last persisted applied index.
    applies_since_persist: u64,
    /// When we last heard from a current leader (or were one).
    last_leader_contact: Instant,
}

impl Raft {
    fn majority(&self) -> usize {
        self.peers.len().div_ceil(2) + 1
    }

    /// Drop log entries every live member has applied, keeping `keep_tail`.
    fn maybe_compact(&mut self) {
        let mut floor = self.applied_index;
        if self.role == Role::Leader {
            let now = Instant::now();
            for (p, _) in &self.peers {
                let live = self.last_ok.get(p).map(|t| now.duration_since(*t) < PEER_LIVENESS).unwrap_or(false);
                if live {
                    floor = floor.min(*self.match_index.get(p).unwrap_or(&0));
                }
            }
        }
        let upto = floor.saturating_sub(self.keep_tail as u64);
        let first = self.log.first_index();
        // amortise: only rewrite when a meaningful prefix can go
        if upto >= first && upto - first + 1 >= (self.keep_tail as u64).max(64) {
            if let Err(e) = self.log.compact_to(upto) {
                eprintln!("raft {}: compaction failed: {e}", self.id);
            }
        }
    }

    /// Index and term a snapshot taken now may claim to cover. The newest
    /// locally proposed entry is excluded: its waiter has been released but
    /// the engine may still be writing it.
    fn snapshot_point(&self) -> Option<(u64, u64)> {
        let mut idx = self.applied_index;
        if self.last_local_applied == Some(idx) {
            idx = idx.saturating_sub(1);
        }
        if idx < self.log.snapshot_index() {
            return None;
        }
        let term = self.log.term_at(idx)?;
        Some((idx, term))
    }

    fn note_applied_durably(&mut self, index: u64, force: bool) {
        self.applies_since_persist += 1;
        if force || self.applies_since_persist >= APPLIED_PERSIST_EVERY {
            self.applies_since_persist = 0;
            if let Err(e) = self.log.save_applied(index) {
                eprintln!("raft {}: applied index save failed: {e}", self.id);
            }
        }
    }

    fn persist(&mut self) {
        let (t, v) = (self.term, self.voted_for);
        if let Err(e) = self.log.save_meta(t, v) {
            eprintln!("raft {}: meta save failed: {e}", self.id);
        }
    }

    fn become_follower(&mut self, term: u64, leader: Option<u64>) {
        let was_leader = self.role == Role::Leader;
        if term > self.term {
            self.term = term;
            self.voted_for = None;
            self.persist();
        }
        self.role = Role::Follower;
        self.leader = leader;
        self.election_deadline = Instant::now() + self.rng.election_timeout();
        if was_leader {
            self.engine.set_read_only(true);
            for (_, w) in self.pending.drain() {
                let _ = w.send(Err(EngineError::ReadOnly));
            }
        }
    }

    fn become_candidate(&mut self) {
        self.term += 1;
        self.role = Role::Candidate;
        self.voted_for = Some(self.id);
        self.leader = None;
        self.votes.clear();
        self.votes.insert(self.id);
        self.persist();
        self.election_deadline = Instant::now() + self.rng.election_timeout();
        if self.votes.len() >= self.majority() {
            self.become_leader();
        }
    }

    fn become_leader(&mut self) {
        self.role = Role::Leader;
        self.leader = Some(self.id);
        let next = self.log.last_index() + 1;
        self.next_index = self.peers.iter().map(|(p, _)| (*p, next)).collect();
        self.match_index = self.peers.iter().map(|(p, _)| (*p, 0)).collect();
        self.in_flight.clear();
        // a no-op entry commits everything from earlier terms
        let noop = Entry { term: self.term, index: next, ts: 0, batch: WriteBatch::new() };
        if let Err(e) = self.log.append(&[noop]) {
            eprintln!("raft {}: log append failed: {e}", self.id);
        }
        self.engine.set_read_only(false);
        self.advance_commit();
    }

    fn vote_request(&self) -> Msg {
        Msg::RequestVote { term: self.term, candidate: self.id, last_log_index: self.log.last_index(), last_log_term: self.log.last_term() }
    }

    fn prevote_request(&self) -> Msg {
        Msg::PreVote { term: self.term + 1, candidate: self.id, last_log_index: self.log.last_index(), last_log_term: self.log.last_term() }
    }

    fn heard_from_leader_recently(&self) -> bool {
        self.role == Role::Leader || Instant::now().duration_since(self.last_leader_contact) < Duration::from_millis(ELECTION_MIN_MS)
    }

    /// Election timeout fired: start a pre-vote round (or a real election
    /// for a single-node cluster).
    fn start_prevote(&mut self) {
        self.election_deadline = Instant::now() + self.rng.election_timeout();
        self.prevotes.clear();
        self.prevotes.insert(self.id);
        if self.prevotes.len() >= self.majority() {
            self.become_candidate();
            self.needs_vote_round = self.role == Role::Candidate;
        }
    }

    fn on_prevote_reply(&mut self, from: u64, term: u64, granted: bool) {
        if term > self.term {
            self.become_follower(term, None);
            return;
        }
        if self.role == Role::Leader || !granted {
            return;
        }
        self.prevotes.insert(from);
        if self.prevotes.len() >= self.majority() {
            self.prevotes.clear();
            self.become_candidate();
            self.needs_vote_round = self.role == Role::Candidate;
        }
    }

    fn append_for(&mut self, peer: u64) -> Msg {
        let next = *self.next_index.get(&peer).unwrap_or(&1);
        let prev_index = next - 1;
        let prev_term = self.log.term_at(prev_index).unwrap_or(0);
        let entries = self.log.range_from(next, MAX_ENTRIES_PER_APPEND).iter().map(WireEntry::from_entry).collect();
        Msg::Append { term: self.term, leader: self.id, prev_index, prev_term, entries, leader_commit: self.commit_index }
    }

    /// Leader: recompute the commit index from match indices.
    fn advance_commit(&mut self) {
        if self.role != Role::Leader {
            return;
        }
        let last = self.log.last_index();
        let mut n = last;
        while n > self.commit_index {
            let count = 1 + self.match_index.values().filter(|m| **m >= n).count();
            if count >= self.majority() && self.log.term_at(n) == Some(self.term) {
                self.commit_index = n;
                break;
            }
            n -= 1;
        }
        self.apply_committed();
    }

    fn apply_committed(&mut self) {
        while self.applied_index < self.commit_index {
            let i = self.applied_index + 1;
            let Some(e) = self.log.get(i).cloned() else { break };
            self.applied_index = i;
            if let Some(w) = self.pending.remove(&i) {
                // the engine on this node writes the batch itself once we say so
                if w.send(Ok(())).is_ok() {
                    self.last_local_applied = Some(i);
                    continue;
                }
            }
            if e.batch.ops.is_empty() {
                continue;
            }
            let _ = self.apply_tx.send(e);
        }
        self.maybe_compact();
    }

    fn handle(&mut self, msg: Msg) -> Option<Msg> {
        match msg {
            Msg::PreVote { term, candidate, last_log_index, last_log_term } => {
                let _ = candidate;
                let up_to_date = last_log_term > self.log.last_term() || (last_log_term == self.log.last_term() && last_log_index >= self.log.last_index());
                let granted = term > self.term && up_to_date && !self.heard_from_leader_recently();
                Some(Msg::PreVoteReply { term: self.term, granted })
            }
            Msg::RequestVote { term, candidate, last_log_index, last_log_term } => {
                // A node that recently heard from a live leader ignores
                // elections started by a disconnected or restarted peer, so
                // such a peer cannot depose a healthy leader (Raft §6 check).
                if self.heard_from_leader_recently() && term > self.term && self.voted_for != Some(candidate) {
                    return Some(Msg::Vote { term: self.term, granted: false });
                }
                if term > self.term {
                    self.become_follower(term, None);
                }
                let up_to_date = last_log_term > self.log.last_term() || (last_log_term == self.log.last_term() && last_log_index >= self.log.last_index());
                let granted = term == self.term && up_to_date && (self.voted_for.is_none() || self.voted_for == Some(candidate));
                if granted {
                    self.voted_for = Some(candidate);
                    self.persist();
                    self.election_deadline = Instant::now() + self.rng.election_timeout();
                }
                Some(Msg::Vote { term: self.term, granted })
            }
            Msg::Append { term, leader, prev_index, prev_term, entries, leader_commit } => {
                if term < self.term {
                    return Some(Msg::AppendOk { term: self.term, success: false, match_index: self.log.last_index() });
                }
                if term > self.term || self.role != Role::Follower {
                    self.become_follower(term, Some(leader));
                } else {
                    self.leader = Some(leader);
                    self.election_deadline = Instant::now() + self.rng.election_timeout();
                }
                self.last_leader_contact = Instant::now();
                self.engine.set_read_only(true);
                // consistency check
                if prev_index < self.log.snapshot_index() {
                    // the leader is behind our snapshot: tell it where we are
                    return Some(Msg::AppendOk { term: self.term, success: false, match_index: self.log.snapshot_index() });
                }
                if self.log.term_at(prev_index) != Some(prev_term) {
                    let hint = self.log.last_index().min(prev_index.saturating_sub(1)).max(self.log.snapshot_index());
                    return Some(Msg::AppendOk { term: self.term, success: false, match_index: hint });
                }
                // append, resolving conflicts
                let mut to_append = Vec::new();
                for we in &entries {
                    if we.index <= self.log.snapshot_index() {
                        continue;
                    }
                    match self.log.term_at(we.index) {
                        Some(t) if t == we.term => continue,
                        Some(_) if self.log.truncate_from(we.index).is_err() => {
                            return Some(Msg::AppendOk { term: self.term, success: false, match_index: self.log.last_index() });
                        }
                        _ => {}
                    }
                    match we.to_entry() {
                        Ok(e) => to_append.push(e),
                        Err(_) => return Some(Msg::AppendOk { term: self.term, success: false, match_index: self.log.last_index() }),
                    }
                }
                if !to_append.is_empty() {
                    if let Err(e) = self.log.append(&to_append) {
                        eprintln!("raft {}: append failed: {e}", self.id);
                        return Some(Msg::AppendOk { term: self.term, success: false, match_index: self.log.last_index() });
                    }
                }
                let last_new = entries.last().map(|e| e.index).unwrap_or(prev_index);
                if leader_commit > self.commit_index {
                    self.commit_index = leader_commit.min(last_new).min(self.log.last_index());
                    self.apply_committed();
                }
                Some(Msg::AppendOk { term: self.term, success: true, match_index: last_new })
            }
            Msg::InstallSnapshot { .. } => None, // handled asynchronously by the listener
            Msg::Vote { .. } | Msg::AppendOk { .. } | Msg::SnapshotOk { .. } | Msg::PreVoteReply { .. } => None,
        }
    }

    /// Follower: a snapshot chunk arrived (term checks only; the apply
    /// happens outside the lock). Returns false if the chunk must be refused.
    fn accept_snapshot_chunk(&mut self, term: u64, leader: u64) -> bool {
        if term < self.term {
            return false;
        }
        if term > self.term || self.role != Role::Follower {
            self.become_follower(term, Some(leader));
        } else {
            self.leader = Some(leader);
            self.election_deadline = Instant::now() + self.rng.election_timeout();
        }
        self.last_leader_contact = Instant::now();
        self.engine.set_read_only(true);
        true
    }

    /// Follower: the final chunk has been applied; adopt the snapshot position.
    fn finish_snapshot(&mut self, last_index: u64, last_term: u64) -> anyhow::Result<()> {
        self.log.reset_to_snapshot(last_index, last_term, last_index)?;
        self.commit_index = last_index;
        self.applied_index = last_index;
        self.last_local_applied = None;
        self.applies_since_persist = 0;
        Ok(())
    }

    /// Leader: a snapshot was installed on `peer` up to `last_index`.
    fn on_snapshot_ok(&mut self, peer: u64, term: u64, success: bool, last_index: u64) {
        if term > self.term {
            self.become_follower(term, None);
            return;
        }
        if self.role != Role::Leader || term != self.term {
            return;
        }
        if success {
            self.match_index.insert(peer, last_index);
            self.next_index.insert(peer, last_index + 1);
            self.last_ok.insert(peer, Instant::now());
            self.advance_commit();
        }
    }

    fn on_vote(&mut self, from: u64, term: u64, granted: bool) {
        if term > self.term {
            self.become_follower(term, None);
            return;
        }
        if self.role == Role::Candidate && term == self.term && granted {
            self.votes.insert(from);
            if self.votes.len() >= self.majority() {
                self.become_leader();
            }
        }
    }

    fn on_append_ok(&mut self, from: u64, term: u64, success: bool, match_index: u64) {
        if term > self.term {
            self.become_follower(term, None);
            return;
        }
        if self.role != Role::Leader || term != self.term {
            return;
        }
        self.last_ok.insert(from, Instant::now());
        if success {
            self.match_index.insert(from, match_index);
            self.next_index.insert(from, match_index + 1);
            self.advance_commit();
        } else {
            let ni = self.next_index.entry(from).or_insert(1);
            *ni = (match_index + 1).min(*ni).max(1);
        }
    }

    fn propose(&mut self, ts: u64, batch: WriteBatch, waiter: Waiter) {
        if self.role != Role::Leader {
            let _ = waiter.send(Err(EngineError::ReadOnly));
            return;
        }
        let index = self.log.last_index() + 1;
        let e = Entry { term: self.term, index, ts, batch };
        if let Err(err) = self.log.append(&[e]) {
            let _ = waiter.send(Err(EngineError::Other(format!("raft log: {err}"))));
            return;
        }
        self.pending.insert(index, waiter);
        self.advance_commit(); // single-node clusters commit immediately
    }

    fn status(&self) -> serde_json::Value {
        serde_json::json!({
            "node": self.id,
            "role": format!("{:?}", self.role).to_lowercase(),
            "term": self.term,
            "leader": self.leader,
            "lastIndex": self.log.last_index(),
            "commitIndex": self.commit_index,
            "appliedIndex": self.applied_index,
            "matchIndex": self.match_index,
            "pending": self.pending.len(),
            "firstIndex": self.log.first_index(),
            "snapshotIndex": self.log.snapshot_index(),
            "snapshotTerm": self.log.snapshot_term(),
            "durableAppliedIndex": self.log.meta.applied_index,
            "logBytes": self.log.len_bytes(),
            "keepTail": self.keep_tail,
        })
    }
}

enum Cmd {
    Propose { ts: u64, batch: WriteBatch, waiter: Waiter },
}

pub struct RaftHandle {
    inner: Arc<Mutex<Raft>>,
    peers: Vec<(u64, SocketAddr)>,
    listen: SocketAddr,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Per-connection tasks spawned by the listener; aborted on shutdown so
    /// they release their references and the store lock.
    conn_tasks: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    engine: Arc<Engine>,
}

impl RaftHandle {
    pub fn leader(&self) -> Option<(u64, SocketAddr)> {
        let g = self.inner.lock();
        let id = g.leader?;
        if id == g.id {
            return Some((id, self.listen));
        }
        self.peers.iter().find(|(p, _)| *p == id).copied()
    }
    pub fn is_leader(&self) -> bool {
        self.inner.lock().role == Role::Leader
    }
    pub fn status(&self) -> serde_json::Value {
        self.inner.lock().status()
    }
    /// `status()` plus this node's listen address and the peer list.
    pub fn info(&self) -> serde_json::Value {
        let mut v = self.status();
        if let Some(o) = v.as_object_mut() {
            o.insert("listen".into(), serde_json::Value::String(self.listen.to_string()));
            o.insert("peers".into(), serde_json::Value::Array(self.peers.iter().map(|(id, a)| serde_json::json!({"id": id, "addr": a.to_string()})).collect()));
        }
        v
    }
    /// Stop all Raft tasks; the engine becomes read-only and stays so.
    pub fn shutdown(&self) {
        for t in self.tasks.lock().drain(..) {
            t.abort();
        }
        for t in self.conn_tasks.lock().drain(..) {
            t.abort();
        }
        self.engine.set_commit_hook(None);
        self.engine.set_read_only(true);
        let mut g = self.inner.lock();
        let applied = g.applied_index;
        let _ = g.log.save_applied(applied);
    }
}

impl Drop for RaftHandle {
    fn drop(&mut self) {
        for t in self.tasks.lock().drain(..) {
            t.abort();
        }
        for t in self.conn_tasks.lock().drain(..) {
            t.abort();
        }
    }
}

// ------------------------------------------------------------------ transport

async fn write_frame(s: &mut TcpStream, msg: &Msg) -> anyhow::Result<()> {
    let body = serde_json::to_vec(msg)?;
    s.write_all(&(body.len() as u32).to_be_bytes()).await?;
    s.write_all(&body).await?;
    Ok(())
}

async fn read_frame(s: &mut TcpStream) -> anyhow::Result<Msg> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).await?;
    let n = u32::from_be_bytes(len) as usize;
    if n > 256 << 20 {
        anyhow::bail!("frame too large");
    }
    let mut buf = vec![0u8; n];
    s.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}

type PeerTx = mpsc::UnboundedSender<(Msg, oneshot::Sender<Option<Msg>>)>;

/// One outbound connection per peer; requests are answered in order.
fn spawn_peer_client(addr: SocketAddr) -> (PeerTx, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<(Msg, oneshot::Sender<Option<Msg>>)>();
    let task = tokio::spawn(async move {
        let mut conn: Option<TcpStream> = None;
        while let Some((msg, reply)) = rx.recv().await {
            if conn.is_none() {
                conn = tokio::time::timeout(RPC_TIMEOUT, TcpStream::connect(addr)).await.ok().and_then(|r| r.ok());
                if let Some(c) = &conn {
                    let _ = c.set_nodelay(true);
                }
            }
            let Some(c) = conn.as_mut() else {
                let _ = reply.send(None);
                continue;
            };
            let res = tokio::time::timeout(RPC_TIMEOUT, async {
                write_frame(c, &msg).await?;
                read_frame(c).await
            })
            .await;
            match res {
                Ok(Ok(resp)) => {
                    let _ = reply.send(Some(resp));
                }
                _ => {
                    conn = None;
                    let _ = reply.send(None);
                }
            }
        }
    });
    (tx, task)
}

async fn rpc(tx: &PeerTx, msg: Msg) -> Option<Msg> {
    let (rtx, rrx) = oneshot::channel();
    tx.send((msg, rtx)).ok()?;
    rrx.await.ok().flatten()
}

/// Leader side: scan the store at one timestamp and stream it to `peer` in
/// chunks. The scan runs on a blocking thread and hands chunks over a
/// bounded channel so memory stays at about one chunk.
async fn send_snapshot(raft: Arc<Mutex<Raft>>, peer_tx: Arc<HashMap<u64, PeerTx>>, peer: u64, last_index: u64, last_term: u64) {
    let (engine, id, term) = {
        let g = raft.lock();
        (g.engine.clone(), g.id, g.term)
    };
    let Some(tx) = peer_tx.get(&peer).cloned() else {
        raft.lock().in_flight.remove(&peer);
        return;
    };
    let ts = engine.now_ts();
    let (ctx, mut crx) = mpsc::channel::<anyhow::Result<(Vec<(String, Option<String>)>, bool)>>(2);
    let scan_engine = engine.clone();
    let scanner = tokio::task::spawn_blocking(move || {
        let b64 = base64::engine::general_purpose::STANDARD;
        let run = || -> anyhow::Result<()> {
            let mut it = scan_engine.store.scan(b"", &[0xFF; 64], ts)?;
            let mut chunk: Vec<(String, Option<String>)> = Vec::new();
            let mut bytes = 0usize;
            while let Some(e) = it.next_entry()? {
                bytes += e.key.len() + e.value.len();
                chunk.push((b64.encode(&e.key), Some(b64.encode(&e.value))));
                if bytes >= SNAPSHOT_CHUNK_BYTES {
                    if ctx.blocking_send(Ok((std::mem::take(&mut chunk), false))).is_err() {
                        return Ok(());
                    }
                    bytes = 0;
                }
            }
            let _ = ctx.blocking_send(Ok((chunk, true)));
            Ok(())
        };
        if let Err(e) = run() {
            let _ = ctx.blocking_send(Err(e));
        }
    });
    let mut chunk_no = 0u64;
    let mut ok = false;
    while let Some(item) = crx.recv().await {
        let (entries, done) = match item {
            Ok(x) => x,
            Err(e) => {
                eprintln!("raft {id}: snapshot scan failed: {e}");
                break;
            }
        };
        let msg = Msg::InstallSnapshot { term, leader: id, last_index, last_term, ts, chunk_no, done, entries };
        let (rtx, rrx) = oneshot::channel();
        if tx.send((msg, rtx)).is_err() {
            break;
        }
        let resp = tokio::time::timeout(SNAPSHOT_RPC_TIMEOUT, rrx).await.ok().and_then(|r| r.ok()).flatten();
        match resp {
            Some(Msg::SnapshotOk { term: t, success, last_index: li }) => {
                if t > term || !success {
                    raft.lock().on_snapshot_ok(peer, t, false, li);
                    break;
                }
                if done {
                    ok = true;
                    raft.lock().on_snapshot_ok(peer, t, true, li);
                }
            }
            _ => break,
        }
        chunk_no += 1;
    }
    scanner.abort();
    let mut g = raft.lock();
    g.in_flight.remove(&peer);
    if !ok {
        // retry later from the same position; a heartbeat round will come back here
        g.last_ok.remove(&peer);
    }
}

/// Follower side: apply one snapshot chunk outside the Raft lock.
#[allow(clippy::too_many_arguments)]
async fn handle_snapshot_chunk(
    raft: &Arc<Mutex<Raft>>,
    term: u64,
    leader: u64,
    last_index: u64,
    last_term: u64,
    ts: u64,
    chunk_no: u64,
    done: bool,
    entries: Vec<(String, Option<String>)>,
) -> Msg {
    let (engine, my_term, accepted) = {
        let mut g = raft.lock();
        let accepted = g.accept_snapshot_chunk(term, leader);
        (g.engine.clone(), g.term, accepted)
    };
    if !accepted {
        return Msg::SnapshotOk { term: my_term, success: false, last_index: 0 };
    }
    let _ = chunk_no;
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut batch = WriteBatch::new();
    for (k, v) in entries {
        let (Ok(k), Ok(v)) = (b64.decode(&k), v.as_deref().map(|v| b64.decode(v)).unwrap_or(Ok(Vec::new()))) else {
            return Msg::SnapshotOk { term: my_term, success: false, last_index: 0 };
        };
        batch.put(k, v);
    }
    if !batch.is_empty() {
        let e2 = engine.clone();
        let r = tokio::task::spawn_blocking(move || e2.apply_replicated(ts, &batch)).await;
        if !matches!(r, Ok(Ok(()))) {
            return Msg::SnapshotOk { term: my_term, success: false, last_index: 0 };
        }
    }
    if done {
        let e2 = engine.clone();
        let _ = tokio::task::spawn_blocking(move || e2.reload_catalog()).await;
        let mut g = raft.lock();
        if let Err(e) = g.finish_snapshot(last_index, last_term) {
            eprintln!("raft {}: snapshot finish failed: {e}", g.id);
            return Msg::SnapshotOk { term: g.term, success: false, last_index: 0 };
        }
        return Msg::SnapshotOk { term: g.term, success: true, last_index };
    }
    Msg::SnapshotOk { term: my_term, success: true, last_index }
}

pub(crate) async fn start(engine: Arc<Engine>, cfg: RaftConfig) -> anyhow::Result<RaftHandle> {
    let log = RaftLog::open(&cfg.data_dir.join("raft"))?;
    let (apply_tx, mut apply_rx) = mpsc::unbounded_channel::<Entry>();
    let seed = cfg.node_id.wrapping_mul(0x9E3779B97F4A7C15) ^ (mmdb_types::time::now_nanos() as u64) | 1;
    let mut rng = Rng(seed);
    let term = log.meta.term;
    let voted_for = log.meta.voted_for;
    // Resume from the persisted applied index; entries after it that were
    // written already are re-applied idempotently (same keys and timestamps).
    let applied_floor = log.meta.applied_index.clamp(log.snapshot_index(), log.last_index());
    let raft = Arc::new(Mutex::new(Raft {
        id: cfg.node_id,
        peers: cfg.peers.clone(),
        role: Role::Follower,
        term,
        voted_for,
        leader: None,
        log,
        commit_index: applied_floor,
        applied_index: applied_floor,
        election_deadline: Instant::now() + rng.election_timeout(),
        votes: HashSet::new(),
        prevotes: HashSet::new(),
        needs_vote_round: false,
        next_index: HashMap::new(),
        match_index: HashMap::new(),
        in_flight: HashSet::new(),
        pending: HashMap::new(),
        rng,
        engine: engine.clone(),
        apply_tx,
        last_heartbeat: Instant::now(),
        keep_tail: cfg.keep_tail.max(1),
        last_ok: HashMap::new(),
        last_local_applied: None,
        applies_since_persist: 0,
        last_leader_contact: Instant::now() - Duration::from_secs(60),
    }));
    engine.set_read_only(true);
    let mut tasks = Vec::new();

    // applier: committed entries from other leaders, in order; persists
    // the applied index once the write is durable in the store
    {
        let engine = engine.clone();
        let raft = raft.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(e) = apply_rx.recv().await {
                let engine = engine.clone();
                let index = e.index;
                let r = tokio::task::spawn_blocking(move || engine.apply_replicated(e.ts, &e.batch)).await;
                match r {
                    Ok(Ok(())) => raft.lock().note_applied_durably(index, false),
                    Ok(Err(err)) => eprintln!("raft: apply failed: {err}"),
                    Err(_) => {}
                }
            }
        }));
    }

    // commit hook
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Cmd>();
    {
        let cmd_tx = cmd_tx.clone();
        engine.set_commit_hook(Some(Arc::new(move |ts: u64, batch: &WriteBatch| -> mmdb_core::Result<()> {
            let (wtx, wrx) = std::sync::mpsc::channel();
            cmd_tx.send(Cmd::Propose { ts, batch: WriteBatch { ops: batch.ops.clone() }, waiter: wtx }).map_err(|_| EngineError::ReadOnly)?;
            match wrx.recv_timeout(PROPOSE_TIMEOUT) {
                Ok(r) => r,
                Err(_) => Err(EngineError::Other("replication timed out: no majority".into())),
            }
        })));
    }

    // peer clients
    let peer_tx: HashMap<u64, PeerTx> = cfg
        .peers
        .iter()
        .map(|(id, addr)| {
            let (tx, t) = spawn_peer_client(*addr);
            tasks.push(t);
            (*id, tx)
        })
        .collect();
    let peer_tx = Arc::new(peer_tx);

    // listener
    let listener = TcpListener::bind(cfg.listen).await?;
    let listen = listener.local_addr()?;
    let conn_tasks: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let raft = Arc::downgrade(&raft);
        let conn_tasks = conn_tasks.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { continue };
                let _ = sock.set_nodelay(true);
                let raft = raft.clone();
                let t = tokio::spawn(async move {
                    loop {
                        let Ok(msg) = read_frame(&mut sock).await else { return };
                        // hold the node only while handling a message, so a
                        // shut-down node can be dropped while peers stay connected
                        let Some(raft) = raft.upgrade() else { return };
                        let reply = match msg {
                            Msg::InstallSnapshot { term, leader, last_index, last_term, ts, chunk_no, done, entries } => {
                                Some(handle_snapshot_chunk(&raft, term, leader, last_index, last_term, ts, chunk_no, done, entries).await)
                            }
                            other => raft.lock().handle(other),
                        };
                        drop(raft);
                        if let Some(r) = reply {
                            if write_frame(&mut sock, &r).await.is_err() {
                                return;
                            }
                        }
                    }
                });
                let mut g = conn_tasks.lock();
                g.retain(|t| !t.is_finished());
                g.push(t);
            }
        }));
    }

    // command loop (proposals) and replication trigger
    let (kick_tx, mut kick_rx) = mpsc::unbounded_channel::<()>();
    {
        let raft = raft.clone();
        let kick_tx = kick_tx.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    Cmd::Propose { ts, batch, waiter } => {
                        raft.lock().propose(ts, batch, waiter);
                        let _ = kick_tx.send(());
                    }
                }
            }
        }));
    }

    // ticker: elections, heartbeats, replication
    {
        let raft = raft.clone();
        let peer_tx = peer_tx.clone();
        tasks.push(tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(10));
            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = kick_rx.recv() => {}
                }
                let now = Instant::now();
                let (role, peers_to_send, vote_req) = {
                    let mut g = raft.lock();
                    match g.role {
                        Role::Follower | Role::Candidate => {
                            let peers: Vec<u64> = g.peers.iter().map(|(p, _)| *p).collect();
                            if g.needs_vote_round {
                                g.needs_vote_round = false;
                                (Role::Candidate, peers, Some(g.vote_request()))
                            } else if now >= g.election_deadline {
                                if g.role == Role::Candidate {
                                    // split vote: back to follower and pre-vote again
                                    g.role = Role::Follower;
                                }
                                g.start_prevote();
                                match g.role {
                                    Role::Leader => (Role::Leader, Vec::new(), None),
                                    Role::Candidate => {
                                        g.needs_vote_round = false;
                                        (Role::Candidate, peers, Some(g.vote_request()))
                                    }
                                    Role::Follower => (Role::Follower, peers, Some(g.prevote_request())),
                                }
                            } else {
                                (g.role, Vec::new(), None)
                            }
                        }
                        Role::Leader => {
                            let heartbeat_due = now.duration_since(g.last_heartbeat) >= HEARTBEAT;
                            let last = g.log.last_index();
                            let mut send = Vec::new();
                            for (p, _) in g.peers.clone() {
                                let behind = *g.next_index.get(&p).unwrap_or(&1) <= last;
                                if (heartbeat_due || behind) && !g.in_flight.contains(&p) {
                                    send.push(p);
                                }
                            }
                            if heartbeat_due {
                                g.last_heartbeat = now;
                            }
                            (Role::Leader, send, None)
                        }
                    }
                };
                match role {
                    Role::Candidate => {
                        if let Some(req) = vote_req {
                            for p in peers_to_send {
                                let raft = raft.clone();
                                let peer_tx = peer_tx.clone();
                                let req = req.clone();
                                tokio::spawn(async move {
                                    if let Some(tx) = peer_tx.get(&p) {
                                        if let Some(Msg::Vote { term, granted }) = rpc(tx, req).await {
                                            raft.lock().on_vote(p, term, granted);
                                        }
                                    }
                                });
                            }
                        }
                    }
                    Role::Leader => {
                        for p in peers_to_send {
                            let (msg, snapshot) = {
                                let mut g = raft.lock();
                                g.in_flight.insert(p);
                                let next = *g.next_index.get(&p).unwrap_or(&1);
                                if next <= g.log.snapshot_index() {
                                    // the entries this peer needs are compacted: stream state instead
                                    (None, g.snapshot_point())
                                } else {
                                    (Some(g.append_for(p)), None)
                                }
                            };
                            let raft = raft.clone();
                            let peer_tx = peer_tx.clone();
                            match (msg, snapshot) {
                                (Some(msg), _) => {
                                    tokio::spawn(async move {
                                        let resp = match peer_tx.get(&p) {
                                            Some(tx) => rpc(tx, msg).await,
                                            None => None,
                                        };
                                        let mut g = raft.lock();
                                        g.in_flight.remove(&p);
                                        if let Some(Msg::AppendOk { term, success, match_index }) = resp {
                                            g.on_append_ok(p, term, success, match_index);
                                        }
                                    });
                                }
                                (None, Some((last_index, last_term))) => {
                                    tokio::spawn(async move {
                                        send_snapshot(raft, peer_tx, p, last_index, last_term).await;
                                    });
                                }
                                (None, None) => {
                                    raft.lock().in_flight.remove(&p);
                                }
                            }
                        }
                    }
                    Role::Follower => {
                        if let Some(req) = vote_req {
                            for p in peers_to_send {
                                let raft = raft.clone();
                                let peer_tx = peer_tx.clone();
                                let req = req.clone();
                                tokio::spawn(async move {
                                    if let Some(tx) = peer_tx.get(&p) {
                                        if let Some(Msg::PreVoteReply { term, granted }) = rpc(tx, req).await {
                                            raft.lock().on_prevote_reply(p, term, granted);
                                        }
                                    }
                                });
                            }
                        }
                    }
                }
            }
        }));
    }

    Ok(RaftHandle { inner: raft, peers: cfg.peers.clone(), listen, tasks: Mutex::new(tasks), conn_tasks, engine })
}
