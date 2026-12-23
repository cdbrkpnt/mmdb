//! Persistent Raft log and metadata.
//!
//! `raft/log.bin`: append-only records `[len u32][crc32 u32][body]` with
//! body = `[term u64][index u64][ts u64][n u32]{[klen u32][flag u8][vlen u32][key][value]}*`.
//! `raft/meta.json`: `{term, voted_for, snapshot_index, snapshot_term,
//! applied_index}` written atomically.
//!
//! Compaction drops the log prefix up to `snapshot_index`: the in-memory
//! `entries` then start at `snapshot_index + 1`. Meta is written before the
//! log file is rewritten, so a crash in between only leaves extra records
//! that `open` skips.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use mmdb_kernel::WriteBatch;

#[derive(Clone, Debug)]
pub struct Entry {
    pub term: u64,
    pub index: u64,
    pub ts: u64,
    pub batch: WriteBatch,
}

pub fn encode_entry(e: &Entry) -> Vec<u8> {
    let mut b = Vec::with_capacity(32 + e.batch.ops.len() * 32);
    b.extend_from_slice(&e.term.to_le_bytes());
    b.extend_from_slice(&e.index.to_le_bytes());
    b.extend_from_slice(&e.ts.to_le_bytes());
    b.extend_from_slice(&(e.batch.ops.len() as u32).to_le_bytes());
    for (k, v) in &e.batch.ops {
        b.extend_from_slice(&(k.len() as u32).to_le_bytes());
        b.push(if v.is_some() { 0 } else { 1 });
        b.extend_from_slice(&(v.as_ref().map(|v| v.len()).unwrap_or(0) as u32).to_le_bytes());
        b.extend_from_slice(k);
        if let Some(v) = v {
            b.extend_from_slice(v);
        }
    }
    b
}

pub fn decode_entry(b: &[u8]) -> anyhow::Result<Entry> {
    let mut pos = 0usize;
    let u64_at = |pos: &mut usize| -> anyhow::Result<u64> {
        let s = b.get(*pos..*pos + 8).ok_or_else(|| anyhow::anyhow!("truncated entry"))?;
        *pos += 8;
        Ok(u64::from_le_bytes(s.try_into().unwrap()))
    };
    let term = u64_at(&mut pos)?;
    let index = u64_at(&mut pos)?;
    let ts = u64_at(&mut pos)?;
    let n = u32::from_le_bytes(b.get(pos..pos + 4).ok_or_else(|| anyhow::anyhow!("truncated"))?.try_into().unwrap()) as usize;
    pos += 4;
    let mut batch = WriteBatch::new();
    for _ in 0..n {
        let kl = u32::from_le_bytes(b.get(pos..pos + 4).ok_or_else(|| anyhow::anyhow!("truncated"))?.try_into().unwrap()) as usize;
        pos += 4;
        let flag = *b.get(pos).ok_or_else(|| anyhow::anyhow!("truncated"))?;
        pos += 1;
        let vl = u32::from_le_bytes(b.get(pos..pos + 4).ok_or_else(|| anyhow::anyhow!("truncated"))?.try_into().unwrap()) as usize;
        pos += 4;
        let k = b.get(pos..pos + kl).ok_or_else(|| anyhow::anyhow!("truncated"))?.to_vec();
        pos += kl;
        let v = b.get(pos..pos + vl).ok_or_else(|| anyhow::anyhow!("truncated"))?.to_vec();
        pos += vl;
        batch.ops.push((k, if flag == 0 { Some(v) } else { None }));
    }
    Ok(Entry { term, index, ts, batch })
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Meta {
    pub term: u64,
    pub voted_for: Option<u64>,
    /// Last index covered by compaction or an installed snapshot.
    #[serde(default)]
    pub snapshot_index: u64,
    #[serde(default)]
    pub snapshot_term: u64,
    /// Highest index known to be applied to the store (durably).
    #[serde(default)]
    pub applied_index: u64,
}

fn frame(body: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc32fast::hash(body).to_le_bytes());
    out.extend_from_slice(body);
}

pub struct RaftLog {
    dir: PathBuf,
    file: File,
    /// Entries with index > meta.snapshot_index, contiguous.
    entries: Vec<Entry>,
    /// byte offset of each entry record in the file
    offsets: Vec<u64>,
    len_bytes: u64,
    pub meta: Meta,
}

impl RaftLog {
    pub fn open(dir: &Path) -> anyhow::Result<RaftLog> {
        std::fs::create_dir_all(dir)?;
        let meta: Meta = match std::fs::read_to_string(dir.join("meta.json")) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
            Err(_) => Meta::default(),
        };
        let log_path = dir.join("log.bin");
        let mut entries: Vec<Entry> = Vec::new();
        let mut offsets = Vec::new();
        let mut valid_len = 0u64;
        let mut needs_rewrite = false;
        if log_path.exists() {
            let mut buf = Vec::new();
            File::open(&log_path)?.read_to_end(&mut buf)?;
            let mut pos = 0usize;
            while pos + 8 <= buf.len() {
                let len = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
                let crc = u32::from_le_bytes(buf[pos + 4..pos + 8].try_into().unwrap());
                if pos + 8 + len > buf.len() {
                    break;
                }
                let body = &buf[pos + 8..pos + 8 + len];
                if crc32fast::hash(body) != crc {
                    break;
                }
                match decode_entry(body) {
                    Ok(e) => {
                        if e.index <= meta.snapshot_index {
                            // compacted on disk after meta was saved; drop
                            needs_rewrite = true;
                        } else if entries.last().map(|l| l.index + 1 != e.index).unwrap_or(e.index != meta.snapshot_index + 1) {
                            // gap or stale prefix: everything from here on is unusable
                            break;
                        } else {
                            offsets.push(pos as u64);
                            entries.push(e);
                        }
                    }
                    Err(_) => break,
                }
                pos += 8 + len;
                valid_len = pos as u64;
            }
        }
        let mut log = RaftLog { dir: dir.to_path_buf(), file: File::open("/dev/null")?, entries, offsets, len_bytes: valid_len, meta };
        if needs_rewrite {
            log.rewrite()?;
        } else {
            let file = OpenOptions::new().create(true).append(true).read(true).open(&log_path)?;
            if file.metadata()?.len() != valid_len {
                file.set_len(valid_len)?;
            }
            log.file = file;
        }
        Ok(log)
    }

    fn write_meta(&self) -> anyhow::Result<()> {
        let tmp = self.dir.join("meta.json.tmp");
        {
            let mut f = File::create(&tmp)?;
            f.write_all(serde_json::to_string(&self.meta)?.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, self.dir.join("meta.json"))?;
        Ok(())
    }

    pub fn save_meta(&mut self, term: u64, voted_for: Option<u64>) -> anyhow::Result<()> {
        self.meta.term = term;
        self.meta.voted_for = voted_for;
        self.write_meta()
    }

    /// Persist the durably applied index (monotonic).
    pub fn save_applied(&mut self, applied: u64) -> anyhow::Result<()> {
        if applied <= self.meta.applied_index {
            return Ok(());
        }
        self.meta.applied_index = applied;
        self.write_meta()
    }

    /// Rewrite `log.bin` from the in-memory entries: temp file, fsync, rename.
    fn rewrite(&mut self) -> anyhow::Result<()> {
        let tmp = self.dir.join("log.bin.tmp");
        let mut buf = Vec::new();
        let mut offsets = Vec::with_capacity(self.entries.len());
        for e in &self.entries {
            offsets.push(buf.len() as u64);
            frame(&encode_entry(e), &mut buf);
        }
        {
            let mut f = File::create(&tmp)?;
            f.write_all(&buf)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, self.dir.join("log.bin"))?;
        if let Ok(d) = File::open(&self.dir) {
            let _ = d.sync_all();
        }
        self.file = OpenOptions::new().append(true).read(true).open(self.dir.join("log.bin"))?;
        self.offsets = offsets;
        self.len_bytes = buf.len() as u64;
        Ok(())
    }

    pub fn snapshot_index(&self) -> u64 {
        self.meta.snapshot_index
    }
    pub fn snapshot_term(&self) -> u64 {
        self.meta.snapshot_term
    }
    /// Index of the first retained entry (snapshot_index + 1).
    pub fn first_index(&self) -> u64 {
        self.meta.snapshot_index + 1
    }
    pub fn len_bytes(&self) -> u64 {
        self.len_bytes
    }
    pub fn last_index(&self) -> u64 {
        self.entries.last().map(|e| e.index).unwrap_or(self.meta.snapshot_index)
    }
    pub fn last_term(&self) -> u64 {
        self.entries.last().map(|e| e.term).unwrap_or(self.meta.snapshot_term)
    }
    fn slot(&self, index: u64) -> Option<usize> {
        if index <= self.meta.snapshot_index {
            return None;
        }
        let i = (index - self.meta.snapshot_index - 1) as usize;
        if i < self.entries.len() {
            Some(i)
        } else {
            None
        }
    }
    /// Term of an index: 0 for index 0, the snapshot term at the snapshot
    /// index, `None` for compacted or unknown indices.
    pub fn term_at(&self, index: u64) -> Option<u64> {
        if index == 0 {
            return Some(0);
        }
        if index == self.meta.snapshot_index {
            return Some(self.meta.snapshot_term);
        }
        self.slot(index).map(|i| self.entries[i].term)
    }
    pub fn get(&self, index: u64) -> Option<&Entry> {
        self.slot(index).map(|i| &self.entries[i])
    }
    pub fn range_from(&self, from: u64, max: usize) -> Vec<Entry> {
        match self.slot(from) {
            Some(i) => self.entries[i..].iter().take(max).cloned().collect(),
            None => Vec::new(),
        }
    }

    /// Append entries (indices must continue the log); fsync.
    pub fn append(&mut self, new: &[Entry]) -> anyhow::Result<()> {
        if new.is_empty() {
            return Ok(());
        }
        let mut buf = Vec::new();
        for e in new {
            if e.index != self.last_index() + 1 {
                anyhow::bail!("append out of order: {} after {}", e.index, self.last_index());
            }
            self.offsets.push(self.len_bytes + buf.len() as u64);
            frame(&encode_entry(e), &mut buf);
            self.entries.push(e.clone());
        }
        self.file.write_all(&buf)?;
        self.file.sync_data()?;
        self.len_bytes += buf.len() as u64;
        Ok(())
    }

    /// Remove every entry with index >= `from`.
    pub fn truncate_from(&mut self, from: u64) -> anyhow::Result<()> {
        let Some(i) = self.slot(from) else { return Ok(()) };
        let off = self.offsets[i];
        self.entries.truncate(i);
        self.offsets.truncate(i);
        self.file.set_len(off)?;
        self.file.sync_all()?;
        self.len_bytes = off;
        Ok(())
    }

    /// Drop every entry with index <= `upto` (which must be a retained index).
    pub fn compact_to(&mut self, upto: u64) -> anyhow::Result<()> {
        if upto <= self.meta.snapshot_index || upto > self.last_index() {
            return Ok(());
        }
        let term = self.term_at(upto).unwrap_or(0);
        let keep_from = self.slot(upto).map(|i| i + 1).unwrap_or(self.entries.len());
        self.meta.snapshot_index = upto;
        self.meta.snapshot_term = term;
        self.write_meta()?; // meta first: extra records on disk are skipped on open
        self.entries.drain(..keep_from);
        self.rewrite()
    }

    /// Replace the whole log by an installed snapshot's position.
    pub fn reset_to_snapshot(&mut self, index: u64, term: u64, applied: u64) -> anyhow::Result<()> {
        self.meta.snapshot_index = index;
        self.meta.snapshot_term = term;
        self.meta.applied_index = applied;
        self.write_meta()?;
        self.entries.clear();
        self.rewrite()
    }
}
