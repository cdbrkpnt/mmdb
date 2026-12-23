---
title: Comparison with other databases
section: introduction
order: 4
summary: How mmdb lines up against MongoDB, PostgreSQL, SQLite, Redis, CouchDB, Firestore, Realm, SurrealDB, DuckDB and ArangoDB.
---

A full interactive matrix with 27 capabilities and measured benchmarks is published as a separate page in the repository (`docs/comparison.html`). The summary:

| System | Where it is stronger than mmdb | Where mmdb is stronger |
|--------|-------------------------------|------------------------|
| MongoDB | Ecosystem, sharding maturity, managed search and vectors | Embedded mode, time travel, live pipelines, built-in CRDT sync, single binary |
| PostgreSQL | SQL, decades of correctness, an extension for everything | Schemaless by default, offline sync, live pipelines, no server needed |
| SQLite | Smallest footprint, fastest batched inserts and indexed scans, ubiquity | Server mode, history, change streams, vectors and text built in, sync |
| Redis | Microsecond in-memory operations, data structures, pub/sub | Durable documents, queries, transactions across models |
| CouchDB + PouchDB | Battle-tested replication protocol | Automatic per-field merge instead of app-side conflict handling; vectors, graph, time travel |
| Firestore | Zero operations, mobile SDKs | Self-hosted, open source, aggregation pipelines, time travel |
| Realm + Device Sync | Object model on device | Device Sync is being retired; mmdb sync is open and server-agnostic |
| SurrealDB | SurrealQL, graph edges, live queries | CRDT offline sync, time travel on every read, WASM functions |
| DuckDB | Columnar analytics, Parquet | Transactional documents, server, sync, reactivity |
| ArangoDB | Native graph query language, cluster maturity | Embedded mode, offline sync, far smaller footprint |

For measured numbers see [Benchmarks](@/benchmarks/results.html).
