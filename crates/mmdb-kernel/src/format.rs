//! Small binary helpers shared by the WAL and segment formats.

use crate::{KernelError, Result};

pub fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub fn get_varint(b: &[u8], pos: &mut usize) -> Result<u64> {
    let mut v: u64 = 0;
    let mut shift = 0;
    loop {
        let byte = *b.get(*pos).ok_or_else(|| KernelError::Corruption("truncated varint".into()))?;
        *pos += 1;
        v |= ((byte & 0x7F) as u64) << shift;
        if byte & 0x80 == 0 {
            return Ok(v);
        }
        shift += 7;
        if shift > 63 {
            return Err(KernelError::Corruption("varint overflow".into()));
        }
    }
}

pub fn get_slice<'a>(b: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8]> {
    let end = pos.checked_add(n).ok_or_else(|| KernelError::Corruption("overflow".into()))?;
    let s = b.get(*pos..end).ok_or_else(|| KernelError::Corruption("truncated".into()))?;
    *pos = end;
    Ok(s)
}

pub fn crc32(b: &[u8]) -> u32 {
    crc32fast::hash(b)
}

/// A fast 64-bit hash (xxhash-like mixing via splitmix) for filters and
/// cache keys. Not cryptographic.
pub fn hash64(b: &[u8], seed: u64) -> u64 {
    let mut h = seed ^ 0x9E3779B97F4A7C15 ^ (b.len() as u64);
    let (chunks, rest) = b.as_chunks::<8>();
    for c in chunks {
        let v = u64::from_le_bytes(*c);
        h ^= v;
        h = h.wrapping_mul(0xBF58476D1CE4E5B9);
        h ^= h >> 31;
    }
    if !rest.is_empty() {
        let mut buf = [0u8; 8];
        buf[..rest.len()].copy_from_slice(rest);
        h ^= u64::from_le_bytes(buf);
        h = h.wrapping_mul(0x94D049BB133111EB);
        h ^= h >> 29;
    }
    h ^= h >> 32;
    h = h.wrapping_mul(0xBF58476D1CE4E5B9);
    h ^ (h >> 31)
}

/// Bloom filter with k=6 over a bit array sized for ~10 bits/key.
#[derive(Clone)]
pub struct Bloom {
    bits: Vec<u64>,
    k: u32,
}

impl Bloom {
    pub fn new(n_keys: usize) -> Bloom {
        let nbits = (n_keys.max(1) * 10).next_power_of_two().max(64);
        Bloom { bits: vec![0; nbits / 64], k: 6 }
    }
    fn nbits(&self) -> u64 {
        (self.bits.len() * 64) as u64
    }
    pub fn insert(&mut self, key: &[u8]) {
        let h1 = hash64(key, 1);
        let h2 = hash64(key, 2) | 1;
        for i in 0..self.k as u64 {
            let bit = h1.wrapping_add(i.wrapping_mul(h2)) % self.nbits();
            self.bits[(bit / 64) as usize] |= 1 << (bit % 64);
        }
    }
    pub fn may_contain(&self, key: &[u8]) -> bool {
        let h1 = hash64(key, 1);
        let h2 = hash64(key, 2) | 1;
        for i in 0..self.k as u64 {
            let bit = h1.wrapping_add(i.wrapping_mul(h2)) % self.nbits();
            if self.bits[(bit / 64) as usize] & (1 << (bit % 64)) == 0 {
                return false;
            }
        }
        true
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + self.bits.len() * 8);
        out.extend_from_slice(&self.k.to_le_bytes());
        for w in &self.bits {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }
    pub fn from_bytes(b: &[u8]) -> Result<Bloom> {
        if b.len() < 4 || !(b.len() - 4).is_multiple_of(8) {
            return Err(KernelError::Corruption("bloom size".into()));
        }
        let k = u32::from_le_bytes(b[..4].try_into().unwrap());
        let bits = b[4..].as_chunks::<8>().0.iter().map(|c| u64::from_le_bytes(*c)).collect();
        Ok(Bloom { bits, k })
    }
}
