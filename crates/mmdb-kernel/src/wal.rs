//! Write-ahead log. Each record is `[len u32][crc32 u32][payload]`;
//! recovery stops at the first record whose length or CRC does not match,
//! which handles torn writes at the tail.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::format::crc32;
use crate::{KernelError, Result};

pub struct Wal {
    file: File,
    path: PathBuf,
    len: u64,
}

impl Wal {
    pub fn open(path: &Path) -> Result<Wal> {
        let file = OpenOptions::new().create(true).append(true).read(true).open(path)?;
        let len = file.metadata()?.len();
        Ok(Wal { file, path: path.to_path_buf(), len })
    }

    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&mut self, payload: &[u8]) -> Result<()> {
        let mut rec = Vec::with_capacity(payload.len() + 8);
        rec.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        rec.extend_from_slice(&crc32(payload).to_le_bytes());
        rec.extend_from_slice(payload);
        self.file.write_all(&rec)?;
        self.len += rec.len() as u64;
        Ok(())
    }

    pub fn sync(&mut self) -> Result<()> {
        self.file.sync_data()?;
        Ok(())
    }

    /// Read every intact record. Returns the records and the byte offset
    /// at which the log was truncated (equal to the file length when it
    /// was fully intact).
    pub fn read_all(path: &Path) -> Result<(Vec<Vec<u8>>, u64)> {
        let mut f = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
            Err(e) => return Err(e.into()),
        };
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos + 8 <= buf.len() {
            let len = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
            let crc = u32::from_le_bytes(buf[pos + 4..pos + 8].try_into().unwrap());
            if pos + 8 + len > buf.len() {
                break;
            }
            let payload = &buf[pos + 8..pos + 8 + len];
            if crc32(payload) != crc {
                break;
            }
            out.push(payload.to_vec());
            pos += 8 + len;
        }
        Ok((out, pos as u64))
    }

    /// Truncate a log that had a torn tail so new records append cleanly.
    pub fn truncate_to(path: &Path, len: u64) -> Result<()> {
        let f = OpenOptions::new().write(true).open(path)?;
        f.set_len(len)?;
        f.sync_all()?;
        Ok(())
    }

    pub fn remove(path: &Path) -> Result<()> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(KernelError::Io(e)),
        }
    }
}
