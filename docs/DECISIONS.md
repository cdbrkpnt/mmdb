# Key design decisions

Each entry records the decision, the reason, and the alternatives rejected.
Reopen one by adding a dated note under it, never by silently changing it.

## D1. Implementation language: Rust

**Decision.** The engine, server and CLI are Rust. Bindings are thin.

**Why.** Memory safety without a garbage collector satisfies "robust" and
"lightweight" at once: no GC pauses, no runtime, predictable tail latency,
static single binary. The ecosystem has mature pieces (Arrow, Wasmtime,
io_uring, Raft) that we can use or borrow from.

**Rejected.** C++ (safety burden, slower iteration); Go (GC pauses, cgo
cost for embedding, larger binary); Zig (ecosystem too young for Arrow,
Wasmtime, Raft).

## D2. One storage kernel: LSM with self-indexing, layout-flexible segments

**Decision.** A single log-structured store whose immutable segments carry
their own local indexes and may be row- or column-oriented per collection.

**Why.** It unifies five things that are usually five engines: a KV/row
store, an analytical columnar store, a Lucene-style search index, a vector
index, and a time-series store. All of them are "immutable sorted runs
built at flush and merged at compaction". Write path is append-only, which
is both the fastest path on modern disks and the easiest to make crash-safe.

**Rejected.** Copy-on-write B+tree (SQLite/LMDB style): superb reads and
simplicity, but random-insert heavy workloads and time-series ingest suffer,
and it offers no natural home for columnar or per-segment search indexes.
Separate engines per model (the "polyglot inside one binary" approach):
multiplies formats, transaction semantics and failure modes, which is the
opposite of robust and lightweight.

## D3. Two index families: global (transactional) and segment-local

**Decision.** Exact-lookup indexes live as kernel keys and are updated in
the writing transaction. Search-style indexes (inverted, HNSW, spatial,
zone maps) live inside segments and are built at flush.

**Why.** Global indexes give uniqueness, foreign keys and index-nested-loop
joins exact semantics. Search indexes are expensive to update per write and
tolerate "the memtable is scanned brute-force"; building them at flush
amortizes cost and keeps writes fast. Compaction merges them, bounding
fan-out.

**Rejected.** All indexes global: HNSW and inverted updates per row would
cap write throughput. All indexes segment-local: uniqueness and FKs would
need a cross-segment check per write, slower and more complex than a key
seek.

## D4. MVCC versions encoded in the key suffix

**Decision.** `[user key][~commit_ts]`, newest first.

**Why.** Snapshot reads become a seek plus one step; GC is a filter during
compaction; no in-page version chains to maintain; the design is proven in
CockroachDB and TiKV.

**Rejected.** Undo logs or version chains (Postgres/InnoDB style): more
complex with an LSM and poor fit for immutable segments.

## D5. Snapshot isolation default, serializable via SSI

**Decision.** SI by default; `SERIALIZABLE` uses precision-bounded read-set
tracking and dangerous-structure detection.

**Why.** SI gives most applications what they expect with no read locks.
SSI adds true serializability at modest cost and without a lock manager,
preserving the lock-free read path.

**Rejected.** Two-phase locking (lock manager, deadlocks, reader blocking);
SI only (write skew is a real correctness hazard for financial and
inventory workloads).

## D6. No SQL. Queries are documents: operations plus a pipeline language

**Decision.** The only query language is JSON-native: document operations
(`find`, `insert`, `update`, `delete`, `get`, `put`) and an aggregation
pipeline whose stages are documents. Every binding and protocol speaks it
identically. SQL is not in the engine.

**Why.** A NoSQL database should not make developers switch mental models
between their application objects and their queries. A document language
has no parser to secure, composes programmatically, can be stored and
versioned as data, and is the natural input for live pipelines, saved
views and sync filters. Cross-model queries (`$search`, `$traverse`,
`$lookup`, `$window`) are stages in the same pipeline.

**Rejected.** SQL primary with JSON extensions (v0.1 of this design):
powerful, but pulls the system toward relational habits and tooling and
makes "schemaless by default" feel second class. Multiple languages
(Cypher plus a document DSL): multiplies parsers and cannot express
cross-model queries in one statement. A SQL adaptor can be built later on
the public logical algebra without touching the engine.

## D7. Native gRPC/HTTP first; Mongo wire as an optional compatibility feature

**Decision.** The primary protocols are gRPC (MCV binary, streaming) and
HTTP/JSON with WebSocket for live pipelines. An optional Cargo feature
implements the MongoDB wire protocol for the common CRUD and aggregation
subset.

**Why.** Native protocols expose everything mmdb can do (streaming blobs,
live pipelines, sync). Wire compatibility lets existing drivers, ODMs and
GUI tools work on day one for the common case, which removes the biggest
adoption barrier a new database faces.

**Rejected.** Mongo wire as the only protocol (would cap the feature
surface at what the protocol can express); a bespoke binary protocol with
no compatibility story (every language needs a new driver before anyone
can try the database).

## D8. Arrow-compatible batches in the executor

**Decision.** The executor's unit of work is a column batch compatible with
Arrow's memory layout.

**Why.** Vectorized execution is the efficient way to use modern CPUs; the
Arrow layout lets columnar segments feed the executor with little or no
transformation and lets results leave the process to Arrow-aware clients
with zero copy.

**Rejected.** Row-at-a-time Volcano (CPU-bound on virtual calls, 10× slower
on scans); JIT compilation (large dependency, slower cold start, little
gain over vectorization for most workloads; can be added later for hot
expressions).

## D9. Content-addressed blob store with value separation

**Decision.** Values above a threshold and all `BLOB` columns are chunked
(FastCDC), hashed (BLAKE3) and stored once in append-only blob files;
segments hold references.

**Why.** Keeps large values out of compaction (WiscKey result: write
amplification drops by an order of magnitude for large values), gives
deduplication for free, allows streaming without buffering whole objects.

**Rejected.** Inline large values (compaction rewrites gigabytes to move a
few keys); external object storage only (breaks "end to end in one
binary", adds a network dependency to a transaction).

## D10. Deterministic simulation as a first-class deliverable

**Decision.** Clock, filesystem and network are traits from the first
commit; a simulation harness is a Phase 1 deliverable, not a later add-on.

**Why.** Most database data-loss bugs live in crash and recovery paths that
unit tests never exercise. Simulation finds them before users do and is far
cheaper to retrofit at the beginning than after.

**Rejected.** Relying on integration tests and Jepsen alone (slow,
non-reproducible, late).

## D11. Single binary, embedded first

**Decision.** The library is the product; the server is the library plus
listeners. Every feature works in-process.

**Why.** "Lightweight" means usable from a CLI tool, a mobile app or an
edge function with no process to run; the server is then trivially
consistent with the embedded behaviour because it is the same code.

**Rejected.** Server-first with a client library (two code paths, heavier
minimal deployment).

## D12. Shapes: infer document shapes and store shape id plus packed fields

**Decision.** Every stored document is `shape_id + packed slots`; shapes
are interned in the catalog; columnar segments group by shape. Shape
folding caps the shape count per collection.

**Why.** It gives schemaless collections the storage density, projection
speed and statistics of typed tables with no schema declared by anyone.
It also yields free introspection (`shapes()`), per-shape statistics for
the optimizer, and a stable basis for column groups.

**Rejected.** Self-describing BSON/JSONB per document (every read parses
keys; compression is weak; no column pruning); mandatory schemas (not
NoSQL); whole-collection schema inference as one wide schema (sparse
collections become mostly nulls).

## D13. Implicit graph over `ref` values

**Decision.** `ref` is a value type; every ref path has an automatic
reverse adjacency index; `$traverse` works over refs with no edge
collection required.

**Why.** Most application data is already a graph of references. Making
refs traversable removes the modelling step that keeps teams from using a
graph database at all, and because the adjacency index is updated in the
writing transaction, traversals are exactly consistent with documents.

**Rejected.** A separate property-graph engine with its own storage
(two engines, two consistency models); edges only as explicit documents
(correct but forces modelling work for the common case; still supported
for edges with properties).

## D14. Time travel by default via history windows

**Decision.** MVCC versions within a per-collection window survive GC;
every read accepts `asOf`; `history` and `diff` are first-class.

**Why.** The versions already exist in an MVCC LSM; dropping them is a
choice, not a necessity. Keeping them for a window turns "oops" into a
query and makes audit, debugging and undo features trivial for every
application built on mmdb.

**Rejected.** Audit tables written by triggers (double writes, easy to
forget, never complete); snapshot-based history only (coarse and
expensive to query per document).

## D15. Live pipelines maintained incrementally

**Decision.** Any pipeline can be subscribed to or persisted as a view; a
differential maintainer consumes the WAL tail and emits output deltas.

**Why.** Reactive applications, dashboards, alerting and denormalised
read models are otherwise built by every team in application code, badly.
Doing it in the engine with correctness guarantees (the live result always
equals a from-scratch recomputation, which the simulator checks) is a
large capability for a bounded amount of engine code.

**Rejected.** Polling (wasteful, laggy); change streams only (correct but
pushes the hard part onto the application).

## D16. Mergeable collections with CRDT fields and peer sync

**Decision.** A collection can be `mergeable`; its documents are CRDTs
with per-field merge rules; embedded replicas sync peer-to-peer with
scoped filters.

**Why.** The same binary runs on devices and servers, so local-first and
offline-capable applications should be a property of the database, not an
application framework bolted on. HLC timestamps and the operation-shaped
WAL already provide the ordering CRDTs need.

**Rejected.** Making every collection a CRDT (costs space and semantics
for data that does not need it); last-writer-wins at the document level
(loses concurrent edits to different fields).

## D17. WASM functions run on the `wasmi` interpreter, not a JIT

**Decision.** User functions are WebAssembly modules executed by `wasmi`
(an interpreter) with fuel metering and a memory limit per call; input and
output are UTF-8 extended JSON through a three-export ABI (`memory`,
`alloc`, `run`).

**Why.** Footprint and safety. A JIT runtime (Wasmtime, Cranelift) adds
tens of megabytes to the binary and hundreds of megabytes of build
artifacts, and needs executable memory; the interpreter is a few hundred
kilobytes, builds in seconds, runs anywhere the engine runs (including
embedded and constrained hosts), and still gives deterministic fuel-based
termination. Database functions are small per-document transforms where
interpreter overhead is dwarfed by I/O.

**Rejected.** Wasmtime (footprint, build cost on constrained machines);
native plugins (no sandbox); a scripting language runtime such as JS or Lua
(another language to embed and secure, no fuel accounting).

## D18. Geohash cells instead of S2 for the geo index

**Decision.** The geo index stores geohash cells (base32, precision 7 for
points, coarser coverings capped at 64 cells for shapes) as ordinary path
index keys; queries compute a cell covering, prefix-scan the index, and
re-check exact geometry with the residual filter.

**Why.** It reuses the existing ordered-key index machinery with no new
dependency, is simple to reason about (a prefix is a bounding box), and
correctness never depends on cell precision because every candidate is
re-checked. For the common cases (`$near` with a radius, `$geoWithin` on a
polygon or box) it prunes the scan to a handful of cells.

**Rejected.** S2 cells (better area uniformity and coverings, but a large
implementation or a dependency, and no ordering advantage over geohash in
a key-value index); R-tree (a second index structure to persist and
maintain inside the LSM). Revisit if cell-skew at high latitudes shows up
in workloads.

## D19. Hash sharding by `_id` through a stateless router

**Decision.** Scale-out starts with `mmdb-router`: a stateless process
that speaks the same HTTP API as a server, places every document on one of
N independent mmdb servers by `fnv1a64(memcomparable(_id)) mod N`, routes
operations that pin `_id` to the owning shard, scatters the rest and merges
in the router, and runs the tail of an aggregation (after the leading
`$match`) in-process on the merged documents. The kernel and engine are
unchanged.

**Why.** It gives horizontal capacity for the dominant workloads
(point lookups, inserts, per-document updates, filtered reads) with no
change to the storage layer and no coordination between shards, so a shard
can itself be a Raft cluster. Keeping the router stateless means any
number of routers can run behind a load balancer, and losing one loses
nothing. Hashing a prefix-free key encoding spreads load evenly whatever
the id type. Running aggregation tails in the router reuses the engine's
pipeline executor verbatim, so semantics match a single node exactly.

**Rejected.** Range sharding inside the kernel (the architecture's
original Phase 4 plan): correct and enables range scans across shards, but
it requires split/merge of ranges, a placement catalog with its own
consensus, and changes to every key path; the hash router delivers most of
the value now and leaves range sharding possible later, since the key
encoding is unchanged. Routing by secondary keys: needs global secondary
indexes or scatter on every lookup anyway. Transparent cross-shard
transactions (two-phase commit): deferred; the router forwards a
transaction whole when it touches one shard and refuses otherwise rather
than offering weaker atomicity silently.
