# mmdb Architecture

Status: v0.2 NoSQL design (2026-12-22), with the implementation status of v0.1 of the code in §18. Supersedes v0.1 of this document, which was SQL-first.

mmdb is a robust, lightweight, highly efficient NoSQL database that holds
every common data shape end to end. Documents are the native unit; every
other model is a kind of document with a kind of index and a few pipeline
stages. This document is written so that an engineer can start
implementing from it. Decisions and rejected alternatives are in
[DECISIONS.md](DECISIONS.md); delivery phases are in [ROADMAP.md](ROADMAP.md).

---

## 1. Goals and non-goals

### 1.1 Goals (measurable)

| Property     | Target                                                                 |
|--------------|------------------------------------------------------------------------|
| Robust       | Multi-document ACID across collections. Snapshot isolation by default, serializable on request. Zero loss of acknowledged writes on power failure. Every page and block checksummed. Crash recovery under 5 s for a 10 GB store. |
| Lightweight  | One static binary under 25 MB. Embedded idle RSS under 20 MB. No external services or runtimes. Linux, macOS, Windows, Android, iOS, and WASM (read-only or in-memory). |
| Efficient    | Document point read under 50 µs from cache; ingest above 500k small documents/s per core on NVMe; aggregation scans at memory bandwidth on columnar segments; vector k-NN under 5 ms at 1M×768 with recall ≥ 0.95. |
| Universal    | Documents, key-value, time-series, graph, vectors, full text, geospatial and blobs in one store, one transaction, one pipeline. |
| End to end   | Ingest, store, index, query, subscribe, sync, back up, restore, replicate. All built in. |

### 1.2 Non-goals (v1)

- SQL. There is no SQL parser. An external SQL-to-pipeline adaptor can be
  built later on the public logical algebra; the engine does not need it.
- Multi-region consensus and horizontal sharding (Phase 4). The key
  encoding is designed so range sharding needs no re-encoding later.
- Full joins across shards. Within a node, `$lookup` is fully supported.

---

## 2. System overview

```mermaid
flowchart TB
    subgraph Clients
        A1[Embedded API<br/>Rust / C / Python / Node / Go / Swift / Kotlin]
        A2[gRPC + HTTP/JSON]
        A3[Mongo wire compat<br/>optional feature]
        A4[Sync protocol<br/>mergeable collections]
    end

    subgraph Surface["Query surface — everything is a document"]
        S1[Pipelines: $match $project $group<br/>$lookup $traverse $search $window ...]
        S2[Document ops: find / insert / update / delete]
        S3[Fast paths: KV get/put/scan, point lookups]
        S4[Live pipelines & change streams]
    end

    subgraph Engine["Query engine"]
        Q1[Binder: shapes, paths, types] --> Q2[Logical algebra]
        Q2 --> Q3[Optimizer<br/>rules + cost + shape stats]
        Q3 --> Q4[Vectorized executor<br/>Arrow-compatible batches]
        Q4 --> Q5[Incremental maintainer<br/>for live pipelines]
    end

    subgraph Txn["Transaction manager"]
        T1[HLC timestamps] --- T2[MVCC + history windows]
        T3[SSI conflict detection] --- T4[Group-commit WAL]
    end

    subgraph Catalog["Catalog (system collections)"]
        C1[collections · shapes · indexes · live pipelines<br/>users · policies · statistics]
    end

    subgraph Kernel["Storage kernel"]
        K1[Memtable: ART + WAL]
        K2[Segments: LSM levels,<br/>shape-packed rows or column groups]
        K3[Segment-local indexes:<br/>zone maps · inverted · HNSW · S2]
        K4[Blob store: content-addressed chunks]
        K5[Block cache + IO: io_uring, direct IO]
    end

    Clients --> Surface --> Engine
    Engine <--> Txn
    Engine <--> Catalog
    Engine --> Kernel
    Txn --> Kernel
    Kernel --> Disk[(Files)]
    S4 <-- WAL tail --- T4
```

Everything above the kernel is a document: the catalog is a set of system
collections you can query with the same pipelines; a saved query is a
document; a live view is a document whose body is a pipeline; a shape is a
document describing a shape. There is one kernel, one transaction
manager, one language.

---

## 3. Data model

### 3.1 Documents and values

A document is a `MAP<TEXT, Value>` with a required `_id`. Values form a
closed, self-describing type system:

| Category    | Types                                                                 |
|-------------|-----------------------------------------------------------------------|
| Scalar      | `null`, `bool`, `int64`, `uint64`, `float64`, `decimal128`           |
| Text/bytes  | `text` (UTF-8), `bytes`                                               |
| Temporal    | `timestamp` (ns, UTC), `date`, `time`, `duration`                     |
| Identity    | `uuid`, `ref` (typed pointer to another document: collection + `_id`) |
| Composite   | `array`, `map` (document), `set` (unordered, deduplicated)            |
| Vector      | `vector(dim, f32 \| f16 \| i8 \| bit)`                                |
| Spatial     | `geometry` (point, line, polygon, multi-*), `geography`              |
| Large       | `blob` (streamed, stored out of line, referenced by content hash)     |
| Mergeable   | `counter`, `lww<T>`, `orset<T>`, `rga<T>` (CRDT fields, §3.7)         |

The wire encodings are JSON (lossless via tagged extended syntax for
types JSON lacks) and **MCV**, mmdb's binary document encoding: a tree
with per-node child offset tables so that a path like `items[3].price` is
resolved by jumping through bytes without decoding siblings.

### 3.2 Shapes — schemaless outside, columnar inside

The central storage idea in mmdb. Instead of storing each document as a
self-describing blob, the engine infers its **shape**: the ordered set of
`(path, type)` pairs it contains, with arrays summarised by element shape.
Shapes are interned in the catalog with a 32-bit id. A stored document is:

```
[shape_id u32][fixed-width field slots...][varlen offset table][varlen bytes]
```

Consequences:

- A collection with 50 shapes behaves like 50 narrow typed tables that
  share one key space. Projections touch only the slots they need.
- Columnar segments group documents by shape, then store each field as a
  column chunk with the usual encodings. Schemaless data compresses like
  typed data (typically 5–15× over raw JSON).
- The optimizer has per-shape statistics: which shapes contain a path, its
  type distribution, its cardinality. A query on `address.zip` skips every
  shape that has no such path without reading a byte.
- Shape explosion (one shape per document, as with random keys) is handled
  by **shape folding**: when a collection exceeds `max_shapes` (default
  4096), the rarest paths fold into a catch-all `_rest` MCV slot. The
  document is unchanged to the reader; only the layout differs.
- Shapes are the basis for a free feature: `db.coll.shapes()` returns the
  inferred schema of any collection with counts, so a developer can see
  what their data looks like and catch drift.

### 3.3 Collections

```
Collection
├── id            : u32 (allocated by catalog, never reused)
├── name          : text
├── key           : _id (default: uuid v7) | field path | BYTES (KV mode)
├── validation    : none | json-schema document (enforced on write, versioned)
├── layout        : ROW | COLUMNAR | HYBRID(age)   default HYBRID(1h)
├── partitioning  : NONE | TIME(path, interval) | HASH(path, n)
├── history       : retention window for time travel  (default 7d; 0 disables)
├── ttl           : optional expiry rule per document
├── mergeable     : bool (documents are CRDTs; enables offline sync)
├── indexes       : [Index]
└── options       : compression, blob threshold, hot-field policy, ...
```

How each data shape maps to a collection:

| Shape         | Collection setup                                              | Indexes                                   |
|---------------|---------------------------------------------------------------|-------------------------------------------|
| Documents     | default                                                       | path indexes, text, vector, geo as needed |
| Key-value     | `key: BYTES`, no validation; values are documents or bytes    | none (the key order is the index)         |
| Time-series   | `partitioning: TIME(ts, 1d)`, `layout: HYBRID(1h)`            | zone maps (automatic), tag path index     |
| Graph         | any collection; `ref` fields are edges (§3.5)                 | automatic reverse adjacency per ref path  |
| Vectors       | a `vector` field                                              | HNSW                                      |
| Full text     | any `text` field                                              | inverted                                  |
| Geospatial    | a `geometry` field                                            | S2 cells                                  |
| Blobs         | a `blob` field                                                | none; bytes live in the blob store        |
| Wide-column   | a document with a `map` of column families; `HYBRID` layout   | path indexes                              |

### 3.4 Key encoding

The kernel stores ordered byte keys with an order-preserving
("memcomparable") encoding, so range scans on the kernel are range scans on
typed values.

```
document      : [0x01][collection_id][encoded _id]
path index    : [0x02][index_id][encoded indexed value(s)][encoded _id]
adjacency     : [0x03][collection_id][ref path id][target ref][source _id]      (reverse edges)
live result   : [0x04][pipeline_id][encoded group key]
catalog       : [0x00][system collection][encoded _id]
```

Each key carries the MVCC version as a suffix (§6.2).

### 3.5 Implicit graph

Any `ref` value is an edge from the containing document to the target.
The kernel maintains a **reverse adjacency index** for every ref path in
the writing transaction, so `in`-direction traversal is a range scan, not a
collection scan. Edges with properties are simply documents that hold two
refs. Traversal is a pipeline stage:

```json
{ "$traverse": { "from": "$_id", "via": "friends", "direction": "out",
                 "depth": [1, 3], "filter": { "active": true },
                 "as": "network", "unique": "node" } }
```

There is no separate graph engine: `$traverse` lowers to repeated
adjacency probes with a visited bitmap, bounded by depth, and feeds
ordinary pipeline stages.

### 3.6 Time travel

MVCC already retains versions (§6). mmdb keeps them for the collection's
`history` window instead of garbage-collecting them at the GC watermark, so
every read accepts `asOf`:

```json
{ "find": "orders", "filter": { "_id": "o-17" }, "asOf": "2026-12-20T10:00:00Z" }
{ "diff":  "orders", "_id": "o-17", "from": "2026-12-01T00:00:00Z", "to": "now" }
{ "history": "orders", "_id": "o-17", "limit": 50 }
```

Old versions beyond the window are dropped at compaction. Versions inside
the window are stored in the same segments with the same compression, so a
seven-day window on a typical update-heavy collection costs 10–30% extra
space, measured per collection and shown in `stats`.

### 3.7 Mergeable collections and sync

A collection marked `mergeable` stores documents as **CRDTs**: each field
has a merge semantics (`lww` by default, `counter`, `orset`, `rga` for
ordered sequences, nested maps merge recursively). Writes are encoded as
operations with HLC timestamps and actor ids, which is exactly what the WAL
already records. Two mmdb instances exchange operations with the sync
protocol (§8) and converge without coordination. A phone running embedded
mmdb and a server running `mmdb serve` are peers of the same system.
Non-mergeable collections keep plain last-writer semantics and are never
synced bidirectionally; they can be replicated (§10) or streamed.

### 3.8 Validation and evolution

Validation is a JSON Schema document stored in the catalog and versioned.
Changing it is metadata-only; existing documents keep their shape, and a
`$validate` pipeline stage reports which documents fail the new schema.
Because shapes are inferred, there is no `ALTER` of any kind.

---

## 4. Storage kernel

### 4.1 Form

A log-structured merge store whose immutable sorted runs, called
**segments**, carry their own local indexes and may be laid out as
shape-packed rows or as column groups. One format serves point lookups,
aggregations, search and vectors.

```mermaid
flowchart LR
    W[Write] --> WAL[(WAL)]
    W --> MT[Active memtable<br/>ART]
    MT -- freeze --> IMT[Immutable memtable]
    IMT -- flush --> L0[L0 segments<br/>shape-packed rows]
    L0 -- compact --> L1[L1 ... Ln<br/>rows or column groups per policy]
    L1 -- value separation --> BLOB[(Blob files)]
    L0 & L1 --> IDX[Segment-local indexes<br/>built at flush/compaction]
    Q[Query engine] -. field access heat .-> L1
```

### 4.2 Write-ahead log

- 64 MB WAL files, recycled after checkpoint.
- Records: `[len u32][crc32c u32][txn_id][type][payload]`; payload is a
  batch of puts/deletes (or CRDT operations for mergeable collections)
  plus a commit marker.
- **Group commit**: one writer thread batches every commit that arrives
  within an `fsync` window; callers wait on a per-batch future.
- Durability modes per store or per transaction: `fsync` (default),
  `fdatasync`, `os-buffer`, `none`.
- Torn-write protection: records are self-delimiting with CRC; recovery
  truncates at the first bad record.

### 4.3 Memtable

An adaptive radix tree with lock-free reads, sharded by key-prefix hash
across `cores` shards. Default 64 MB per memtable; one active and one
immutable at a time. Entries point into an arena so values are copied once.

### 4.4 Segments

```
┌────────────────────────────────────────────────┐
│ Data blocks: shape-packed rows, or column      │
│   groups (one per shape × field group)         │
│ Block index (first key per block, offset, len) │
│ Ribbon filter (~8 bits/key)                    │
│ Zone maps (min/max/nulls per path per block)   │
│ Shape table (shape ids present, row counts)    │
│ Local indexes (inverted, HNSW, S2, as present) │
│ Properties (key range, row count, format ver)  │
│ Footer (section offsets, xxhash64, magic)      │
└────────────────────────────────────────────────┘
```

- 32 KB row blocks; 64K values per column chunk.
- Column encodings chosen per chunk by sampling: plain, dictionary,
  run-length, bit-packing, frame-of-reference, delta-of-delta, Gorilla
  XOR, then LZ4 (default) or zstd (cold levels).
- Every block has a crc32c trailer; every section an xxhash64.
- **Layout policy**: `ROW`, `COLUMNAR`, or `HYBRID(age)` (default: rows in
  L0/L1, column groups for segments whose newest document is older than
  `age`).

### 4.5 Self-organizing layout

The executor records, per collection, which paths are read together
(co-access counts in a small sketch). At compaction into a columnar level,
fields are grouped into **column groups** by co-access affinity: fields
always read together sit in one group; a field read alone (a hot filter
field, a vector) gets its own group. Groups are rebuilt only when the
affinity sketch changes materially, so the layout converges and then
stays stable. A query that touches two hot fields reads two small groups
instead of a wide row. This is automatic; `layout.hot_fields` lets an
operator pin a grouping when they know better.

### 4.6 Compaction

Leveled below a tiered L0, on a bounded, rate-limited background pool.
Each compaction:

1. Merges sorted inputs, dropping versions older than the collection's
   history window and tombstones below the GC watermark (§6.5).
2. Applies TTL and partition retention (whole-segment drop for expired
   time partitions; no rewrite).
3. Folds CRDT operation logs into state for mergeable collections once
   every known peer has acknowledged them.
4. Rebuilds segment-local indexes and column groups for the output.
5. Separates values above `blob_threshold` (default 4 KB) into blob files.

Time partitions compact independently, so old data is never rewritten
because new data arrived.

### 4.7 Blob store

Large values and `blob` fields are chunked with content-defined chunking
(FastCDC, 256 KB average), hashed with BLAKE3, and stored once in
append-only blob files. A reference is `(hash, length)`. Reference counts
live in a system collection; a GC walker reclaims unreferenced chunks.
Blobs stream in and out in chunks, so a 10 GB object never sits in memory.
Deduplication across the store is a side effect.

### 4.8 Block cache and IO

- One unified cache for data, index and filter blocks with **S3-FIFO**
  eviction. Default 25% of RAM, minimum 16 MB.
- `io_uring` on Linux, `pread` elsewhere; direct IO for segments, buffered
  writes plus `fsync` for the WAL.
- `mmap` path for read-only and WASM deployments.
- Executor-driven prefetch: a scan announces its blocks; the IO layer
  issues them as one batch.

### 4.9 Integrity and encryption

- Checksums at WAL record, block, and section level. A failure returns an
  error, is logged, and flags the segment for repair from replica or backup.
- Encryption at rest per block with AES-256-GCM. A store master key wraps
  per-segment data keys kept in the footer; rotation re-wraps keys, not data.
- `mmdb verify` and `mmdb scrub` check everything offline or online.

### 4.10 On-disk layout

```
store/
├── MANIFEST-000012   segment list per level, catalog pointer (a log of edits)
├── CURRENT
├── wal/000041.wal ...
├── seg/000913.seg ...
├── blob/000017.blob ...
├── snap/             hard-linked segment sets for snapshots
└── LOCK
```

---

## 5. Indexing

### 5.1 Two index families

| Family          | Where                                   | Consistency                                | Kinds                                           |
|-----------------|-----------------------------------------|--------------------------------------------|-------------------------------------------------|
| Global          | Kernel keys (`0x02`, `0x03`)            | Same transaction as the document           | Path (B-tree), unique, multikey (arrays), reverse adjacency, TTL |
| Segment-local   | Inside each segment                     | Built at flush; memtable scanned directly  | Inverted (text), HNSW (vector), S2 (geo), zone maps |

Global indexes give exact semantics for lookups, uniqueness and
`$lookup`. Segment-local indexes suit ranked search, where the memtable is
small enough to scan and compaction keeps per-collection segment count
bounded (typically under 20), so fan-out stays cheap.

### 5.2 The index trait

```rust
trait IndexKind {
    fn on_insert(&self, doc: &Doc, ctx: &mut WriteCtx);           // global
    fn on_delete(&self, doc: &Doc, ctx: &mut WriteCtx);           // global
    fn build_local(&self, docs: SegmentDocs) -> LocalIndexBytes;  // segment-local
    fn probe(&self, pred: &Predicate, src: IndexSource) -> DocIdStream;
    fn cost(&self, pred: &Predicate, stats: &ShapeStats) -> CostEstimate;
}
```

### 5.3 Built-in indexes

- **Path index**: B-tree over one or more paths; multikey over arrays
  (one entry per element); partial (filtered); unique; sparse; covering.
  Works on any path regardless of shape; shapes without the path are
  skipped at build time.
- **Reverse adjacency**: automatic for every `ref` path, see §3.5.
- **Inverted**: per segment, tokenizer pipeline (Unicode segmentation,
  case folding, language stemmers, optional n-grams), positions, block
  skipping, BM25 statistics; phrase and proximity.
- **HNSW**: per segment, M=16, efConstruction=200 default; raw or
  quantized vectors (int8 scalar or product quantization). Filtered
  search passes a doc-id bitmap into traversal. Deletes are tombstones
  until compaction rebuilds the graph.
- **S2 cells**: adaptive-level cell covering; `$geoWithin`,
  `$geoIntersects`, `$near` pruned by cells then refined exactly.
- **Zone maps**: automatic min/max/null per path per block.
- **Auto-indexing advisor**: the optimizer records predicates that fell
  back to scans; `db.coll.suggestIndexes()` returns candidates with
  estimated benefit. Optional `auto_index: true` builds them in the
  background once a predicate repeats above a threshold.

---

## 6. Transactions and concurrency

### 6.1 Timestamps

A hybrid logical clock issues monotonic 64-bit timestamps. Every write
has a commit timestamp; every read has a snapshot timestamp. The same
timestamps drive time travel and CRDT ordering.

### 6.2 MVCC

Versions are keyed `[user key][~commit_ts]`, newest first: a point read
at snapshot `S` is one seek plus one step. Tombstones are versions with a
delete flag.

### 6.3 Isolation levels

- **Snapshot isolation** (default): write-write conflicts detected at
  commit against the newest version of each written key.
- **Serializable**: SSI; read sets tracked as key ranges, dangerous
  rw-antidependency structures abort the pivot. Segment-local index reads
  are recorded as whole-collection ranges (conservative, correct).
- **Read committed**: per-operation snapshots for long analytical sessions.

Transactions span any number of documents and collections. The API is
`session.transaction(fn)` with automatic retry on conflict.

### 6.4 Write path

```mermaid
sequenceDiagram
    participant C as Client
    participant T as Txn manager
    participant M as Memtable
    participant W as WAL writer
    C->>T: begin (snapshot S)
    C->>T: insert/update/delete (buffered write set + index entries)
    C->>T: commit
    T->>T: validate write set (and read set if serializable)
    T->>T: assign commit ts C > S
    T->>W: append batch + commit record
    W-->>T: group fsync done
    T->>M: publish versions at C
    T-->>C: ok
```

Updates are applied as **update operators** (`$set`, `$inc`, `$push`,
`$pull`, `$unset`, `$rename`, `$min/$max`, `$addToSet`, `$currentDate`,
and pipeline-form updates) against the snapshot version and written as a
full new version with the resulting shape. For mergeable collections the
operator itself is logged as a CRDT op.

### 6.5 Garbage collection

The GC watermark is the minimum snapshot of any open transaction, change
stream or retained snapshot, bounded by `max_version_age` (default 10 min,
`SnapshotTooOld` beyond it). History windows (§3.6) retain versions past
the watermark for collections that ask for it; everything else is dropped
at compaction.

### 6.6 Large transactions and bulk load

Write sets above `txn_spill_threshold` (64 MB) spill to a temporary
segment. Bulk import writes L0 segments directly and publishes them in one
manifest edit.

---

## 7. Query surface

### 7.1 Principle

Queries are documents. A request is a JSON (or MCV) document; a result is
a stream of documents. There is nothing to parse except JSON, so the
surface is identical across every binding and protocol, and a query can be
stored, versioned, diffed and subscribed to like any other document.

### 7.2 Document operations

```jsonc
{ "insert": "users", "docs": [ { "_id": "u1", "name": "Ada", "tags": ["x"] } ] }
{ "find":   "users", "filter": { "tags": "x", "age": { "$gte": 18 } },
            "project": { "name": 1 }, "sort": { "name": 1 }, "limit": 20 }
{ "update": "users", "filter": { "_id": "u1" }, "update": { "$inc": { "visits": 1 } }, "upsert": true }
{ "delete": "users", "filter": { "inactiveSince": { "$lt": "2025-01-01" } } }
{ "get": "kv", "key": "session:abc" }          // KV fast path
{ "put": "kv", "key": "session:abc", "value": { "uid": "u1" }, "ttl": "30m" }
```

Filter operators: comparison (`$eq $ne $gt $gte $lt $lte $in $nin`),
logical (`$and $or $not $nor`), element (`$exists $type`), array
(`$all $elemMatch $size`), text (`$regex $text`), geo
(`$near $geoWithin $geoIntersects`), vector (`$knn`), graph
(`$reachable`), temporal (`$within` for time ranges, `$asOf`).

### 7.3 Pipelines

The aggregation language. A pipeline is an array of stages; each stage is
a document; stages are composable and the optimizer reorders what it can
prove safe.

| Stage           | Purpose                                                       |
|-----------------|---------------------------------------------------------------|
| `$match`        | Filter (index-aware)                                          |
| `$project` `$addFields` `$unset` | Reshape documents                            |
| `$unwind`       | Array to rows                                                 |
| `$group`        | Aggregation with accumulators (`$sum $avg $min $max $first $last $push $addToSet $count $percentile $hll`) |
| `$sort` `$limit` `$skip` `$sample` | Ordering and paging                        |
| `$lookup`       | Join to another collection by equality, by `ref`, or by sub-pipeline |
| `$traverse`     | Bounded graph expansion over refs (§3.5)                       |
| `$search`       | Hybrid ranked retrieval: text, vector, geo, recency, filters fused by reciprocal rank fusion or weighted sum (§7.4) |
| `$knn`          | Pure vector k-NN with optional pre-filter                      |
| `$window`       | Window functions, including time-based (`$timeBucket`, `$locf`, `$interpolate`, `$rateOfChange`) |
| `$facet`        | Several sub-pipelines over one input                           |
| `$graphStats`   | Degree, connected component, PageRank over a traversal result  |
| `$validate`     | Report documents failing a schema                              |
| `$fn`           | Call a WASM function as a vectorized stage                     |
| `$out` `$merge` | Write results to a collection (transactionally)                |
| `$live`         | Terminal stage: subscribe instead of returning once (§7.5)     |

Every stage lowers to the logical algebra below; there are no stages
that bypass the optimizer.

### 7.4 Hybrid search

```jsonc
{ "aggregate": "products", "pipeline": [
  { "$search": {
      "text":    { "path": ["title", "description"], "query": "trail running shoe", "weight": 1.0 },
      "vector":  { "path": "embedding", "query": "$$qvec", "k": 200, "weight": 1.5 },
      "geo":     { "path": "warehouse", "near": [77.59, 12.97], "decay": "10km" },
      "recency": { "path": "listedAt", "halfLife": "30d" },
      "filter":  { "stock.qty": { "$gt": 0 } },
      "fusion":  "rrf", "limit": 50 } },
  { "$traverse": { "from": "$supplier", "via": "partners", "depth": [0, 2],
                   "filter": { "_id": "$$partner" }, "as": "reach", "minMatches": 1 } },
  { "$lookup": { "from": "price_history", "localField": "_id", "foreignField": "product",
                 "pipeline": [ { "$match": { "ts": { "$gte": "$$since" } } },
                               { "$window": { "$timeBucket": { "path": "ts", "size": "1h",
                                   "output": { "avgPrice": { "$avg": "$price" } } } } } ],
                 "as": "prices" } },
  { "$project": { "title": 1, "score": 1, "prices": 1 } }
] }
```

Each retriever runs against its own index family, produces a ranked
candidate list, and the fusion stage merges them. The filter is pushed
into every retriever (as a bitmap for HNSW and inverted probes).

### 7.5 Live pipelines

Any pipeline can end in `$live`. The engine registers it, returns the
current result, then pushes deltas as committed changes arrive. Maintenance
is **incremental**: the maintainer consumes the WAL tail, maps each
changed document through the pipeline's stages using differential
operators (insert/retract deltas for `$group`, re-probe for `$lookup`,
re-score for `$search` candidates), and emits only the changed output
documents. A live pipeline with `persist: "name"` becomes a materialized
view stored in a system collection, queryable like any collection and
always current to the last commit. Live pipelines are the mechanism behind
reactive UIs, dashboards, alerts and triggers.

### 7.6 Logical algebra, optimizer, executor

- **Algebra**: `Scan`, `IndexProbe`, `Filter`, `Project`, `Unnest`,
  `PathGet`, `Join` (hash, index nested-loop, merge), `Aggregate`,
  `Window`, `Sort`, `Limit`, `Traverse`, `TopKByDistance`, `RankedMatch`,
  `Fuse`, `SpatialJoin`, `TimeBucket`, `Union`, `Recursive`, `Write`.
- **Optimizer**: Cascades-style; rules for predicate and projection
  pushdown, shape pruning (skip shapes lacking a path), zone-map pruning,
  index selection via `IndexKind::cost`, join ordering (DP ≤ 10, greedy
  beyond), `$limit` into top-k, pre- vs post-filter for k-NN,
  traversal depth bounding, `$lookup` to hash join when the foreign side
  fits in memory. Statistics per shape and path: counts, HyperLogLog
  distincts, histograms. Plan cache keyed by pipeline structure with
  parameters abstracted; invalidated by catalog version.
- **Executor**: pull-based iterators over **Arrow-compatible column
  batches** (2048 docs). Row blocks are decoded shape-wise into batches;
  column groups feed batches directly, often without decompression for
  dictionary and RLE columns. Vectorized expression kernels with SIMD
  (AVX2/AVX-512/NEON) for comparison, arithmetic, hashing, string
  predicates and vector distance. Morsel-driven parallelism. Hash
  aggregation and sort spill to temporary segments within a per-query
  memory budget. Zero-copy strings and bytes referencing pinned cache
  pages.
- `explain: true` on any request returns the plan with per-stage rows,
  time, bytes read, shapes and blocks pruned, indexes used, and advisor
  hints.

---

## 8. APIs and protocols

| Surface              | Transport                     | Notes                                                                |
|----------------------|-------------------------------|----------------------------------------------------------------------|
| Embedded             | In-process Rust crate, C ABI  | Bindings: Python, Node, Go, Java, Swift, Kotlin. Same engine, no server. |
| gRPC                 | HTTP/2                        | Native: MCV-encoded documents, streaming results, streaming blobs, batch writes, change streams, live pipelines. |
| HTTP/JSON            | HTTP/1.1, 2                   | `POST /db/{name}` with a request document; `GET /kv/{key}`; `GET /blobs/{hash}`; WebSocket for live pipelines. OpenAPI described. |
| Mongo wire (optional)| TCP/TLS, `OP_MSG`             | Cargo feature. Lets existing MongoDB drivers and tools talk to mmdb for the common subset (CRUD, aggregation core, indexes, transactions). Not a compatibility promise for every operator. |
| Change streams       | gRPC / WebSocket / embedded   | Ordered committed changes per collection from a timestamp or resume token; exactly-once by token; retained for `cdc_retention`. |
| Sync                 | gRPC bidirectional stream     | For mergeable collections: exchange CRDT ops since a vector clock, with per-collection and per-filter scoping so a device syncs only its slice. |

`mmdb serve ./store` turns a file into a service; the service is the
library plus listeners.

---

## 9. Durability, backup, recovery

- **Crash recovery**: replay manifest log, open segments, replay WAL since
  the last checkpoint into a fresh memtable, discard partial transactions.
  Bounded by memtable size, so seconds.
- **Snapshots**: hard-link the segment set and record the manifest;
  constant time.
- **Full backup**: copy a snapshot. **Incremental**: ship WAL and new
  segments since the last backup. **Point-in-time restore**: full backup
  plus WAL replay to a timestamp.
- **Export/import**: newline-delimited JSON or MCV streams per collection,
  shapes and indexes included, for portability.

---

## 10. Replication and clustering (Phase 3)

- **Raft** replicates the WAL to 3 or 5 nodes; the leader serves writes;
  followers serve snapshot reads at bounded staleness or exact timestamps.
  Followers run their own flushes and compactions; only the log ships.
- Leader leases give linearizable leader reads without round trips.
- Mergeable collections additionally sync peer-to-peer with edge replicas
  (phones, branch servers) that are not Raft members.
- Sharding (Phase 4): range by `(collection, _id)`; the key encoding
  already supports it.

---

## 11. Security

- Authentication: mTLS or bearer tokens (JWT, opaque) for gRPC/HTTP;
  SCRAM-SHA-256 on the Mongo wire feature; OS user in embedded mode.
- Authorization: role grants per collection and operation; **document-level
  policies** expressed as filter documents merged into every `$match` by
  the binder; field masking by path.
- TLS 1.3 on the wire; encryption at rest (§4.9); audit as a system
  collection.
- User code only runs in the WASM sandbox (§14).

---

## 12. Observability and operations

- Metrics (OpenMetrics and embedded callback): operation latency
  histograms, cache hit ratio, write stall time, compaction debt, WAL
  fsync latency, segments per level, live-pipeline lag, sync lag, GC
  watermark age, shape count per collection.
- OpenTelemetry traces per request with stage breakdown; structured logs.
- `mmdb` CLI: `serve`, `shell` (a JSON REPL with completion over the
  catalog), `verify`, `scrub`, `backup`, `restore`, `compact`, `stats`,
  `shapes`, `explain`, `export`, `import`, `sync`.
- All DDL-equivalents (index build, layout change, validation change,
  history window change) are online background jobs with progress and
  pause/resume.
- Admission control: per-request memory budget, max concurrency, L0
  slowdown and stop thresholds for writers.

---

## 13. Footprint and performance design

| Concern                | Design choice                                                                 |
|------------------------|-------------------------------------------------------------------------------|
| Binary size            | Rust, static link; Mongo wire, HTTP, gRPC, FTS languages, sync are Cargo features. |
| Idle memory            | Lazy memtable allocation; cache minimum 16 MB; parked idle threads.           |
| Storage size           | Shapes + column encodings (5–15× over raw JSON); blob dedup; leveled compaction ~1.1× space amplification. |
| Write amplification    | Tiered L0, value separation, partition-local compaction.                      |
| Read amplification     | Ribbon filters, shape pruning, zone maps, column groups, S3-FIFO cache.       |
| CPU                    | Vectorized execution, SIMD, no per-document virtual dispatch, no GC pauses.   |
| Latency predictability | Bounded group-commit window, rate-limited compaction, admission control.      |
| Fast paths             | `get`/`put`/`find by _id` skip the planner: one memtable probe plus at most one block read per level. |

---

## 14. Extensibility

- **WASM functions** (Wasmtime, fuel and memory limits, no host access)
  as `$fn` pipeline stages, update operators, validation hooks, triggers
  on change streams, and sync conflict resolvers for custom CRDT fields.
  Functions receive MCV batches; vectorized by default.
- **Embedding hooks**: a registered function or external consumer fills a
  `vector` field from a `text` field on write; the engine never calls out
  to a network inside a transaction.
- **Pluggable index kinds** via `IndexKind`; pluggable tokenizers.
- **Foreign collections**: read-only scans over JSON Lines, Parquet, CSV
  or another mmdb store, for import and federation.

---

## 15. Codebase layout

```
mmdb/
├── Cargo.toml
├── crates/
│   ├── mmdb-types      Value, MCV, shapes, memcomparable keys, CRDT field types
│   ├── mmdb-kernel     WAL, memtable, segments, column groups, compaction, blobs, cache, IO
│   ├── mmdb-index      IndexKind + path, adjacency, inverted, hnsw, s2, zonemap, advisor
│   ├── mmdb-txn        HLC, MVCC, SI/SSI, GC and history windows
│   ├── mmdb-catalog    system collections: collections, shapes, indexes, pipelines, users, stats
│   ├── mmdb-query      request documents → binder → logical algebra
│   ├── mmdb-plan       optimizer, plan cache
│   ├── mmdb-exec       vectorized executor, operators, SIMD kernels, spilling
│   ├── mmdb-live       incremental maintenance for live pipelines and materialized views
│   ├── mmdb-sync       CRDT op exchange, vector clocks, scoped sync
│   ├── mmdb-api        embedded API, change streams
│   ├── mmdb-server     gRPC, HTTP/JSON, optional Mongo wire
│   ├── mmdb-repl       Raft (Phase 3)
│   ├── mmdb-wasm       sandbox
│   ├── mmdb-cli
│   └── mmdb-sim        deterministic simulation harness
├── bindings/           python, node, go, java, swift, kotlin, c
└── docs/
```

Dependencies point strictly downward; the kernel knows nothing about
pipelines, and the query layer knows nothing about files.

---

## 16. Testing strategy

- **Deterministic simulation**: clock, filesystem and network are traits;
  thousands of seeded schedules with crashes, torn writes, slow disks,
  partitions and reordered IO; invariants checked after every recovery:
  no lost acknowledged write, no visible uncommitted write, checksums
  valid, indexes consistent with documents, live pipelines equal to their
  from-scratch recomputation, CRDT replicas converged.
- **Property tests** for MCV, shapes (pack/unpack identity, folding),
  key ordering, CRDT merge laws (commutative, associative, idempotent).
- **Fuzzing**: request-document parser, MCV decoder, segment reader, wire
  protocols.
- **Isolation checking**: Elle-style histories for SI and serializable.
- **Conformance**: a document-query suite, a graph traversal suite, ANN
  recall thresholds, text relevance regression set.
- **Performance budgets** in nightly CI; a missed budget fails the build.

---

## 17. Failure modes and responses

| Failure                                  | Response                                                                   |
|------------------------------------------|----------------------------------------------------------------------------|
| Power loss mid-commit                    | WAL CRC stops replay at the torn record; the transaction was never visible. |
| Corrupted block                          | Checksum error to caller; segment flagged; repaired from replica or backup. |
| Disk full                                | Writes refused before WAL append; reads and compaction continue.            |
| Shape explosion                          | Shape folding caps shapes at `max_shapes`; layout changes, documents do not. |
| Runaway request memory                   | Per-request budget, spill, then abort the request, never the process.       |
| Long reader blocks GC                    | `max_version_age`; reader receives `SnapshotTooOld`.                        |
| Write burst exceeds compaction           | L0 slowdown then stop thresholds; latency degrades smoothly.                |
| Live pipeline falls behind               | Lag metric; beyond `max_live_lag` the view is rebuilt from a snapshot while serving the stale result marked `stale: true`. |
| Sync conflict on non-CRDT field          | Impossible by construction: every field in a mergeable collection has a merge rule; default is LWW by HLC. |
| Clock jumps backwards                    | HLC stays monotonic; a jump beyond `max_clock_skew` refuses writes until corrected. |
| Malicious or buggy WASM function         | Fuel and memory limits; the request fails, the server stays up.             |


---

## 18. Implementation status (code v0.1, 2026-12-22)

| Area | Built | Simplified or pending |
|------|-------|-----------------------|
| Value system (§3.1) | All types, extended JSON, MCV encoding with offset tables, memcomparable keys | `decimal128` not yet; `set` type represented as array |
| Shapes (§3.2) | Inference, interning, per-document shape id header, `shapes` introspection with path/type statistics; projection pushdown decodes only needed top-level fields through the MCV offset table when a shape is wide | Shape-packed slots and column groups: documents are stored as `shape_id + MCV`; shape folding not needed yet |
| Collections (§3.3) | id/bytes key modes, JSON Schema validation, history window, TTL, mergeable, time-series collections (time-ordered ids, time-window queries as `_id` ranges, retention sweep, `$timeBucket` with `$rate` and gap filling, `$downsample`, `timeseries stats`) | Layout policy is not implemented (single LSM); time partitioning is by key order rather than separate partitions |
| Implicit graph (§3.5) | Reverse adjacency index maintained per `ref`, `$traverse` in/out/both, `$graphLookup` | — |
| Time travel (§3.6) | `asOf`, `history`, `diff`, per-collection GC floor, `SnapshotTooOld`, point-in-time restore (`mmdb restore --until`) | — |
| Mergeable collections (§3.7) | LWW fields, PN-counters, add-wins sets, delete/resurrect, op log, vector clocks, scoped pull, Rust and JS peers converge | Custom CRDT resolvers in WASM pending |
| Kernel (§4) | WAL + one record per commit, memtable (BTreeMap), segments with block index, bloom filter, checksums, manifest, L0→L1 leveled compaction with GC policy, LRU block cache, blob store, orphan-segment cleanup, `Store::restore_to` | Columnar layout, self-organizing column groups, S3-FIFO, io_uring, encryption at rest, ribbon filters, value separation (blobs are explicit) |
| Indexes (§5) | Path (compound, multikey, unique, sparse), text (postings + BM25), vector (HNSW, filtered), geo (geohash cells, used for `$near`/`$geoWithin`/`$geoIntersects`), adjacency, TTL, planner | Text and vector indexes are global rather than segment-local; HNSW is in memory and rebuilt lazily; geohash cells instead of S2 (D18); index advisor pending |
| Transactions (§6) | Snapshot isolation, serializable via read-set validation, commutative counters, multi-document, bulk insert, mergeable collections never conflict, commit hook and read-only mode for replication | Write-set spilling for very large transactions pending |
| Query surface (§7) | Document ops, filters, update operators, expressions, 35+ pipeline stages including `$search` fusion, `$knn`, `$window`, `$facet`, `$out/$merge`, `$fn` (WASM), live pipelines by re-evaluation and diff, `explain` | Differential maintenance of live pipelines, cost-based join ordering |
| Compute near data (§14) | WASM functions via `wasmi` with fuel and memory limits (D17); `callFunction`, `$fn` stage, triggers on the change log (`serve --triggers`) | Vectorized (batch) ABI, MCV input instead of JSON, functions as validators and sync resolvers |
| APIs (§8) | HTTP/JSON, REST routes, SSE change streams and live pipelines, blobs, sync endpoints, JS client with a local query engine (filters, most pipeline stages, `$knn`, `$text` offline), CLI, MongoDB wire protocol listener (`mmdb-mongo`: hello, CRUD, aggregate, distinct, findAndModify, indexes, collections, explain, SCRAM-SHA-256 users, real cursors with `getMore`/`killCursors`, decimal128 and minKey/maxKey decoding, pipeline-form updates) | gRPC, WebSocket; Mongo: SASLprep, SCRAM-SHA-1, sessions/transactions semantics, pipeline-form `findAndModify` |
| Durability (§9) | Crash recovery, torn-WAL truncation, `verify`, `backup`, point-in-time `restore`, export/import, crash-consistency tests | — |
| Replication (§10) | Raft (`mmdb-repl`): leader election with pre-vote, log replication with fsync, majority commit, follower apply via `apply_replicated`, catalog reload, read-only followers with leader hint, log compaction behind a kept tail, snapshot catch-up by streaming the key space, persisted applied index, 3-node failover and compaction/snapshot tests; peer sync for mergeable collections. Sharding (`mmdb-router`): stateless router placing documents by hash of `_id`, targeted routing, scatter-gather merge, aggregation tails in the router, 3-shard test | Dynamic membership, leader leases/linearizable follower reads, incremental snapshots; router: cross-shard transactions, secondary-key placement, change streams/live/sync/blobs through the router |
| Security (§11) | Bearer token; RBAC with roles, per-collection op grants and document-level policy filters (`--auth-file`) | TLS termination (use a reverse proxy), encryption at rest, audit log |
| Ops (§12) | `stats`, `verify`, `maintenance` (TTL, log trimming, blob GC), `GET /metrics` (OpenMetrics), `MMDB_LOG=1` request log, CLI | Tracing |
| Testing (§16) | Unit tests per module, integration tests through the request API (including time series), HNSW recall, CRDT convergence, kernel crash-consistency (torn WAL at random offsets, orphan segments), Mongo wire tests (SCRAM, cursors, decimal128), 3-node Raft failover and compaction/snapshot tests, 3-shard router test, JS local query test, end-to-end script (server, CLI sync, JS client, WASM, metrics, RBAC, restore, Raft) | Deterministic simulation harness with injected IO faults, fuzzing, Elle checking |
