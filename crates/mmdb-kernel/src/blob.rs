//! Content-addressed blob store. Objects are hashed with BLAKE3 and stored
//! once under `blob/<hex>.blob`; writes go to a temp file and are renamed
//! into place, so a crash never leaves a partial blob under a valid name.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::{KernelError, Result};

pub struct BlobStore {
    dir: PathBuf,
}

impl BlobStore {
    pub fn open(dir: &Path) -> Result<BlobStore> {
        std::fs::create_dir_all(dir)?;
        Ok(BlobStore { dir: dir.to_path_buf() })
    }

    fn path_for(&self, hash: &[u8; 32]) -> PathBuf {
        self.dir.join(format!("{}.blob", hex::encode(hash)))
    }

    pub fn put(&self, data: &[u8]) -> Result<([u8; 32], u64)> {
        self.put_stream(&mut std::io::Cursor::new(data))
    }

    /// Stream a blob in; returns its hash and length. Deduplicates.
    pub fn put_stream<R: Read>(&self, r: &mut R) -> Result<([u8; 32], u64)> {
        let tmp = self.dir.join(format!(".tmp-{}-{}", std::process::id(), mmdb_types::time::now_nanos()));
        let mut f = OpenOptions::new().create_new(true).write(true).open(&tmp)?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut len = 0u64;
        loop {
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            f.write_all(&buf[..n])?;
            len += n as u64;
        }
        f.sync_all()?;
        drop(f);
        let hash = *hasher.finalize().as_bytes();
        let fin = self.path_for(&hash);
        if fin.exists() {
            let _ = std::fs::remove_file(&tmp);
        } else {
            std::fs::rename(&tmp, &fin)?;
        }
        Ok((hash, len))
    }

    pub fn get(&self, hash: &[u8; 32]) -> Result<Vec<u8>> {
        let mut f = self.open_read(hash)?;
        let mut out = Vec::new();
        f.read_to_end(&mut out)?;
        Ok(out)
    }

    pub fn open_read(&self, hash: &[u8; 32]) -> Result<File> {
        match File::open(self.path_for(hash)) {
            Ok(f) => Ok(f),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(KernelError::BlobNotFound),
            Err(e) => Err(e.into()),
        }
    }

    pub fn exists(&self, hash: &[u8; 32]) -> bool {
        self.path_for(hash).exists()
    }

    pub fn len(&self, hash: &[u8; 32]) -> Result<u64> {
        Ok(std::fs::metadata(self.path_for(hash))?.len())
    }

    pub fn delete(&self, hash: &[u8; 32]) -> Result<()> {
        match std::fs::remove_file(self.path_for(hash)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Verify a blob's content against its name.
    pub fn verify(&self, hash: &[u8; 32]) -> Result<bool> {
        let data = self.get(hash)?;
        Ok(blake3::hash(&data).as_bytes() == hash)
    }

    pub fn list(&self) -> Result<Vec<[u8; 32]>> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(&self.dir)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(h) = name.strip_suffix(".blob") {
                if let Ok(b) = hex::decode(h) {
                    if let Ok(a) = <[u8; 32]>::try_from(b) {
                        out.push(a);
                    }
                }
            }
        }
        Ok(out)
    }
}
