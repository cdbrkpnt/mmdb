# mmdb — the NoSQL engine that stores everything and forgets nothing

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.98%2B-orange.svg)](https://www.rust-lang.org)
[![Docs](https://img.shields.io/badge/docs-cdbrkpnt.github.io%2Fmmdb--docs-0d6e6e.svg)](https://cdbrkpnt.github.io/mmdb-docs/)
[![Benchmarks](https://img.shields.io/badge/benchmarks-vs%20SQLite-6f42c1.svg)](https://cdbrkpnt.github.io/mmdb-docs/comparison.html)
[![Binary](https://img.shields.io/badge/binary-10%20MB%2C%20one%20file-success.svg)](#quickstart)

![mmdb console dashboard](docs/images/console-dashboard.jpg)

mmdb is a single-binary, embeddable NoSQL database. Documents are the
native unit. Key-value, time-series, graph, vector, full-text, geospatial
and blob data are all expressed as documents and queried through one
JSON-native pipeline language. No SQL, no schema required, ACID across
collections, and every read can be pointed at any moment in the past.

What makes it different:

| Idea                      | What it means for you                                                   |
|---------------------------|-------------------------------------------------------------------------|
| **Shapes**                | Schemaless on the outside, columnar on the inside. The engine learns the shapes of your documents and stores each as `shape_id + packed values`, so a schemaless collection compresses and scans like a typed table. |
| **Implicit graph**        | Any `$ref` field is an edge. Reverse adjacency is maintained automatically. Traverse your data as a graph without ever defining an edge collection. |
| **Time travel by default**| Every collection keeps history for a configurable window. `asOf(ts)` on any read, `diff(a, b)` on any document, no setup. |
| **Live pipelines**        | Any query can be subscribed to. The engine maintains the result incrementally and pushes deltas. Materialized views are just live pipelines that persist. |
| **Hybrid search native**  | Text relevance, vector similarity, filters, geo and recency fuse in one `$search` stage with reciprocal rank fusion. |
| **Self-organizing layout**| Compaction watches which fields queries touch and splits hot fields into their own column groups. The store rearranges itself for your workload. |
| **Sync-native**           | A collection can be `mergeable`: documents become CRDTs, embedded replicas work offline and converge when they reconnect. One engine from phone to server. |
| **Compute near data**     | WASM functions run as pipeline stages, triggers and change-stream consumers inside the sandbox. |

## Agentic capabilities

mmdb is built to be used by agents as much as by people:

- **MCP server** at `POST /mcp` on every server (and `mmdb mcp <store>` over stdio):
  19 tools covering databases, collections and their shapes, find, aggregate,
  hybrid search, insert, update, delete, history, key-value, memory and stats.
  Readers get the read-only tool set. Add it to Claude Code with
  `claude mcp add --transport http mmdb http://127.0.0.1:7777/mcp`.
- **Ask**: `{"ask": "which customers spent most last week?", "db": "shop"}` has
  a language model write and run the queries (read-only by default), and
  returns the answer with every request it ran. Providers: Anthropic (Claude,
  default) and any OpenAI-compatible chat API (DeepSeek, OpenAI, Groq,
  OpenRouter, Mistral, Gemini, Ollama, vLLM, ...). Several can be configured
  at once; a request picks one with `"provider": "deepseek"` and may set
  `"model"`. Configure with environment variables (`DEEPSEEK_API_KEY`,
  `OPENAI_API_KEY`, `OLLAMA_MODEL`, ...) or from the console's Agents and MCP
  page, which applies changes without a restart. Anthropic credentials:
  `ant auth login   # or set ANTHROPIC_API_KEY, ant CLI: https://platform.claude.com/docs/en/cli-sdks-libraries/cli/quickstart`
- **Embeddings on write**: a collection created with
  `embed: {paths: ["body"], into: "embedding"}` vectorises documents in the
  background; `$knn` and `$search` accept plain text queries and embed them
  with the same provider. A local embedder works offline; Voyage or any
  OpenAI-compatible endpoint plugs in through environment variables.
- **Agent memory**: `remember`, `recall` (hybrid similarity, text and
  recency) and `forget`, per database.
- **Webhook triggers**: `createTrigger` with a `webhook` URL posts every
  matching change so external agents can react.

## Databases and users

Collections live in databases: `shop.orders` is collection `orders` in
database `shop`; a bare name means database `default`. Send `"db": "shop"`
in any request to scope unqualified names, and use `listDatabases`,
`createDatabase`, `dropDatabase`. Users and sessions: `POST /v1/auth/setup`
creates the first administrator, `POST /v1/auth/login` returns a bearer
token, admins manage users under `/v1/auth/users`; roles `admin`, `writer`,
`reader` map onto the access rules, and `_system.*` is admin-only.

## Status

Working today (v0.1, about 18k lines of Rust plus a TypeScript client), all
covered by the test suite and `scripts/e2e.sh`:

- Storage kernel: WAL with torn-write recovery, memtable, checksummed
  segments with block index and bloom filters, manifest, leveled compaction
  with time-travel-aware GC, block cache, content-addressed blob store.
- Engine: collections with inferred shapes, multi-document transactions
  (snapshot isolation, serializable, conflict detection), documents with the
  full filter and update operator set, path/unique/multikey indexes with a
  planner, full-text index with BM25, HNSW vector index with filtered k-NN,
  implicit graph over `$ref` with `$traverse`, geo queries, JSON Schema
  validation, TTL, time travel (`asOf`, `history`, `diff`), change log and
  streams, live pipelines, aggregation pipelines with 35+ stages, mergeable
  (CRDT) collections with peer sync.
- Geo index on geohash cells used by the planner for `$near`,
  `$geoWithin` and `$geoIntersects`; projection pushdown that decodes only
  the fields a query needs from the document's offset table.
- WASM functions in a `wasmi` sandbox with fuel and memory limits: `$fn`
  pipeline stage, `callFunction`, and change-driven triggers.
- Time-series collections: time-ordered ids, time-window queries as `_id`
  range scans, retention sweeps, `$timeBucket` with `$rate` and gap filling,
  `$downsample`, `timeseries stats`.
- Raft replication (3 or 5 nodes): leader-only writes, followers apply the
  committed write stream and answer 503 with a leader hint; log compaction
  with a kept tail, snapshot catch-up by state streaming, persisted applied
  index, pre-vote.
- Sharding router (`mmdb router`): documents placed by hash of `_id` over
  N servers, targeted ops routed to the owning shard, scatter-gather for
  the rest, aggregation tails merged in the router.
- Server: HTTP/JSON API, REST convenience routes, SSE change streams and
  live pipelines, blobs, sync endpoints, bearer auth, role-based access
  control with document-level policies, `GET /metrics` (OpenMetrics),
  background maintenance; MongoDB wire protocol listener for existing
  drivers (CRUD, aggregate, indexes, DDL, SCRAM-SHA-256 users, real
  cursors with `getMore`, pipeline-form updates).
- CLI: `serve`, `router`, `shell`, `exec`, `verify`, `stats`, `backup`,
  `restore` (point in time), `export`, `import`, `sync`, `maintenance`.
- JavaScript client with an offline-first CRDT store that syncs with the
  server (or with another store) and converges, plus a local query engine
  that runs the filter language and most pipeline stages (including `$knn`
  and `$text`) in the browser with no network.
- Tests: unit and integration tests, HNSW recall, CRDT convergence, kernel
  crash-consistency (torn WAL, orphan segments), a 3-node Raft cluster
  with leader failover plus a compaction-and-snapshot catch-up test, a
  3-shard router test, Mongo SCRAM and cursor tests, and `scripts/e2e.sh`
  covering HTTP, CLI sync, the JS local query engine and offline client,
  WASM, metrics, RBAC, restore and Raft.

Not built yet (designed in `docs/ARCHITECTURE.md`): true columnar segment
layout and self-organizing column groups, segment-local search indexes
(text and vector indexes are global; HNSW lives in memory and is rebuilt
lazily), dynamic Raft membership, Mongo SASLprep, SCRAM-SHA-1 and session
or transaction semantics, TLS termination (put a reverse proxy in front),
encryption at rest, and a deterministic simulation harness beyond the
crash tests. See [docs/ROADMAP.md](docs/ROADMAP.md).

## Documentation site

Published at https://cdbrkpnt.github.io/mmdb-docs/ (source: `docs/site/`,
republish with `scripts/publish-site.sh`).

Every server also serves the full documentation at `http://host:7777/docs/`
(62 pages: getting started, concepts, guides with curl/CLI/JavaScript tabs,
operations, reference, architecture, benchmarks). It is generated from
`docs/site/*.md` by `scripts/build-docs.mjs` into `web/docs/` and embedded
in the binary at build time.

## Web console

![Documents view with time travel](docs/images/console-documents.jpg)

Every server ships a browser console at `http://host:7777/ui/` (disable with
`serve --no-ui`). First visit creates the administrator; then sign in, pick a
database, and work with: collections and shapes, documents with time travel,
a query and pipeline editor with snippets for every stage, indexes,
history and diff, live change streams, live pipelines, key-value, blobs,
an offline-first replica that syncs, WASM functions and triggers, cluster
status with metrics, and admin actions. It is built from `web/` and
embedded in the binary; `scripts/build-web.sh` recompiles the client.

## Quickstart

```sh
cargo build --release                      # one binary: target/release/mmdb
./target/release/mmdb serve ./data --listen 127.0.0.1:7777

# every request is a JSON document
curl -XPOST localhost:7777/v1/db -d '{"insert":"users","docs":[{"_id":"u1","name":"Ada","tags":["math"]}]}'
curl -XPOST localhost:7777/v1/db -d '{"find":"users","filter":{"tags":"math"},"sort":{"name":1}}'
curl -XPOST localhost:7777/v1/db -d '{"update":"users","filter":{"_id":"u1"},"patch":{"$inc":{"visits":1}}}'
curl -XPOST localhost:7777/v1/db -d '{"aggregate":"users","pipeline":[{"$group":{"_id":null,"n":{"$count":{}}}}]}'

# REST shortcuts, key-value, blobs, time travel, change streams
curl -XPATCH localhost:7777/v1/collections/users/docs/u1 -d '{"$set":{"role":"admin"}}'
curl -XPUT  'localhost:7777/v1/kv/sessions/abc?ttl=30m' -d '{"uid":"u1"}'
curl -XPOST localhost:7777/v1/blobs --data-binary @photo.jpg
curl -XPOST localhost:7777/v1/db -d '{"find":"users","asOf":"2026-12-22T10:00:00Z"}'
curl -N    'localhost:7777/v1/changes?since=0'

# the same engine, embedded: no server needed
./target/release/mmdb exec ./data '{"count":"users"}'
./target/release/mmdb shell ./data

# MongoDB drivers, role-based access control, metrics
mmdb serve ./data --mongo-listen 127.0.0.1:27017       # mongosh mongodb://127.0.0.1:27017
mmdb serve ./data --mongo-listen 127.0.0.1:27017 --mongo-users app:s3cret   # SCRAM-SHA-256
mmdb serve ./data --auth-file auth.json                # tokens -> roles -> collections/ops/filters
curl localhost:7777/metrics

# WASM function as a pipeline stage (module exports memory/alloc/run, JSON in and out)
curl -XPOST localhost:7777/v1/db -d '{"createFunction":"score","wasm":{"$bytes":"<base64 wasm>"}}'
curl -XPOST localhost:7777/v1/db -d '{"aggregate":"users","pipeline":[{"$fn":{"name":"score","as":"score"}}]}'
curl -XPOST localhost:7777/v1/db -d '{"createTrigger":"audit","collection":"users","function":"score","on":["insert"]}'

# replication: three nodes, writes go to the leader, followers reply 503 with the leader address
mmdb serve ./n1 --listen :7781 --raft-id 1 --raft-listen :7791 --raft-peers 2=host2:7792,3=host3:7793

# sharding: a stateless router places documents by hash of _id over several servers
mmdb router --shards http://s1:7777,http://s2:7777,http://s3:7777 --listen 127.0.0.1:7700

# backup and point-in-time restore
mmdb backup ./data ./backup && mmdb restore ./backup ./data-at-10am --until 2026-12-22T10:00:00Z
```

Offline-first sync (any number of devices, direct or through the REST API):

```sh
# a mergeable collection: documents are CRDTs, writes never conflict
mmdb exec http://server:7777 '{"createCollection":"todos","options":{"mergeable":true}}'
mmdb exec ./laptop '{"createCollection":"todos","options":{"mergeable":true}}'
mmdb exec ./laptop '{"insert":"todos","docs":[{"title":"written offline"}]}'
mmdb sync ./laptop --remote http://server:7777 --loop 30     # push ours, pull theirs, forever
```

```ts
import { Mmdb, OfflineStore } from "@mmdb/client";          // clients/js
const store = new OfflineStore({ storage: localStorage });   // works with no network
store.collection("todos").update({ _id }, { $set: { done: true }, $inc: { edits: 1 } });
store.collection("todos").aggregate([{ $match: { done: false } }, { $group: { _id: "$owner", n: { $count: {} } } }]); // offline query
await store.sync(new Mmdb({ url: "https://api.example.com" })); // converges on reconnect
```

Run everything: `./scripts/e2e.sh` (builds, runs all tests, starts a server,
syncs two stores through it, runs the JavaScript local query engine and
offline client, a WASM function, RBAC, point-in-time restore and a 3-node
Raft cluster).

## Layout

```
crates/mmdb-types    values, extended JSON, MCV binary encoding, memcomparable keys, shapes, HLC
crates/mmdb-kernel   WAL, memtable, segments, compaction, cache, blobs, store
crates/mmdb-core     catalog, transactions, documents, indexes, planner, pipelines, CRDT sync, live
crates/mmdb-server   HTTP/JSON + SSE server, RBAC, metrics
crates/mmdb-mongo    MongoDB wire protocol listener (own BSON codec)
crates/mmdb-repl     Raft replication (compaction, snapshots)
crates/mmdb-router   sharding router over several servers
crates/mmdb-cli      the `mmdb` binary
clients/js           TypeScript client + offline-first store
docs/                architecture, decisions, roadmap, API reference
```

Design principles, in priority order: **robust** (ACID, checksummed,
crash-safe by construction, simulation-tested), **lightweight** (one
static binary, usable as a library, tens of MB of RAM), **efficient**
(log-structured writes, vectorized reads, columnar cold data),
**universal** (one value system, one kernel, one query language).

Documents:

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — the complete system design
- [docs/DECISIONS.md](docs/DECISIONS.md) — key decisions and the alternatives rejected
- [docs/ROADMAP.md](docs/ROADMAP.md) — delivery phases and exit criteria
- [docs/API.md](docs/API.md) — request language, HTTP routes, CLI, client
