---
title: Feature overview
section: introduction
order: 3
summary: Every capability in one table, with a pointer to the page that explains it.
---

| Capability | Status | Where to read |
|------------|--------|---------------|
| Documents with the full filter and update operator set | Built | [CRUD](@/guides/crud.html), [Filters](@/guides/filters.html) |
| Inferred shapes and `shapes` introspection | Built | [Shapes](@/concepts/shapes.html) |
| Databases as namespaces for collections | v0.2 | [Databases and collections](@/concepts/databases-and-collections.html) |
| Multi-document transactions, snapshot and serializable isolation | Built | [Transactions](@/concepts/transactions.html) |
| Time travel: `asOf`, `history`, `diff` | Built | [Time travel](@/concepts/time-travel.html) |
| Path, unique, multikey indexes with a planner and `explain` | Built | [Indexes and explain](@/guides/indexes-and-explain.html) |
| Full-text search with BM25 | Built | [Hybrid search](@/guides/hybrid-search.html) |
| Vector k-NN with HNSW and filters | Built | [Vectors](@/guides/vectors.html) |
| Implicit graph over `$ref`, `$traverse`, `$graphLookup` | Built | [Graph traversal](@/guides/graph.html) |
| Geo queries with a geohash cell index | Built | [Geo](@/guides/geo.html) |
| Time-series collections, `$timeBucket`, `$downsample`, retention | Built | [Time series](@/guides/time-series.html) |
| Key-value collections with TTL | Built | [Key-value](@/guides/key-value.html) |
| Content-addressed blobs | Built | [Blobs](@/guides/blobs.html) |
| Change streams and live pipelines | Built | [Live pipelines and change streams](@/guides/live-and-changes.html) |
| Mergeable collections, CRDT sync, JavaScript offline store | Built | [Offline-first sync](@/guides/offline-sync.html) |
| WASM functions, `$fn`, triggers | Built | [WASM functions](@/guides/wasm-functions.html) |
| JSON Schema validation | Built | [Validation](@/guides/validation.html) |
| HTTP API, CLI, JavaScript client, web console | Built | [HTTP API](@/reference/http-api.html) |
| Bearer tokens, RBAC, document policies | Built | [Authentication and RBAC](@/operations/auth-and-rbac.html) |
| User accounts, login sessions, user management | v0.2 | [Authentication and RBAC](@/operations/auth-and-rbac.html) |
| OpenMetrics endpoint | Built | [Metrics](@/operations/metrics.html) |
| Backup, restore, point-in-time restore | Built | [Backup and restore](@/operations/backup-and-restore.html) |
| Raft replication with compaction and snapshots | Built, static membership | [Replication](@/operations/raft.html) |
| Sharding router | Built, `_id` placement | [Sharding](@/operations/router.html) |
| MongoDB wire protocol with SCRAM and cursors | Built, subset | [MongoDB compatibility](@/operations/mongo.html) |
| Columnar segment layout, segment-local search indexes | Planned | [Roadmap](@/roadmap/roadmap.html) |
| TLS termination, encryption at rest | Planned; use a reverse proxy | [Roadmap](@/roadmap/roadmap.html) |
