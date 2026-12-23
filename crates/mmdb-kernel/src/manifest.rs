//! The manifest records which segment files make up the store and where
//! WAL replay must start. It is a small JSON document written atomically
//! (temp file + fsync + rename) so the store is always consistent on disk.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;

use crate::Result;

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct SegmentMeta {
    pub id: u64,
    pub level: u8,
    pub bytes: u64,
    pub count: u64,
    pub min_ts: u64,
    pub max_ts: u64,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub store_id: String,
    pub next_segment_id: u64,
    /// WAL files with sequence >= this are replayed on open.
    pub wal_seq: u64,
    /// Highest commit timestamp known to be in segments (an HLC floor).
    pub last_ts: u64,
    pub segments: Vec<SegmentMeta>,
    /// Opaque engine-level metadata (catalog pointers, actor id, clocks).
    #[serde(default)]
    pub extra: serde_json::Value,
}

impl Manifest {
    pub fn new() -> Manifest {
        Manifest {
            format: 1,
            store_id: format!("{:032x}", crate::format::hash64(&mmdb_types::time::now_nanos().to_le_bytes(), 7) as u128),
            next_segment_id: 1,
            wal_seq: 1,
            last_ts: 0,
            segments: Vec::new(),
            extra: serde_json::Value::Null,
        }
    }

    pub fn load(dir: &Path) -> Result<Option<Manifest>> {
        let p = dir.join("MANIFEST");
        if !p.exists() {
            return Ok(None);
        }
        let s = std::fs::read_to_string(&p)?;
        Ok(Some(serde_json::from_str(&s)?))
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        let tmp = dir.join("MANIFEST.tmp");
        let fin = dir.join("MANIFEST");
        {
            let mut f = OpenOptions::new().create(true).write(true).truncate(true).open(&tmp)?;
            f.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &fin)?;
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    }
}
