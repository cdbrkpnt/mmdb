---
title: Storage kernel
section: architecture
order: 1
summary: A log-structured, versioned key-value kernel with checksums everywhere.
---

The kernel (`crates/mmdb-kernel`) stores ordered byte keys with 64-bit version timestamps. Everything above it is encoded into this key space: documents, indexes, adjacency, postings, the change log, operation logs and the catalog.

## Write path

1. A transaction's batch is appended to the write-ahead log as one record `[len][crc32][ts][entries]` and fsynced.
2. The entries are inserted into the active memtable under one lock with the log append, so a rotation can never separate them.
3. When the memtable exceeds its size it is frozen, a new log file starts, and a background thread writes the frozen table to an L0 segment, updates the manifest atomically and deletes the old log file.

## Segments

```text
data blocks (entries sorted by internal key, each block with an entry offset table and a crc32)
block index (first key, offset, length per block)
bloom filter over user keys
properties (key range, count, timestamp range)
footer (section offsets, crc32, magic)
```

Point reads binary-search the block index, then the block's offset table, so a lookup touches O(log n) entries. Blocks are cached with their parsed offsets. L1 segments have disjoint ranges and are binary-searched by key range.

## Versions

An internal key is the user key followed by the inverted commit timestamp, so the newest version sorts first and a snapshot read is one seek plus one step. Compaction merges L0 and L1, drops versions below each key's garbage-collection floor (the engine supplies a per-key policy derived from history windows and retention) and removes dead tombstones at the bottom level.

## Durability and recovery

Opening a store replays the manifest, then every log file at or after the manifest's log sequence. Replay stops at the first record whose length or checksum does not match and truncates the file there. Orphan segment files from a crash between segment write and manifest update are removed. The crash-consistency test tears the log at random offsets across many seeds and checks that the recovered state is always a prefix of the committed history.

## Blobs

Large values live in `blob/<blake3 hex>.blob`, written to a temp file and renamed; the engine keeps reference counts and maintenance removes unreferenced blobs.

## Backup and restore

`backup_to` hard-links the current segment set and copies the manifest and logs. `restore_to` scans a copy at a timestamp and writes a fresh single-version store, which implements point-in-time restore.
