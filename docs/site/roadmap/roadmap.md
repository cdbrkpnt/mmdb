---
title: Roadmap
section: roadmap
order: 1
summary: What is built, what v0.2 adds, and what comes next.
---

## Done

Phases 0 to 3 of the original plan and the first piece of phase 4: the storage kernel with crash recovery and point-in-time restore; the engine with documents, indexes, planner, pipelines, hybrid search, vectors, graph, geo, time series, key-value, blobs, time travel, change streams, live pipelines, CRDT sync, WASM functions and triggers; the HTTP server with RBAC and metrics; Raft replication with compaction and snapshots; the sharding router; MongoDB wire compatibility with SCRAM and cursors; the CLI, the JavaScript client with an offline store and local query engine, and the web console.

## v0.2 (in progress)

- Databases as namespaces, with `db` on requests and in the client and MongoDB mapping.
- User accounts, login sessions and user management.
- Redesigned console with themes, a database selector, login and setup screens, a dashboard and a command palette.
- This documentation site served at `/docs/`.

## Next

| Item | Why |
|------|-----|
| Field pushdown into pipelines and a columnar segment layout | close the aggregation gap in the benchmark |
| Segment-local text and vector indexes, persisted HNSW | cheaper writes, no rebuild after restart |
| Consistent hashing and online resharding in the router | add shards without moving everything |
| Cross-shard transactions | two-phase commit over Raft groups |
| Dynamic Raft membership and leader leases | operate clusters without restarts; linearizable leader reads |
| Blob replication and sync | blobs follow documents across nodes and devices |
| `setValidation` and other online collection option changes | change schemas without recreating |
| TLS termination and encryption at rest | fewer moving parts in deployments |
| Deterministic simulation harness and fuzzing in CI | the robustness bar in the architecture document |
| Mongo sessions, SASLprep, SCRAM-SHA-1 | wider driver compatibility |
