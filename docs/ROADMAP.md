# Roadmap

Status on 2026-12-22: Phases 0 and 1 are complete; Phase 2 is complete
except the columnar layout and segment-local indexes (time-series
collections, `$downsample` and retention are in); Phase 3 is done
(Raft with log compaction and snapshot catch-up, RBAC and document
policies, metrics, WASM functions, Mongo wire protocol with SCRAM and
cursors, point-in-time restore). Phase 4 has its first piece: hash
sharding by `_id` through the stateless `mmdb router`. See §18 of
ARCHITECTURE.md for the exact list. Remaining gaps: columnar segments and
column groups, segment-local text/vector indexes, dynamic Raft membership,
Mongo SASLprep/SCRAM-SHA-1/sessions, TLS termination and encryption at
rest, the deterministic simulation harness, and the rest of Phase 4
(cross-shard transactions, distributed query execution, tiered storage).

Phases are sequential; each has exit criteria that are tested, not
asserted. Dates are targets from the design date (2026-12-22).

## Phase 0 — Foundations (weeks 1–4)

- Cargo workspace, CI with clippy, fuzz and simulation jobs.
- `mmdb-types`: `Value`, type system, MCR and MCV encodings, memcomparable
  key encoding. Property tests for round trip and ordering.
- Trait-abstracted clock, filesystem and network; `mmdb-sim` skeleton.

Exit: encodings proven by property tests; sim harness runs a trivial
store through 10k seeded crash schedules.

## Phase 1 — Embedded document core (weeks 5–14)

- WAL with group commit, ART memtable, shape-packed row segments, ribbon
  filters, block cache, leveled compaction, manifest, crash recovery.
- Shapes: inference, interning, folding, `shapes()` introspection.
- HLC, MVCC, snapshot isolation, GC watermark, history windows with
  `asOf`, `history`, `diff`.
- Embedded API: document ops with filter and update operators, KV fast
  path, multi-document transactions, path and multikey indexes, `ref`
  with automatic reverse adjacency.
- Blob store with value separation.
- `mmdb verify`, snapshots, full backup, JSON Lines export/import.

Exit: no lost or phantom writes across 1M simulated crash schedules;
point read p99 under 50 µs from cache; ingest above 500k documents/s/core;
storage ≤ 25% of raw JSON size on the reference document corpus.

## Phase 2 — Pipelines, analytics, search, graph (weeks 15–30)

- Pipeline binder, logical algebra, Cascades optimizer with shape
  statistics, vectorized executor with spilling, `explain`.
- Columnar segments, self-organizing column groups, zone maps, time
  partitioning, TTL, `$window` time-series functions.
- `$lookup`, `$group`, `$facet`, `$traverse`, `$graphStats`.
- Inverted index with BM25, HNSW with filtered search, S2 index, `$search`
  hybrid fusion, `$knn`.
- JSON Schema validation, `$validate`, unique and partial indexes, index
  advisor, online index build.
- Serializable isolation (SSI).
- gRPC and HTTP/JSON servers, `mmdb shell`.

Exit: document and graph conformance suites pass; analytics benchmark
(1B-event time-series corpus) completes the reference pipeline set in
under 10 s on a laptop; ANN recall ≥ 0.95 at 1M×768 under 5 ms; Elle
finds no SI or serializable anomalies; columnar layout converges on the
reference workload within three compactions.

## Phase 3 — Service and replication (weeks 31–42)

- Live pipelines and persisted materialized views with incremental
  maintenance; change streams; incremental backup; point-in-time restore.
- Mergeable collections: CRDT field types, scoped peer sync, conflict
  resolvers in WASM.
- Optional Mongo wire compatibility feature.
- Authentication, RBAC, row-level security, TLS, encryption at rest, audit.
- Raft replication with follower reads and leader leases.
- Metrics, tracing, admission control, scrub.
- WASM functions as `$fn` stages, triggers and validators.
- Bindings: Python, Node, Go, Swift, Kotlin.

Exit: 3-node cluster survives Jepsen-style partition and crash tests with
no acknowledged-write loss; failover under 2 s; live views equal their
from-scratch recomputation across 100k simulated schedules; 50 offline
mergeable replicas converge after random partitions.

## Phase 4 — Scale-out (later)

- Done first: hash sharding by `_id` through a stateless router
  (`mmdb-router`, D19) with scatter-gather and in-router aggregation tails.
- Next: cross-shard transactions over Raft groups, secondary-key routing,
  distributed query execution (partial aggregation on shards).
- Tiered storage: cold segments on object storage with local cache.
