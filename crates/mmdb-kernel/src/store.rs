//! The store: ties WAL, memtables, segments, manifest and compaction
//! together behind a versioned key-value API.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AO};
use std::sync::Arc;

use parking_lot::{Condvar, Mutex, RwLock};

use crate::blob::BlobStore;
use crate::cache::BlockCache;
use crate::format::{get_slice, get_varint, put_varint};
use crate::iter::{MergeIter, SnapshotIter, Source};
use crate::manifest::{Manifest, SegmentMeta};
use crate::memtable::Memtable;
use crate::segment::{SegmentIter, SegmentReader, SegmentWriter};
use crate::wal::Wal;
use crate::{internal_key, split_internal, KernelError, Result, Ts};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Durability {
    /// fsync the WAL before acknowledging (default).
    Fsync,
    /// Hand the write to the OS; durable against process crash only.
    OsBuffer,
    /// No WAL writes at all (caches, tests).
    None,
}

#[derive(Clone, Debug)]
pub struct StoreOptions {
    pub memtable_bytes: usize,
    pub cache_bytes: usize,
    pub block_bytes: usize,
    pub segment_target_bytes: u64,
    pub l0_compaction_trigger: usize,
    pub durability: Durability,
    /// Point-in-time restore: ignore WAL records with a commit timestamp
    /// above this value when opening. `None` replays everything.
    pub replay_until: Option<Ts>,
}

impl Default for StoreOptions {
    fn default() -> Self {
        StoreOptions {
            memtable_bytes: 64 << 20,
            cache_bytes: 128 << 20,
            block_bytes: crate::segment::DEFAULT_BLOCK_BYTES,
            segment_target_bytes: 64 << 20,
            l0_compaction_trigger: 4,
            durability: Durability::Fsync,
            replay_until: None,
        }
    }
}

/// Decides, per user key, the oldest version timestamp that must be kept
/// for time travel. Versions older than the floor are dropped at
/// compaction, except the newest one below the floor (the base version
/// visible to a reader at the floor). Return 0 to keep everything.
pub type GcPolicy = Arc<dyn Fn(&[u8]) -> Ts + Send + Sync>;

#[derive(Clone, Debug)]
pub struct Entry {
    pub key: Vec<u8>,
    pub value: Arc<[u8]>,
    pub ts: Ts,
}

#[derive(Default, Clone, Debug)]
pub struct WriteBatch {
    pub ops: Vec<(Vec<u8>, Option<Vec<u8>>)>,
}

impl WriteBatch {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.ops.push((key, Some(value)));
    }
    pub fn delete(&mut self, key: Vec<u8>) {
        self.ops.push((key, None));
    }
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    fn encode(&self, ts: Ts) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + self.ops.len() * 32);
        out.extend_from_slice(&ts.to_le_bytes());
        put_varint(&mut out, self.ops.len() as u64);
        for (k, v) in &self.ops {
            put_varint(&mut out, k.len() as u64);
            out.push(if v.is_some() { 0 } else { 1 });
            put_varint(&mut out, v.as_ref().map(|v| v.len()).unwrap_or(0) as u64);
            out.extend_from_slice(k);
            if let Some(v) = v {
                out.extend_from_slice(v);
            }
        }
        out
    }

    fn decode(b: &[u8]) -> Result<(Ts, WriteBatch)> {
        let mut pos = 0;
        let ts = u64::from_le_bytes(get_slice(b, &mut pos, 8)?.try_into().unwrap());
        let n = get_varint(b, &mut pos)? as usize;
        let mut wb = WriteBatch::new();
        for _ in 0..n {
            let kl = get_varint(b, &mut pos)? as usize;
            let flag = *b.get(pos).ok_or_else(|| KernelError::Corruption("wal entry".into()))?;
            pos += 1;
            let vl = get_varint(b, &mut pos)? as usize;
            let k = get_slice(b, &mut pos, kl)?.to_vec();
            let v = get_slice(b, &mut pos, vl)?.to_vec();
            wb.ops.push((k, if flag == 0 { Some(v) } else { None }));
        }
        Ok((ts, wb))
    }
}

struct Levels {
    /// Newest first; may overlap.
    l0: Vec<Arc<SegmentReader>>,
    /// Sorted by key range; non-overlapping.
    l1: Vec<Arc<SegmentReader>>,
}

struct State {
    active: Arc<Memtable>,
    /// Immutable memtables awaiting flush, newest first, with the WAL
    /// sequence each one came from.
    imm: Vec<(Arc<Memtable>, u64)>,
    levels: Arc<Levels>,
}

struct WalState {
    wal: Wal,
    seq: u64,
}

struct Inner {
    dir: PathBuf,
    opts: StoreOptions,
    cache: Arc<BlockCache>,
    blobs: BlobStore,
    state: RwLock<State>,
    wal: Mutex<WalState>,
    manifest: Mutex<Manifest>,
    snapshots: Mutex<BTreeMap<Ts, usize>>,
    gc: RwLock<Option<GcPolicy>>,
    bg_cv: Condvar,
    bg_lock: Mutex<()>,
    shutdown: AtomicBool,
    max_ts_seen: Mutex<Ts>,
    _lock_file: File,
    stats: Mutex<Stats>,
}

#[derive(Default, Clone, Debug, serde::Serialize)]
pub struct Stats {
    pub writes: u64,
    pub flushes: u64,
    pub compactions: u64,
    pub segments_l0: usize,
    pub segments_l1: usize,
    pub segment_bytes: u64,
    pub memtable_bytes: usize,
    pub immutable_memtables: usize,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_bytes: usize,
    pub wal_bytes: u64,
    pub open_snapshots: usize,
}

pub struct Store {
    inner: Arc<Inner>,
    bg: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// A consistent read view at a timestamp. Holding it pins versions
/// against garbage collection.
pub struct Snapshot {
    inner: Arc<Inner>,
    pub ts: Ts,
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        let mut s = self.inner.snapshots.lock();
        if let Some(n) = s.get_mut(&self.ts) {
            *n -= 1;
            if *n == 0 {
                s.remove(&self.ts);
            }
        }
    }
}

fn wal_path(dir: &Path, seq: u64) -> PathBuf {
    dir.join("wal").join(format!("{seq:08}.wal"))
}
fn seg_path(dir: &Path, id: u64) -> PathBuf {
    dir.join("seg").join(format!("{id:08}.seg"))
}

impl Store {
    pub fn open(dir: &Path, opts: StoreOptions) -> Result<Store> {
        std::fs::create_dir_all(dir.join("wal"))?;
        std::fs::create_dir_all(dir.join("seg"))?;
        let lock_file = File::options().create(true).write(true).truncate(false).open(dir.join("LOCK"))?;
        if lock_file.try_lock().is_err() {
            return Err(KernelError::Locked);
        }
        let cache = Arc::new(BlockCache::new(opts.cache_bytes));
        let manifest = match Manifest::load(dir)? {
            Some(m) => m,
            None => {
                let m = Manifest::new();
                m.save(dir)?;
                m
            }
        };
        // open segments
        let mut l0 = Vec::new();
        let mut l1 = Vec::new();
        for meta in &manifest.segments {
            let r = Arc::new(SegmentReader::open(meta.id, &seg_path(dir, meta.id), cache.clone())?);
            if meta.level == 0 {
                l0.push(r);
            } else {
                l1.push(r);
            }
        }
        l0.sort_by_key(|a| std::cmp::Reverse(a.id)); // newest first
        l1.sort_by(|a, b| a.props.min_key.cmp(&b.props.min_key));
        // remove orphan segment files (crash between write and manifest)
        let known: std::collections::HashSet<u64> = manifest.segments.iter().map(|s| s.id).collect();
        for e in std::fs::read_dir(dir.join("seg"))? {
            let e = e?;
            if let Some(id) = e.file_name().to_string_lossy().strip_suffix(".seg").and_then(|s| s.parse::<u64>().ok()) {
                if !known.contains(&id) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        // replay WAL files with seq >= manifest.wal_seq, in order
        let mut wal_seqs: Vec<u64> = std::fs::read_dir(dir.join("wal"))?
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_string_lossy().strip_suffix(".wal").and_then(|s| s.parse::<u64>().ok()))
            .filter(|s| *s >= manifest.wal_seq)
            .collect();
        wal_seqs.sort();
        let active = Arc::new(Memtable::new());
        let mut max_ts = manifest.last_ts;
        let mut imm = Vec::new();
        let mut replayed_into_active = false;
        for (i, seq) in wal_seqs.iter().enumerate() {
            let p = wal_path(dir, *seq);
            let (records, intact_len) = Wal::read_all(&p)?;
            if intact_len < std::fs::metadata(&p)?.len() {
                Wal::truncate_to(&p, intact_len)?;
            }
            let target = if i + 1 == wal_seqs.len() {
                replayed_into_active = true;
                active.clone()
            } else {
                Arc::new(Memtable::new())
            };
            for rec in records {
                let (ts, wb) = WriteBatch::decode(&rec)?;
                if opts.replay_until.map(|u| ts > u).unwrap_or(false) {
                    continue;
                }
                max_ts = max_ts.max(ts);
                target.insert_batch(wb.ops.into_iter().map(|(k, v)| (internal_key(&k, ts), v.map(Arc::from))).collect());
            }
            if i + 1 != wal_seqs.len() {
                imm.insert(0, (target, *seq));
            }
        }
        let cur_seq = if replayed_into_active { *wal_seqs.last().unwrap() } else { manifest.wal_seq.max(wal_seqs.last().copied().unwrap_or(0) + 1) };
        let wal = Wal::open(&wal_path(dir, cur_seq))?;
        let blobs = BlobStore::open(&dir.join("blob"))?;
        let inner = Arc::new(Inner {
            dir: dir.to_path_buf(),
            opts,
            cache,
            blobs,
            state: RwLock::new(State { active, imm, levels: Arc::new(Levels { l0, l1 }) }),
            wal: Mutex::new(WalState { wal, seq: cur_seq }),
            manifest: Mutex::new(manifest),
            snapshots: Mutex::new(BTreeMap::new()),
            gc: RwLock::new(None),
            bg_cv: Condvar::new(),
            bg_lock: Mutex::new(()),
            shutdown: AtomicBool::new(false),
            max_ts_seen: Mutex::new(max_ts),
            _lock_file: lock_file,
            stats: Mutex::new(Stats::default()),
        });
        let bg_inner = inner.clone();
        let bg = std::thread::Builder::new().name("mmdb-bg".into()).spawn(move || background_loop(bg_inner))?;
        let store = Store { inner, bg: Mutex::new(Some(bg)) };
        if !store.inner.state.read().imm.is_empty() {
            store.inner.bg_cv.notify_all();
        }
        Ok(store)
    }

    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }
    pub fn blobs(&self) -> &BlobStore {
        &self.inner.blobs
    }
    pub fn options(&self) -> &StoreOptions {
        &self.inner.opts
    }

    /// Highest commit timestamp ever written to this store.
    pub fn max_ts(&self) -> Ts {
        *self.inner.max_ts_seen.lock()
    }

    pub fn set_gc_policy(&self, policy: GcPolicy) {
        *self.inner.gc.write() = Some(policy);
    }

    /// Opaque metadata stored in the manifest.
    pub fn meta(&self) -> serde_json::Value {
        self.inner.manifest.lock().extra.clone()
    }
    pub fn set_meta(&self, v: serde_json::Value) -> Result<()> {
        let mut m = self.inner.manifest.lock();
        m.extra = v;
        m.save(&self.inner.dir)
    }

    /// Apply a batch at commit timestamp `ts`. The caller (the transaction
    /// manager) is responsible for timestamps being monotonic.
    pub fn write(&self, batch: &WriteBatch, ts: Ts, durability: Durability) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let entries: Vec<(Vec<u8>, Option<Arc<[u8]>>)> =
            batch.ops.iter().map(|(k, v)| (internal_key(k, ts), v.as_ref().map(|v| Arc::from(v.as_slice())))).collect();
        let payload = batch.encode(ts);
        let need_flush;
        {
            // WAL append and memtable insert happen under one lock so that
            // a rotation can never separate them.
            let mut w = self.inner.wal.lock();
            if durability != Durability::None {
                w.wal.append(&payload)?;
                if durability == Durability::Fsync {
                    w.wal.sync()?;
                }
            }
            let st = self.inner.state.read();
            st.active.insert_batch(entries);
            need_flush = st.active.approx_bytes() >= self.inner.opts.memtable_bytes;
            drop(st);
            let mut m = self.inner.max_ts_seen.lock();
            if ts > *m {
                *m = ts;
            }
        }
        self.inner.stats.lock().writes += 1;
        if need_flush {
            self.rotate()?;
        }
        Ok(())
    }

    /// Freeze the active memtable and start a new WAL file.
    fn rotate(&self) -> Result<()> {
        let mut w = self.inner.wal.lock();
        let mut st = self.inner.state.write();
        if st.active.is_empty() {
            return Ok(());
        }
        // Back-pressure: do not let immutable memtables pile up unbounded.
        while st.imm.len() >= 3 {
            drop(st);
            drop(w);
            std::thread::sleep(std::time::Duration::from_millis(5));
            w = self.inner.wal.lock();
            st = self.inner.state.write();
        }
        let old_seq = w.seq;
        let new_seq = old_seq + 1;
        w.wal.sync()?;
        w.wal = Wal::open(&wal_path(&self.inner.dir, new_seq))?;
        w.seq = new_seq;
        let old = std::mem::replace(&mut st.active, Arc::new(Memtable::new()));
        st.imm.insert(0, (old, old_seq));
        drop(st);
        drop(w);
        self.inner.bg_cv.notify_all();
        Ok(())
    }

    /// Flush everything in memory to segments and wait for it.
    pub fn flush(&self) -> Result<()> {
        self.rotate()?;
        loop {
            if self.inner.state.read().imm.is_empty() {
                return Ok(());
            }
            self.inner.bg_cv.notify_all();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Run compaction now and wait for it.
    pub fn compact(&self) -> Result<()> {
        self.flush()?;
        compact_once(&self.inner, true)
    }

    pub fn snapshot(&self, ts: Ts) -> Snapshot {
        *self.inner.snapshots.lock().entry(ts).or_insert(0) += 1;
        Snapshot { inner: self.inner.clone(), ts }
    }

    pub fn min_snapshot(&self) -> Option<Ts> {
        self.inner.snapshots.lock().keys().next().copied()
    }

    /// Newest version of a key visible at `ts`.
    pub fn get(&self, key: &[u8], ts: Ts) -> Result<Option<Entry>> {
        get_at(&self.inner, key, ts)
    }

    /// Scan user keys in `[lo, hi)` as visible at `ts`.
    pub fn scan(&self, lo: &[u8], hi: &[u8], ts: Ts) -> Result<ScanIter> {
        scan_at(&self.inner, lo, hi, ts)
    }

    /// All versions of a key, newest first: (ts, value or None for delete).
    pub fn versions(&self, key: &[u8]) -> Result<Vec<(Ts, Option<Arc<[u8]>>)>> {
        let lo = internal_key(key, Ts::MAX);
        let hi = user_key_end(key);
        let mut it = merge_sources(&self.inner, &lo, &hi)?;
        let mut out = Vec::new();
        while let Some((ikey, v)) = it.next_entry()? {
            let (u, vts) = split_internal(&ikey);
            if u == key {
                out.push((vts, v));
            }
        }
        Ok(out)
    }

    /// Commit timestamp of the newest version of a key, if any.
    pub fn latest_ts(&self, key: &[u8]) -> Result<Option<Ts>> {
        let lo = internal_key(key, Ts::MAX);
        let hi = user_key_end(key);
        let mut it = merge_sources(&self.inner, &lo, &hi)?;
        while let Some((ikey, _)) = it.next_entry()? {
            let (u, vts) = split_internal(&ikey);
            if u == key {
                return Ok(Some(vts));
            }
        }
        Ok(None)
    }

    pub fn stats(&self) -> Stats {
        let mut s = self.inner.stats.lock().clone();
        let st = self.inner.state.read();
        s.segments_l0 = st.levels.l0.len();
        s.segments_l1 = st.levels.l1.len();
        s.segment_bytes = st.levels.l0.iter().chain(st.levels.l1.iter()).map(|r| r.props.bytes).sum();
        s.memtable_bytes = st.active.approx_bytes();
        s.immutable_memtables = st.imm.len();
        let (h, m, b) = self.inner.cache.stats();
        s.cache_hits = h;
        s.cache_misses = m;
        s.cache_bytes = b;
        s.wal_bytes = self.inner.wal.lock().wal.len();
        s.open_snapshots = self.inner.snapshots.lock().len();
        s
    }

    /// Verify every segment checksum and every blob. Returns a report.
    pub fn verify(&self) -> Result<Vec<String>> {
        let mut report = Vec::new();
        let levels = self.inner.state.read().levels.clone();
        for r in levels.l0.iter().chain(levels.l1.iter()) {
            match r.verify() {
                Ok(n) => report.push(format!("segment {:08}: ok ({n} entries)", r.id)),
                Err(e) => report.push(format!("segment {:08}: FAILED {e}", r.id)),
            }
        }
        for h in self.inner.blobs.list()? {
            match self.inner.blobs.verify(&h) {
                Ok(true) => report.push(format!("blob {}: ok", hex::encode(h))),
                Ok(false) => report.push(format!("blob {}: FAILED hash mismatch", hex::encode(h))),
                Err(e) => report.push(format!("blob {}: FAILED {e}", hex::encode(h))),
            }
        }
        Ok(report)
    }

    /// Write a consistent copy of the store to `dest`: segments are
    /// hard-linked (falling back to copy), the manifest and WAL are copied.
    pub fn backup_to(&self, dest: &Path) -> Result<()> {
        self.flush()?;
        std::fs::create_dir_all(dest.join("seg"))?;
        std::fs::create_dir_all(dest.join("wal"))?;
        std::fs::create_dir_all(dest.join("blob"))?;
        let _w = self.inner.wal.lock(); // hold writes still while we copy the manifest + wal
        let m = self.inner.manifest.lock().clone();
        for s in &m.segments {
            let src = seg_path(&self.inner.dir, s.id);
            let dst = seg_path(dest, s.id);
            if std::fs::hard_link(&src, &dst).is_err() {
                std::fs::copy(&src, &dst)?;
            }
        }
        for h in self.inner.blobs.list()? {
            let name = format!("{}.blob", hex::encode(h));
            let src = self.inner.dir.join("blob").join(&name);
            let dst = dest.join("blob").join(&name);
            if std::fs::hard_link(&src, &dst).is_err() {
                std::fs::copy(&src, &dst)?;
            }
        }
        for e in std::fs::read_dir(self.inner.dir.join("wal"))? {
            let e = e?;
            std::fs::copy(e.path(), dest.join("wal").join(e.file_name()))?;
        }
        m.save(dest)?;
        Ok(())
    }

    /// Point-in-time restore: build a new store at `dest` holding exactly
    /// the state visible at `until` in the store at `src` (a backup or a
    /// closed store). Versions newer than `until` are left out; the result
    /// is a clean single-version store at timestamp `until`.
    pub fn restore_to(src: &Path, dest: &Path, until: Ts, opts: StoreOptions) -> Result<()> {
        // Open the source via a scratch copy so the original stays untouched.
        let scratch = dest.with_extension("restore-src");
        let _ = std::fs::remove_dir_all(&scratch);
        copy_dir(src, &scratch)?;
        let source = Store::open(&scratch, StoreOptions { replay_until: Some(until), ..opts.clone() })?;
        if dest.exists() && std::fs::read_dir(dest)?.next().is_some() {
            return Err(KernelError::Other(format!("destination {} is not empty", dest.display())));
        }
        let target = Store::open(dest, StoreOptions { replay_until: None, ..opts })?;
        let mut it = source.scan(b"", &[0xFF; 64], until)?;
        let mut wb = WriteBatch::new();
        let mut bytes = 0usize;
        while let Some(e) = it.next_entry()? {
            bytes += e.key.len() + e.value.len();
            wb.put(e.key, e.value.to_vec());
            if bytes > 8 << 20 {
                target.write(&wb, until, Durability::OsBuffer)?;
                wb = WriteBatch::new();
                bytes = 0;
            }
        }
        if !wb.is_empty() {
            target.write(&wb, until, Durability::OsBuffer)?;
        }
        target.set_meta(source.meta())?;
        for h in source.blobs().list()? {
            let data = source.blobs().get(&h)?;
            target.blobs().put(&data)?;
        }
        target.flush()?;
        target.close()?;
        source.close()?;
        let _ = std::fs::remove_dir_all(&scratch);
        Ok(())
    }

    pub fn close(self) -> Result<()> {
        self.inner.shutdown.store(true, AO::SeqCst);
        self.inner.bg_cv.notify_all();
        if let Some(h) = self.bg.lock().take() {
            let _ = h.join();
        }
        self.inner.wal.lock().wal.sync()?;
        Ok(())
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.inner.shutdown.store(true, AO::SeqCst);
        self.inner.bg_cv.notify_all();
        if let Some(h) = self.bg.lock().take() {
            let _ = h.join();
        }
        let _ = self.inner.wal.lock().wal.sync();
    }
}

fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let p = e.path();
        let name = e.file_name();
        if name == "LOCK" {
            continue;
        }
        if p.is_dir() {
            copy_dir(&p, &dst.join(name))?;
        } else {
            std::fs::copy(&p, dst.join(name))?;
        }
    }
    Ok(())
}

fn user_key_end(key: &[u8]) -> Vec<u8> {
    let mut hi = internal_key(key, 0);
    hi.push(0);
    hi
}

/// Build merge sources over internal key range `[lo, hi)`, newest first.
fn merge_sources(inner: &Arc<Inner>, lo: &[u8], hi: &[u8]) -> Result<MergeIter> {
    let (active, imm, levels) = {
        let st = inner.state.read();
        (st.active.clone(), st.imm.clone(), st.levels.clone())
    };
    let mut sources = Vec::new();
    sources.push(Source::Vec { items: active.range(lo, hi), pos: 0 });
    for (m, _) in &imm {
        sources.push(Source::Vec { items: m.range(lo, hi), pos: 0 });
    }
    for seg in &levels.l0 {
        if seg.overlaps(lo, hi) {
            sources.push(Source::Segment(SegmentIter::new(seg.clone(), lo, hi)?));
        }
    }
    for seg in &levels.l1 {
        if seg.overlaps(lo, hi) {
            sources.push(Source::Segment(SegmentIter::new(seg.clone(), lo, hi)?));
        }
    }
    MergeIter::new(sources)
}

fn get_at(inner: &Arc<Inner>, key: &[u8], ts: Ts) -> Result<Option<Entry>> {
    let lo = internal_key(key, ts);
    let hi = user_key_end(key);
    let (active, imm, levels) = {
        let st = inner.state.read();
        (st.active.clone(), st.imm.clone(), st.levels.clone())
    };
    let mut best: Option<(Vec<u8>, Option<Arc<[u8]>>)> = None;
    let mut consider = |cand: Option<(Vec<u8>, Option<Arc<[u8]>>)>| {
        if let Some((k, v)) = cand {
            if split_internal(&k).0 != key {
                return;
            }
            if best.as_ref().map(|(bk, _)| k < *bk).unwrap_or(true) {
                best = Some((k, v));
            }
        }
    };
    consider(active.first_in(&lo, &hi));
    for (m, _) in &imm {
        consider(m.first_in(&lo, &hi));
    }
    for seg in levels.l0.iter() {
        if !seg.overlaps(&lo, &hi) || !seg.may_contain_user_key(key) {
            continue;
        }
        let mut it = SegmentIter::new(seg.clone(), &lo, &hi)?;
        consider(it.next_entry()?);
    }
    // L1 is sorted and non-overlapping, and compaction never splits one
    // user key across segments: binary search for the one candidate.
    if !levels.l1.is_empty() {
        let idx = levels.l1.partition_point(|s| s.props.min_key.as_slice() <= lo.as_slice());
        for cand in [idx.checked_sub(1), Some(idx)].into_iter().flatten() {
            if let Some(seg) = levels.l1.get(cand) {
                if seg.overlaps(&lo, &hi) && seg.may_contain_user_key(key) {
                    let mut it = SegmentIter::new(seg.clone(), &lo, &hi)?;
                    consider(it.next_entry()?);
                }
            }
        }
    }
    Ok(best.and_then(|(k, v)| {
        let (_, vts) = split_internal(&k);
        v.map(|value| Entry { key: key.to_vec(), value, ts: vts })
    }))
}

pub struct ScanIter {
    inner: SnapshotIter,
    lo: Vec<u8>,
    hi: Vec<u8>,
}

impl ScanIter {
    pub fn next_entry(&mut self) -> Result<Option<Entry>> {
        while let Some((k, v, ts)) = self.inner.next_visible()? {
            if k.as_slice() < self.lo.as_slice() || k.as_slice() >= self.hi.as_slice() {
                continue;
            }
            return Ok(Some(Entry { key: k, value: v, ts }));
        }
        Ok(None)
    }
    pub fn collect_all(mut self) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        while let Some(e) = self.next_entry()? {
            out.push(e);
        }
        Ok(out)
    }
}

fn scan_at(inner: &Arc<Inner>, lo: &[u8], hi: &[u8], ts: Ts) -> Result<ScanIter> {
    let merge = merge_sources(inner, lo, hi)?;
    Ok(ScanIter { inner: SnapshotIter::new(merge, ts), lo: lo.to_vec(), hi: hi.to_vec() })
}

// ---------------------------------------------------------------- background

fn background_loop(inner: Arc<Inner>) {
    loop {
        {
            let mut g = inner.bg_lock.lock();
            let has_work = !inner.state.read().imm.is_empty() || inner.state.read().levels.l0.len() >= inner.opts.l0_compaction_trigger;
            if !has_work && !inner.shutdown.load(AO::SeqCst) {
                inner.bg_cv.wait_for(&mut g, std::time::Duration::from_millis(500));
            }
        }
        if inner.shutdown.load(AO::SeqCst) && inner.state.read().imm.is_empty() {
            return;
        }
        if let Err(e) = flush_one(&inner) {
            eprintln!("mmdb: flush failed: {e}");
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        if inner.state.read().levels.l0.len() >= inner.opts.l0_compaction_trigger {
            if let Err(e) = compact_once(&inner, false) {
                eprintln!("mmdb: compaction failed: {e}");
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }
    }
}

fn flush_one(inner: &Arc<Inner>) -> Result<()> {
    let (mem, wal_seq) = {
        let st = inner.state.read();
        match st.imm.last() {
            Some((m, seq)) => (m.clone(), *seq),
            None => return Ok(()),
        }
    };
    let entries = mem.drain_sorted();
    let id = {
        let mut m = inner.manifest.lock();
        let id = m.next_segment_id;
        m.next_segment_id += 1;
        m.save(&inner.dir)?;
        id
    };
    let path = seg_path(&inner.dir, id);
    let mut w = SegmentWriter::create(&path, inner.opts.block_bytes)?;
    for (k, v) in &entries {
        w.add(k, v.as_deref())?;
    }
    let props = w.finish()?;
    let reader = Arc::new(SegmentReader::open(id, &path, inner.cache.clone())?);
    {
        let mut m = inner.manifest.lock();
        m.segments.push(SegmentMeta { id, level: 0, bytes: props.bytes, count: props.count, min_ts: props.min_ts, max_ts: props.max_ts });
        m.wal_seq = wal_seq + 1;
        m.last_ts = m.last_ts.max(props.max_ts);
        m.save(&inner.dir)?;
        let mut st = inner.state.write();
        st.imm.pop();
        let mut l0 = st.levels.l0.clone();
        l0.insert(0, reader);
        st.levels = Arc::new(Levels { l0, l1: st.levels.l1.clone() });
    }
    Wal::remove(&wal_path(&inner.dir, wal_seq))?;
    inner.stats.lock().flushes += 1;
    Ok(())
}

/// Merge all of L0 and L1 into a fresh, non-overlapping L1, applying the
/// GC policy. `force` compacts even below the trigger.
fn compact_once(inner: &Arc<Inner>, force: bool) -> Result<()> {
    let levels = inner.state.read().levels.clone();
    if levels.l0.is_empty() && !force {
        return Ok(());
    }
    if levels.l0.is_empty() && levels.l1.len() <= 1 && !force {
        return Ok(());
    }
    if levels.l0.is_empty() && levels.l1.is_empty() {
        return Ok(());
    }
    let gc = inner.gc.read().clone();
    let min_snapshot = inner.snapshots.lock().keys().next().copied().unwrap_or(Ts::MAX);
    let floor_for = |ukey: &[u8]| -> Ts {
        let policy = gc.as_ref().map(|g| g(ukey)).unwrap_or(0);
        policy.min(min_snapshot)
    };

    let lo: Vec<u8> = Vec::new();
    let hi: Vec<u8> = vec![0xFF; 64];
    let mut sources = Vec::new();
    for seg in &levels.l0 {
        sources.push(Source::Segment(SegmentIter::new(seg.clone(), &lo, &hi)?));
    }
    for seg in &levels.l1 {
        sources.push(Source::Segment(SegmentIter::new(seg.clone(), &lo, &hi)?));
    }
    let mut merge = MergeIter::new(sources)?;

    let mut new_metas: Vec<SegmentMeta> = Vec::new();
    let mut new_readers: Vec<Arc<SegmentReader>> = Vec::new();
    let mut writer: Option<(u64, PathBuf, SegmentWriter)> = None;
    let mut cur_user: Option<Vec<u8>> = None;
    let mut cur_floor: Ts = 0;
    let mut below_floor_kept = false;

    let finish_writer = |w: Option<(u64, PathBuf, SegmentWriter)>, metas: &mut Vec<SegmentMeta>, readers: &mut Vec<Arc<SegmentReader>>| -> Result<()> {
        if let Some((id, path, w)) = w {
            if w.count() == 0 {
                drop(w);
                let _ = std::fs::remove_file(&path);
                return Ok(());
            }
            let props = w.finish()?;
            readers.push(Arc::new(SegmentReader::open(id, &path, inner.cache.clone())?));
            metas.push(SegmentMeta { id, level: 1, bytes: props.bytes, count: props.count, min_ts: props.min_ts, max_ts: props.max_ts });
        }
        Ok(())
    };

    while let Some((ikey, value)) = merge.next_entry()? {
        let (ukey, vts) = split_internal(&ikey);
        let new_key = cur_user.as_deref() != Some(ukey);
        if new_key {
            cur_user = Some(ukey.to_vec());
            cur_floor = floor_for(ukey);
            below_floor_kept = false;
            // split segments only at user-key boundaries
            if writer.as_ref().map(|(_, _, w)| w.bytes_written() >= inner.opts.segment_target_bytes).unwrap_or(false) {
                finish_writer(writer.take(), &mut new_metas, &mut new_readers)?;
            }
        }
        let keep = if vts >= cur_floor {
            true
        } else if !below_floor_kept {
            below_floor_kept = true;
            // the base version at the floor; a tombstone here is dead at the bottom level
            value.is_some()
        } else {
            false
        };
        if !keep {
            continue;
        }
        if writer.is_none() {
            let id = {
                let mut m = inner.manifest.lock();
                let id = m.next_segment_id;
                m.next_segment_id += 1;
                m.save(&inner.dir)?;
                id
            };
            let path = seg_path(&inner.dir, id);
            writer = Some((id, path.clone(), SegmentWriter::create(&path, inner.opts.block_bytes)?));
        }
        writer.as_mut().unwrap().2.add(&ikey, value.as_deref())?;
    }
    finish_writer(writer.take(), &mut new_metas, &mut new_readers)?;

    let old_ids: Vec<u64> = levels.l0.iter().chain(levels.l1.iter()).map(|r| r.id).collect();
    {
        let mut m = inner.manifest.lock();
        m.segments.retain(|s| !old_ids.contains(&s.id));
        m.segments.extend(new_metas.iter().cloned());
        m.save(&inner.dir)?;
        let mut st = inner.state.write();
        // L0 segments added while we compacted (flushed meanwhile) stay in L0.
        let l0: Vec<Arc<SegmentReader>> = st.levels.l0.iter().filter(|r| !old_ids.contains(&r.id)).cloned().collect();
        new_readers.sort_by(|a, b| a.props.min_key.cmp(&b.props.min_key));
        st.levels = Arc::new(Levels { l0, l1: new_readers });
    }
    for id in old_ids {
        inner.cache.evict_segment(id);
        let _ = std::fs::remove_file(seg_path(&inner.dir, id));
    }
    inner.stats.lock().compactions += 1;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("mmdb-kernel-test-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    fn small_opts() -> StoreOptions {
        StoreOptions { memtable_bytes: 4096, segment_target_bytes: 8192, l0_compaction_trigger: 3, cache_bytes: 1 << 20, ..Default::default() }
    }

    #[test]
    fn write_read_versions_and_recovery() {
        let dir = tmp("basic");
        let store = Store::open(&dir, StoreOptions::default()).unwrap();
        let mut wb = WriteBatch::new();
        wb.put(b"a".to_vec(), b"1".to_vec());
        wb.put(b"b".to_vec(), b"1".to_vec());
        store.write(&wb, 10, Durability::Fsync).unwrap();
        let mut wb = WriteBatch::new();
        wb.put(b"a".to_vec(), b"2".to_vec());
        wb.delete(b"b".to_vec());
        store.write(&wb, 20, Durability::Fsync).unwrap();
        assert_eq!(store.get(b"a", 15).unwrap().unwrap().value.as_ref(), b"1");
        assert_eq!(store.get(b"a", 25).unwrap().unwrap().value.as_ref(), b"2");
        assert!(store.get(b"b", 25).unwrap().is_none());
        assert_eq!(store.get(b"b", 15).unwrap().unwrap().value.as_ref(), b"1");
        assert_eq!(store.versions(b"a").unwrap().len(), 2);
        assert_eq!(store.latest_ts(b"a").unwrap(), Some(20));
        let all = store.scan(b"", b"zzz", 25).unwrap().collect_all().unwrap();
        assert_eq!(all.len(), 1);
        drop(store);
        // reopen: WAL replay
        let store = Store::open(&dir, StoreOptions::default()).unwrap();
        assert_eq!(store.get(b"a", 25).unwrap().unwrap().value.as_ref(), b"2");
        assert_eq!(store.max_ts(), 20);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flush_compact_and_gc() {
        let dir = tmp("compact");
        let store = Store::open(&dir, small_opts()).unwrap();
        for i in 0..2000u64 {
            let mut wb = WriteBatch::new();
            wb.put(format!("k{:05}", i % 200).into_bytes(), format!("v{i}").into_bytes());
            store.write(&wb, i + 1, Durability::None).unwrap();
        }
        store.flush().unwrap();
        let st = store.stats();
        assert!(st.flushes > 0, "{st:?}");
        // keep only versions newer than ts 1500 (plus base)
        store.set_gc_policy(Arc::new(|_k| 1500));
        store.compact().unwrap();
        for i in 0..200u64 {
            let k = format!("k{:05}", i).into_bytes();
            let e = store.get(&k, 5000).unwrap().unwrap();
            let last = 1800 + i; // last write to key i: i + 9*200 = i + 1800, ts = that + 1
            assert_eq!(e.value.as_ref(), format!("v{last}").as_bytes(), "key {i}");
        }
        let vs = store.versions(b"k00000").unwrap();
        assert!(vs.len() <= 4, "{vs:?}");
        // reads at a snapshot inside the window see the right version
        let e = store.get(b"k00000", 1601).unwrap().unwrap();
        assert_eq!(e.value.as_ref(), b"v1600");
        let st = store.stats();
        assert_eq!(st.segments_l0, 0);
        assert!(st.segments_l1 >= 1);
        drop(store);
        let store = Store::open(&dir, small_opts()).unwrap();
        assert_eq!(store.get(b"k00007", 5000).unwrap().unwrap().value.as_ref(), b"v1807");
        assert!(store.verify().unwrap().iter().all(|l| l.contains("ok")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn torn_wal_tail_is_truncated() {
        let dir = tmp("torn");
        {
            let store = Store::open(&dir, StoreOptions::default()).unwrap();
            let mut wb = WriteBatch::new();
            wb.put(b"x".to_vec(), b"1".to_vec());
            store.write(&wb, 1, Durability::Fsync).unwrap();
        }
        // append garbage to the WAL
        let wal = dir.join("wal").join("00000001.wal");
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&wal).unwrap();
        f.write_all(&[9, 0, 0, 0, 1, 2, 3, 4, 5]).unwrap();
        drop(f);
        let store = Store::open(&dir, StoreOptions::default()).unwrap();
        assert_eq!(store.get(b"x", 5).unwrap().unwrap().value.as_ref(), b"1");
        let mut wb = WriteBatch::new();
        wb.put(b"y".to_vec(), b"2".to_vec());
        store.write(&wb, 2, Durability::Fsync).unwrap();
        drop(store);
        let store = Store::open(&dir, StoreOptions::default()).unwrap();
        assert_eq!(store.get(b"y", 5).unwrap().unwrap().value.as_ref(), b"2");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn point_in_time_restore() {
        let dir = tmp("pitr");
        let store = Store::open(&dir, StoreOptions::default()).unwrap();
        for ts in 1..=30u64 {
            let mut wb = WriteBatch::new();
            wb.put(format!("k{}", ts % 5).into_bytes(), format!("v{ts}").into_bytes());
            store.write(&wb, ts, Durability::OsBuffer).unwrap();
        }
        let backup = tmp("pitr-backup");
        store.backup_to(&backup).unwrap();
        drop(store);
        let dest = tmp("pitr-dest");
        Store::restore_to(&backup, &dest, 17, StoreOptions::default()).unwrap();
        let restored = Store::open(&dest, StoreOptions::default()).unwrap();
        // state at ts 17: k0..k4 hold the last write at or before 17
        assert_eq!(restored.get(b"k2", u64::MAX).unwrap().unwrap().value.as_ref(), b"v17");
        assert_eq!(restored.get(b"k3", u64::MAX).unwrap().unwrap().value.as_ref(), b"v13");
        assert_eq!(restored.get(b"k4", u64::MAX).unwrap().unwrap().value.as_ref(), b"v14");
        assert_eq!(restored.versions(b"k2").unwrap().len(), 1);
        for d in [dir, backup, dest] {
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn blobs() {
        let dir = tmp("blob");
        let store = Store::open(&dir, StoreOptions::default()).unwrap();
        let (h, n) = store.blobs().put(b"hello world").unwrap();
        assert_eq!(n, 11);
        assert_eq!(store.blobs().get(&h).unwrap(), b"hello world");
        let (h2, _) = store.blobs().put(b"hello world").unwrap();
        assert_eq!(h, h2);
        assert!(store.blobs().verify(&h).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
