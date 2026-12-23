---
title: mmdb documentation
summary: A lightweight multi-model NoSQL database with time travel, live queries, offline-first sync and compute next to the data, in one binary.
---

mmdb stores documents, key-value pairs, time series, graphs, vectors, full text, geo data and blobs behind one storage engine, one transaction model and one JSON request language. It runs as an embedded library, as a server with an HTTP API and a web console, and as a sync peer for offline-first applications.

<div class="cards">
<a href="getting-started/install.html"><strong>Getting started</strong><span>Build or install, start a server, insert your first documents.</span></a>
<a href="concepts/documents-and-extended-json.html"><strong>Concepts</strong><span>Documents, databases, shapes, transactions, time travel, CRDTs.</span></a>
<a href="guides/crud.html"><strong>Guides</strong><span>Task-oriented pages with curl, CLI and JavaScript examples.</span></a>
<a href="operations/serve.html"><strong>Operations</strong><span>Serving, authentication, metrics, backups, replication, sharding.</span></a>
<a href="reference/request-ops.html"><strong>Reference</strong><span>Every request, operator, stage, route and error code.</span></a>
<a href="benchmarks/results.html"><strong>Benchmarks</strong><span>Measured throughput and latency against SQLite on one machine.</span></a>
</div>

## What is in the box

| Area | What you get |
|------|--------------|
| Data models | Documents with inferred shapes, key-value with TTL, time-series collections, an implicit graph over references, vectors with HNSW, BM25 full text, geohash geo index, content-addressed blobs |
| Guarantees | Multi-document ACID transactions, snapshot or serializable isolation, checksummed storage, crash recovery, point-in-time restore |
| Time | Every collection keeps history: `asOf` reads, per-document `history` and `diff`, a durable change log |
| Reactivity | Change streams over Server-Sent Events and live pipelines that push deltas as data changes |
| Offline-first | Mergeable collections are CRDTs; devices edit offline and converge on sync, directly or through the REST API |
| Compute | WebAssembly functions in a fuel-limited sandbox, usable as a pipeline stage and as triggers |
| Operations | Role-based access control with document policies, OpenMetrics, Raft replication, a sharding router, MongoDB wire protocol compatibility |
| Clients | HTTP/JSON API, `mmdb` CLI, JavaScript client with an offline store and local query engine, MongoDB drivers, the web console |

## Version

This documentation covers mmdb 0.1 as built in the repository, plus the v0.2 features marked as such (databases, user authentication and the redesigned console). Anything not implemented is stated on its page; see the [roadmap](roadmap/roadmap.html).

The [capability and benchmark comparison](../comparison.html) against MongoDB, PostgreSQL, SQLite, Redis, CouchDB, Firestore, Realm, SurrealDB, DuckDB and ArangoDB is published beside this site.
