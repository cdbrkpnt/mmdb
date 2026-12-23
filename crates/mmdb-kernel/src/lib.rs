//! mmdb-kernel: the storage kernel.
//!
//! An ordered, versioned key-value store built as a log-structured merge
//! tree: a write-ahead log, an in-memory memtable, immutable sorted
//! segment files with block indexes, filters and checksums, a manifest,
//! and background compaction. Values are versioned by a 64-bit timestamp
//! appended to the key so that reads at a snapshot are a seek and one step.
//! A content-addressed blob store sits alongside for large values.
#![allow(clippy::type_complexity)]

pub mod blob;
pub mod cache;
pub mod error;
pub mod format;
pub mod iter;
pub mod manifest;
pub mod memtable;
pub mod segment;
pub mod store;
pub mod wal;

pub use blob::BlobStore;
pub use error::{KernelError, Result};
pub use store::{Durability, Entry, GcPolicy, Snapshot, Store, StoreOptions, WriteBatch};

/// Version timestamps come from the HLC in mmdb-types.
pub type Ts = u64;

/// A versioned key: user key followed by the inverted timestamp so that
/// the newest version of a key sorts first.
pub fn internal_key(user: &[u8], ts: Ts) -> Vec<u8> {
    let mut k = Vec::with_capacity(user.len() + 8);
    k.extend_from_slice(user);
    k.extend_from_slice(&(!ts).to_be_bytes());
    k
}

pub fn split_internal(ikey: &[u8]) -> (&[u8], Ts) {
    let n = ikey.len();
    debug_assert!(n >= 8);
    let (u, t) = ikey.split_at(n - 8);
    (u, !u64::from_be_bytes(t.try_into().unwrap()))
}
