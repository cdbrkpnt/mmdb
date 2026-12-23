---
title: Design decisions
section: architecture
order: 3
summary: The choices that shaped mmdb and what was rejected.
---

| Decision | Why | Rejected |
|----------|-----|----------|
| Rust | memory safety without a garbage collector, small static binaries | C++, Go, Zig |
| One LSM kernel with self-indexing segments | one write path and one crash model for every data model | copy-on-write B-tree; one engine per model |
| Global transactional indexes plus segment-local search indexes (planned) | exact uniqueness and joins; cheap writes for search | all global or all local |
| Versions in the key suffix | snapshot reads are a seek; GC is a compaction filter | undo logs, version chains |
| Snapshot isolation by default, serializable on request | lock-free reads, no lock manager | two-phase locking |
| No SQL: requests and pipelines are documents | no parser to secure, composable, storable, the natural input for live queries | SQL-first, multiple languages |
| Native HTTP first, MongoDB wire as compatibility | full feature surface plus day-one driver support | Mongo wire only |
| Content-addressed blobs | large values out of compaction, deduplication, streaming | inline values, external object storage |
| Single binary, embedded first | the server is the library plus listeners | server-first |
| Shapes inferred and stored with documents | typed-table density and statistics with no schema | self-describing blobs only |
| Implicit graph over refs | most data is already a graph; exact consistency with documents | separate graph engine |
| Time travel by default | versions exist anyway; undo and audit become queries | audit tables |
| Live pipelines by re-evaluation and diff | correctness is trivial to verify; incremental maintenance later | polling, raw change streams only |
| CRDT fields and peer sync | one engine from phone to server | last-writer-wins documents |
| `wasmi` interpreter, not a JIT | small footprint, deterministic fuel accounting | wasmtime |
| Geohash cells, not S2 | simple, no dependency, adequate at city scale | S2 |
| Hash sharding by `_id` through a stateless router | no kernel changes, exact single-shard routing | range sharding in the kernel |

The full write-ups with rationale are in `docs/DECISIONS.md` in the repository.
