---
title: Engine
section: architecture
order: 2
summary: Catalog, transactions, documents, indexes, planner, pipelines, time travel, sync and functions on top of the kernel.
---

The engine (`crates/mmdb-core`) owns the catalog (collections, indexes, shapes, live pipelines, users), the hybrid logical clock, the commit lock and the in-memory vector indexes.

## Key space

| Prefix | Content |
|--------|---------|
| `0x00` | catalog entries, shapes, engine metadata, clocks, functions, triggers |
| `0x01` | documents: `[collection id][memcomparable _id]` → `[shape id][MCV]` |
| `0x02` | path, geo and unique index entries |
| `0x03` | reverse adjacency: `[target][source][path]` |
| `0x05`..`0x07` | text postings `[index][term][id]` → `[tf][doc length]`, lengths, stats |
| `0x08` | change log `[ts][collection][id]` |
| `0x09` | CRDT operation log `[actor][hlc][seq]` |
| `0x0A` | CRDT merge metadata per document |
| `0x0C` | blob reference counts |
| `0x0D` | TTL expiry entries |

## Transactions

A transaction holds a kernel snapshot, a buffered write set with read-your-writes, optional read ranges for serializable validation, change events, CRDT operations and vector index updates. Commit takes the engine lock, checks conflicts (newest version timestamp of each written document against the snapshot), assigns the commit timestamp, re-derives mergeable documents from their operations against the latest state, appends change-log entries, runs the replication hook, writes the batch and applies vector updates.

## Write path for a document

One function maintains every derived structure for an old-to-new transition: index entries (with unique checks), text postings, adjacency entries, blob reference counts, TTL entries, the shape id, the change event. Indexes are therefore exact under every isolation level and under time travel.

## Planner and execution

The planner picks `_id`, text, geo, time-series or path indexes and always re-applies the residual filter. Scans stream through the kernel; with known filter fields they decode only those fields first and the full document only for matches. Pipelines run stage by stage on materialised documents, with `$lookup` batched and index-aware, `$traverse` over adjacency, and `$search` fusing per-retriever rankings.

## Sync and replication hooks

Mergeable collections record operations stamped at commit; `ops_since`, `apply_remote_ops` and vector clocks implement the sync protocol. A commit hook and `apply_replicated` let the Raft crate replicate the exact batches.

## Functions

WebAssembly modules are stored as blobs, compiled by `wasmi` with fuel metering and memory limits, cached by content hash and called with JSON in and out.
