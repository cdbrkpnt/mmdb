//! Immutable sorted segment files.
//!
//! ```text
//! ┌ data blocks: entries + offset table + crc32 each ──────┐
//! │ entry = [klen varint][flag u8][vlen varint][key][value] │
//! │ trailer = [entry offsets u32 * n][n u32]                │
//! ├ index: [n][first_key, offset u64, len u32]* ───────────┤
//! ├ bloom filter over user keys ───────────────────────────┤
//! ├ props: min key, max key, count, min ts, max ts ────────┤
//! └ footer: 6×u64 offsets/lengths, crc32, magic ───────────┘
//! ```

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::cache::BlockCache;
use crate::format::{crc32, get_slice, get_varint, put_varint, Bloom};
use crate::{split_internal, KernelError, Result, Ts};

/// Format 2: blocks carry an entry offset table ("MMDC"). Format 1 ("MMDB") files are refused.
const MAGIC: u32 = 0x4D4D_4443;
const MAGIC_V1: u32 = 0x4D4D_4442;
const FOOTER_LEN: usize = 6 * 8 + 4 + 4;
pub const DEFAULT_BLOCK_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug)]
pub struct IndexEntry {
    pub first_key: Vec<u8>,
    pub offset: u64,
    pub len: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Props {
    pub min_key: Vec<u8>,
    pub max_key: Vec<u8>,
    pub count: u64,
    pub min_ts: Ts,
    pub max_ts: Ts,
    pub bytes: u64,
}

pub struct SegmentWriter {
    file: File,
    path: PathBuf,
    block: Vec<u8>,
    block_offsets: Vec<u32>,
    block_first: Option<Vec<u8>>,
    index: Vec<IndexEntry>,
    offset: u64,
    keys: Vec<Vec<u8>>, // user keys for bloom (deduped at finish)
    props: Props,
    block_bytes: usize,
}

impl SegmentWriter {
    pub fn create(path: &Path, block_bytes: usize) -> Result<SegmentWriter> {
        let file = File::create(path)?;
        Ok(SegmentWriter {
            file,
            path: path.to_path_buf(),
            block: Vec::with_capacity(block_bytes + 1024),
            block_offsets: Vec::new(),
            block_first: None,
            index: Vec::new(),
            offset: 0,
            keys: Vec::new(),
            props: Props { min_ts: Ts::MAX, ..Default::default() },
            block_bytes,
        })
    }

    /// Append an entry. Keys must arrive in strictly increasing order.
    pub fn add(&mut self, ikey: &[u8], value: Option<&[u8]>) -> Result<()> {
        if self.block_first.is_none() {
            self.block_first = Some(ikey.to_vec());
        }
        self.block_offsets.push(self.block.len() as u32);
        put_varint(&mut self.block, ikey.len() as u64);
        self.block.push(if value.is_some() { 0 } else { 1 });
        put_varint(&mut self.block, value.map(|v| v.len()).unwrap_or(0) as u64);
        self.block.extend_from_slice(ikey);
        if let Some(v) = value {
            self.block.extend_from_slice(v);
        }
        let (ukey, ts) = split_internal(ikey);
        if self.keys.last().map(|k| k.as_slice()) != Some(ukey) {
            self.keys.push(ukey.to_vec());
        }
        if self.props.count == 0 {
            self.props.min_key = ikey.to_vec();
        }
        self.props.max_key = ikey.to_vec();
        self.props.count += 1;
        self.props.min_ts = self.props.min_ts.min(ts);
        self.props.max_ts = self.props.max_ts.max(ts);
        if self.block.len() >= self.block_bytes {
            self.flush_block()?;
        }
        Ok(())
    }

    fn flush_block(&mut self) -> Result<()> {
        if self.block.is_empty() {
            return Ok(());
        }
        for off in &self.block_offsets {
            self.block.extend_from_slice(&off.to_le_bytes());
        }
        self.block.extend_from_slice(&(self.block_offsets.len() as u32).to_le_bytes());
        self.block_offsets.clear();
        let crc = crc32(&self.block);
        self.block.extend_from_slice(&crc.to_le_bytes());
        self.file.write_all(&self.block)?;
        self.index.push(IndexEntry { first_key: self.block_first.take().unwrap(), offset: self.offset, len: self.block.len() as u32 });
        self.offset += self.block.len() as u64;
        self.block.clear();
        Ok(())
    }

    pub fn count(&self) -> u64 {
        self.props.count
    }

    pub fn bytes_written(&self) -> u64 {
        self.offset + self.block.len() as u64
    }

    pub fn finish(mut self) -> Result<Props> {
        self.flush_block()?;
        // index
        let mut idx = Vec::new();
        put_varint(&mut idx, self.index.len() as u64);
        for e in &self.index {
            put_varint(&mut idx, e.first_key.len() as u64);
            idx.extend_from_slice(&e.first_key);
            idx.extend_from_slice(&e.offset.to_le_bytes());
            idx.extend_from_slice(&e.len.to_le_bytes());
        }
        let idx_crc = crc32(&idx);
        idx.extend_from_slice(&idx_crc.to_le_bytes());
        let index_off = self.offset;
        self.file.write_all(&idx)?;
        self.offset += idx.len() as u64;
        // bloom
        let mut bloom = Bloom::new(self.keys.len());
        for k in &self.keys {
            bloom.insert(k);
        }
        let mut bb = bloom.to_bytes();
        let bcrc = crc32(&bb);
        bb.extend_from_slice(&bcrc.to_le_bytes());
        let bloom_off = self.offset;
        self.file.write_all(&bb)?;
        self.offset += bb.len() as u64;
        // props
        let mut pb = Vec::new();
        put_varint(&mut pb, self.props.min_key.len() as u64);
        pb.extend_from_slice(&self.props.min_key);
        put_varint(&mut pb, self.props.max_key.len() as u64);
        pb.extend_from_slice(&self.props.max_key);
        pb.extend_from_slice(&self.props.count.to_le_bytes());
        pb.extend_from_slice(&self.props.min_ts.to_le_bytes());
        pb.extend_from_slice(&self.props.max_ts.to_le_bytes());
        let pcrc = crc32(&pb);
        pb.extend_from_slice(&pcrc.to_le_bytes());
        let props_off = self.offset;
        self.file.write_all(&pb)?;
        self.offset += pb.len() as u64;
        // footer
        let mut footer = Vec::with_capacity(FOOTER_LEN);
        for v in [index_off, idx.len() as u64, bloom_off, bb.len() as u64, props_off, pb.len() as u64] {
            footer.extend_from_slice(&v.to_le_bytes());
        }
        let fcrc = crc32(&footer);
        footer.extend_from_slice(&fcrc.to_le_bytes());
        footer.extend_from_slice(&MAGIC.to_le_bytes());
        self.file.write_all(&footer)?;
        self.file.sync_all()?;
        self.props.bytes = self.offset + FOOTER_LEN as u64;
        let _ = &self.path;
        Ok(self.props)
    }
}

/// A verified block with its entry offset table.
pub struct Block {
    bytes: Vec<u8>,
    offsets: Vec<u32>,
}

impl Block {
    fn parse(bytes: Vec<u8>) -> Result<Block> {
        if bytes.len() < 4 {
            return Err(KernelError::Corruption("block too short".into()));
        }
        let n = u32::from_le_bytes(bytes[bytes.len() - 4..].try_into().unwrap()) as usize;
        let table = n.checked_mul(4).and_then(|t| t.checked_add(4)).ok_or_else(|| KernelError::Corruption("block offset table".into()))?;
        if table > bytes.len() {
            return Err(KernelError::Corruption("block offset table out of range".into()));
        }
        let data_len = bytes.len() - table;
        let mut offsets = Vec::with_capacity(n);
        for i in 0..n {
            let o = u32::from_le_bytes(bytes[data_len + 4 * i..data_len + 4 * i + 4].try_into().unwrap());
            if o as usize >= data_len || (i > 0 && o <= offsets[i - 1]) {
                return Err(KernelError::Corruption("block offset table not monotonic".into()));
            }
            offsets.push(o);
        }
        Ok(Block { bytes, offsets })
    }

    pub fn len(&self) -> usize {
        self.offsets.len()
    }
    pub fn is_empty(&self) -> bool {
        self.offsets.is_empty()
    }
    /// Approximate memory held (for the cache budget).
    pub fn weight(&self) -> usize {
        self.bytes.len() + self.offsets.len() * 4 + 48
    }

    /// The key of entry `i`.
    pub fn key(&self, i: usize) -> Result<&[u8]> {
        let mut pos = self.offsets[i] as usize;
        let kl = get_varint(&self.bytes, &mut pos)? as usize;
        pos += 1; // flag
        let _vl = get_varint(&self.bytes, &mut pos)?;
        get_slice(&self.bytes, &mut pos, kl)
    }

    /// Entry `i` as (key, value or None for a tombstone).
    pub fn entry(&self, i: usize) -> Result<(&[u8], Option<&[u8]>)> {
        let mut pos = self.offsets[i] as usize;
        let kl = get_varint(&self.bytes, &mut pos)? as usize;
        let flag = *self.bytes.get(pos).ok_or_else(|| KernelError::Corruption("block entry".into()))?;
        pos += 1;
        let vl = get_varint(&self.bytes, &mut pos)? as usize;
        let k = get_slice(&self.bytes, &mut pos, kl)?;
        let v = get_slice(&self.bytes, &mut pos, vl)?;
        Ok((k, if flag == 0 { Some(v) } else { None }))
    }

    /// Position of the first entry with key >= `ikey` (may equal `len()`).
    pub fn seek(&self, ikey: &[u8]) -> Result<usize> {
        let (mut lo, mut hi) = (0usize, self.offsets.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.key(mid)? < ikey {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }
}

pub struct SegmentReader {
    pub id: u64,
    file: File,
    pub index: Vec<IndexEntry>,
    bloom: Bloom,
    pub props: Props,
    cache: Arc<BlockCache>,
}

impl SegmentReader {
    pub fn open(id: u64, path: &Path, cache: Arc<BlockCache>) -> Result<SegmentReader> {
        let mut file = File::open(path)?;
        let total = file.metadata()?.len();
        if total < FOOTER_LEN as u64 {
            return Err(KernelError::Corruption(format!("segment {id}: too short")));
        }
        file.seek(SeekFrom::End(-(FOOTER_LEN as i64)))?;
        let mut footer = vec![0u8; FOOTER_LEN];
        file.read_exact(&mut footer)?;
        let magic = u32::from_le_bytes(footer[FOOTER_LEN - 4..].try_into().unwrap());
        if magic == MAGIC_V1 {
            return Err(KernelError::Corruption(format!("segment {id}: format 1 file (no block offset tables); rebuild the store with this version")));
        }
        if magic != MAGIC {
            return Err(KernelError::Corruption(format!("segment {id}: bad magic")));
        }
        let fcrc = u32::from_le_bytes(footer[FOOTER_LEN - 8..FOOTER_LEN - 4].try_into().unwrap());
        if crc32(&footer[..FOOTER_LEN - 8]) != fcrc {
            return Err(KernelError::Corruption(format!("segment {id}: footer crc")));
        }
        let u = |i: usize| u64::from_le_bytes(footer[i * 8..i * 8 + 8].try_into().unwrap());
        let (index_off, index_len, bloom_off, bloom_len, props_off, props_len) = (u(0), u(1), u(2), u(3), u(4), u(5));

        let read_section = |file: &File, off: u64, len: u64, what: &str| -> Result<Vec<u8>> {
            if len < 4 || off + len > total {
                return Err(KernelError::Corruption(format!("segment {id}: {what} bounds")));
            }
            let mut buf = vec![0u8; len as usize];
            file.read_exact_at(&mut buf, off)?;
            let body_len = buf.len() - 4;
            let crc = u32::from_le_bytes(buf[body_len..].try_into().unwrap());
            if crc32(&buf[..body_len]) != crc {
                return Err(KernelError::Corruption(format!("segment {id}: {what} crc")));
            }
            buf.truncate(body_len);
            Ok(buf)
        };

        let idx = read_section(&file, index_off, index_len, "index")?;
        let mut pos = 0;
        let n = get_varint(&idx, &mut pos)? as usize;
        let mut index = Vec::with_capacity(n);
        for _ in 0..n {
            let kl = get_varint(&idx, &mut pos)? as usize;
            let first_key = get_slice(&idx, &mut pos, kl)?.to_vec();
            let offset = u64::from_le_bytes(get_slice(&idx, &mut pos, 8)?.try_into().unwrap());
            let len = u32::from_le_bytes(get_slice(&idx, &mut pos, 4)?.try_into().unwrap());
            index.push(IndexEntry { first_key, offset, len });
        }
        let bloom = Bloom::from_bytes(&read_section(&file, bloom_off, bloom_len, "bloom")?)?;
        let pb = read_section(&file, props_off, props_len, "props")?;
        let mut pos = 0;
        let kl = get_varint(&pb, &mut pos)? as usize;
        let min_key = get_slice(&pb, &mut pos, kl)?.to_vec();
        let kl = get_varint(&pb, &mut pos)? as usize;
        let max_key = get_slice(&pb, &mut pos, kl)?.to_vec();
        let count = u64::from_le_bytes(get_slice(&pb, &mut pos, 8)?.try_into().unwrap());
        let min_ts = u64::from_le_bytes(get_slice(&pb, &mut pos, 8)?.try_into().unwrap());
        let max_ts = u64::from_le_bytes(get_slice(&pb, &mut pos, 8)?.try_into().unwrap());
        let props = Props { min_key, max_key, count, min_ts, max_ts, bytes: total };
        Ok(SegmentReader { id, file, index, bloom, props, cache })
    }

    pub fn may_contain_user_key(&self, ukey: &[u8]) -> bool {
        self.bloom.may_contain(ukey)
    }

    /// Whether `[lo, hi)` of internal keys overlaps this segment.
    pub fn overlaps(&self, lo: &[u8], hi: &[u8]) -> bool {
        self.props.min_key.as_slice() < hi && lo <= self.props.max_key.as_slice()
    }

    /// Read and verify a block, through the cache. The parsed offset table
    /// travels with the bytes so iterators never re-scan a block.
    pub fn block(&self, i: usize) -> Result<Arc<Block>> {
        if let Some(b) = self.cache.get(self.id, i as u32) {
            return Ok(b);
        }
        let e = &self.index[i];
        let mut buf = vec![0u8; e.len as usize];
        self.file.read_exact_at(&mut buf, e.offset)?;
        let body = buf.len() - 4;
        let crc = u32::from_le_bytes(buf[body..].try_into().unwrap());
        if crc32(&buf[..body]) != crc {
            return Err(KernelError::Corruption(format!("segment {}: block {} crc", self.id, i)));
        }
        buf.truncate(body);
        let arc = Arc::new(Block::parse(buf).map_err(|e| KernelError::Corruption(format!("segment {}: block {}: {e}", self.id, i)))?);
        self.cache.insert(self.id, i as u32, arc.clone());
        Ok(arc)
    }

    /// Index of the block that may contain `ikey` (the last block whose
    /// first key is <= ikey).
    pub fn block_for(&self, ikey: &[u8]) -> usize {
        match self.index.binary_search_by(|e| e.first_key.as_slice().cmp(ikey)) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) => i - 1,
        }
    }

    /// Decode a parsed block into owned entries.
    pub fn decode_block(block: &Block) -> Result<Vec<(Vec<u8>, Option<Arc<[u8]>>)>> {
        let mut out = Vec::with_capacity(block.len());
        for i in 0..block.len() {
            let (k, v) = block.entry(i)?;
            out.push((k.to_vec(), v.map(Arc::from)));
        }
        Ok(out)
    }

    /// Verify every block checksum.
    pub fn verify(&self) -> Result<u64> {
        let mut n = 0;
        for i in 0..self.index.len() {
            let b = self.block(i)?;
            for j in 0..b.len() {
                b.entry(j)?;
            }
            n += b.len() as u64;
        }
        if n != self.props.count {
            return Err(KernelError::Corruption(format!("segment {}: count {} != {}", self.id, n, self.props.count)));
        }
        Ok(n)
    }
}

/// Streaming iterator over a segment's entries within `[lo, hi)`.
pub struct SegmentIter {
    seg: Arc<SegmentReader>,
    block_no: usize,
    block: Option<Arc<Block>>,
    pos: usize,
    hi: Vec<u8>,
    done: bool,
}

impl SegmentIter {
    pub fn new(seg: Arc<SegmentReader>, lo: &[u8], hi: &[u8]) -> Result<SegmentIter> {
        let mut it = SegmentIter { seg, block_no: 0, block: None, pos: 0, hi: hi.to_vec(), done: false };
        if it.seg.index.is_empty() || !it.seg.overlaps(lo, hi) {
            it.done = true;
            return Ok(it);
        }
        it.block_no = it.seg.block_for(lo);
        it.load_block()?;
        if let Some(b) = &it.block {
            it.pos = b.seek(lo)?;
        }
        Ok(it)
    }

    fn load_block(&mut self) -> Result<()> {
        if self.block_no >= self.seg.index.len() {
            self.done = true;
            self.block = None;
            self.pos = 0;
            return Ok(());
        }
        self.block = Some(self.seg.block(self.block_no)?);
        self.pos = 0;
        Ok(())
    }

    pub fn next_entry(&mut self) -> Result<Option<(Vec<u8>, Option<Arc<[u8]>>)>> {
        loop {
            if self.done {
                return Ok(None);
            }
            if let Some(b) = &self.block {
                if self.pos < b.len() {
                    let (k, v) = b.entry(self.pos)?;
                    if k >= self.hi.as_slice() {
                        self.done = true;
                        return Ok(None);
                    }
                    self.pos += 1;
                    return Ok(Some((k.to_vec(), v.map(Arc::from))));
                }
            }
            self.block_no += 1;
            self.load_block()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal_key;

    fn tmp(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("mmdb-seg-test-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn offset_table_seek_and_boundaries() {
        let dir = tmp("seek");
        let path = dir.join("1.seg");
        // tiny blocks so the segment has many of them
        let mut w = SegmentWriter::create(&path, 256).unwrap();
        let mut keys = Vec::new();
        for i in 0..500u64 {
            let k = internal_key(format!("k{:05}", i * 2).as_bytes(), 7);
            w.add(&k, Some(format!("v{i}").as_bytes())).unwrap();
            keys.push(k);
        }
        let props = w.finish().unwrap();
        assert_eq!(props.count, 500);
        let cache = Arc::new(crate::cache::BlockCache::new(1 << 20));
        let r = Arc::new(SegmentReader::open(1, &path, cache).unwrap());
        assert!(r.index.len() > 10, "expected many blocks, got {}", r.index.len());
        // every block: offsets parse, first/last entries line up with the index
        for (bi, e) in r.index.iter().enumerate() {
            let b = r.block(bi).unwrap();
            assert!(!b.is_empty());
            assert_eq!(b.key(0).unwrap(), e.first_key.as_slice());
            assert_eq!(b.seek(&e.first_key).unwrap(), 0);
            let last = b.key(b.len() - 1).unwrap().to_vec();
            assert_eq!(b.seek(&last).unwrap(), b.len() - 1);
            let mut past = last.clone();
            past.push(0xFF);
            assert_eq!(b.seek(&past).unwrap(), b.len());
        }
        // exact hits, misses between keys, before the first and after the last
        for (i, k) in keys.iter().enumerate() {
            let mut it = SegmentIter::new(r.clone(), k, &[0xFF; 32]).unwrap();
            let (got, v) = it.next_entry().unwrap().unwrap();
            assert_eq!(&got, k, "exact key {i}");
            assert_eq!(v.unwrap().as_ref(), format!("v{i}").as_bytes());
            // a key between this one and the next seeks to the next
            let between = internal_key(format!("k{:05}", i as u64 * 2 + 1).as_bytes(), 7);
            let mut it = SegmentIter::new(r.clone(), &between, &[0xFF; 32]).unwrap();
            match it.next_entry().unwrap() {
                Some((got, _)) => assert_eq!(&got, &keys[i + 1], "between {i}"),
                None => assert_eq!(i, keys.len() - 1),
            }
        }
        let mut it = SegmentIter::new(r.clone(), b"a", &[0xFF; 32]).unwrap();
        assert_eq!(it.next_entry().unwrap().unwrap().0, keys[0]);
        let mut it = SegmentIter::new(r.clone(), b"z", &[0xFF; 32]).unwrap();
        assert!(it.next_entry().unwrap().is_none());
        // full iteration preserves order and count
        let mut it = SegmentIter::new(r.clone(), b"", &[0xFF; 32]).unwrap();
        let mut n = 0;
        let mut prev: Option<Vec<u8>> = None;
        while let Some((k, _)) = it.next_entry().unwrap() {
            if let Some(p) = &prev {
                assert!(p < &k);
            }
            prev = Some(k);
            n += 1;
        }
        assert_eq!(n, 500);
        assert_eq!(r.verify().unwrap(), 500);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_format_is_refused() {
        let dir = tmp("v1");
        let path = dir.join("old.seg");
        let mut w = SegmentWriter::create(&path, 1024).unwrap();
        w.add(&internal_key(b"a", 1), Some(b"x")).unwrap();
        w.finish().unwrap();
        // rewrite the magic to the format-1 value
        let mut bytes = std::fs::read(&path).unwrap();
        let n = bytes.len();
        bytes[n - 4..].copy_from_slice(&MAGIC_V1.to_le_bytes());
        std::fs::write(&path, &bytes).unwrap();
        let cache = Arc::new(crate::cache::BlockCache::new(1 << 20));
        let err = match SegmentReader::open(9, &path, cache) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("format-1 segment was accepted"),
        };
        assert!(err.contains("format 1"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
