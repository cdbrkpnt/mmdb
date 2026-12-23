# mmdb-core internal API contract (for parallel implementation)

All paths relative to `crates/mmdb-core/src`. Types: `Value`, `Document` (= BTreeMap<String, Value>) from `mmdb_types`;
`Txn` from `txn.rs`; `CollectionMeta`, `IndexMeta`, `IndexKind` from `catalog.rs`; `Result`/`EngineError` from `error.rs`.
Extended JSON <-> Value via `mmdb_types::json::{from_json, to_json, parse, parse_document}`.

## engine.rs (being written by the lead; this is the contract)

```rust
pub struct EngineOptions { pub store: mmdb_kernel::StoreOptions, pub cdc_retention_ns: i64, pub oplog_retention_ns: i64, pub max_version_age_ns: i64 }
impl Default for EngineOptions
pub struct Engine { pub store: mmdb_kernel::Store, pub notifier: crate::changes::Notifier, /* private */ }

impl Engine {
  pub fn open(dir: &std::path::Path, opts: EngineOptions) -> Result<Engine>;
  pub fn actor(&self) -> [u8; 16];
  pub fn catalog(&self) -> parking_lot::RwLockReadGuard<'_, crate::catalog::Catalog>;
  pub fn now_ts(&self) -> u64;                                   // HLC now

  // transactions
  pub fn begin(&self) -> Txn;                                    // snapshot isolation, now
  pub fn begin_with(&self, isolation: crate::txn::Isolation, as_of_nanos: Option<i64>) -> Result<Txn>; // as_of => read-only time travel
  pub fn commit(&self, txn: Txn) -> Result<u64>;                 // returns commit ts; Err(Conflict) on write-write conflict

  // collections / indexes (auto-commit, not txn scoped)
  pub fn create_collection(&self, spec: CollectionSpec) -> Result<CollectionMeta>;
  pub fn ensure_collection(&self, name: &str) -> Result<CollectionMeta>;   // create with defaults if missing
  pub fn resolve_collection(&self, name: &str) -> Result<CollectionMeta>;  // Err(NoCollection)
  pub fn drop_collection(&self, name: &str) -> Result<()>;
  pub fn list_collections(&self) -> Vec<CollectionMeta>;
  pub fn create_index(&self, coll: &str, spec: IndexSpec) -> Result<IndexMeta>;  // backfills
  pub fn drop_index(&self, coll: &str, name: &str) -> Result<()>;
  pub fn list_indexes(&self, coll: &str) -> Result<Vec<IndexMeta>>;

  // documents (txn scoped)
  pub fn get_doc(&self, txn: &mut Txn, coll: &CollectionMeta, id: &Value) -> Result<Option<Document>>;
  pub fn insert_doc(&self, txn: &mut Txn, coll: &CollectionMeta, doc: Document) -> Result<Value>;       // returns _id; Err(Duplicate) if exists
  pub fn replace_doc(&self, txn: &mut Txn, coll: &CollectionMeta, id: &Value, doc: Document) -> Result<()>; // upsert semantics
  pub fn delete_doc(&self, txn: &mut Txn, coll: &CollectionMeta, id: &Value) -> Result<bool>;
  pub fn find_docs(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document, opts: &FindOpts) -> Result<Vec<Document>>;
  pub fn count_docs(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document) -> Result<u64>;
  pub fn update_docs(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document, update: &Document, opts: &UpdateOpts) -> Result<UpdateResult>;
  pub fn delete_docs(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document, multi: bool) -> Result<u64>;
  pub fn scan_docs(&self, txn: &mut Txn, coll: &CollectionMeta, from: Option<&Value>, to: Option<&Value>, limit: usize, reverse: bool) -> Result<Vec<(Value, Document)>>; // KV range by _id
  pub fn candidates(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document) -> Result<crate::planner::Plan>;
  pub fn adjacency_in(&self, txn: &mut Txn, coll: &CollectionMeta, id: &Value) -> Result<Vec<(String /*source coll*/, String /*path*/, Value /*source id*/)>>;
  pub fn text_search(&self, txn: &mut Txn, coll: &CollectionMeta, query: &crate::text::TextQuery, limit: usize) -> Result<Vec<(Value, f64)>>; // uses text index if any, else naive
  pub fn text_search_index(&self, txn: &mut Txn, ix: &IndexMeta, query: &crate::text::TextQuery, limit: usize) -> Result<Vec<(Value, f64)>>;
  pub fn vector_search(&self, txn: &mut Txn, coll: &CollectionMeta, path: &str, q: &[f32], k: usize, filter: Option<&Document>) -> Result<Vec<(Value, f32)>>; // HNSW if a vector index on path exists, else brute force; distance ascending

  // time travel / introspection
  pub fn history(&self, coll: &str, id: &Value, limit: usize) -> Result<Vec<(u64 /*ts*/, Option<Document>)>>; // newest first
  pub fn shapes(&self, coll: &str) -> Result<Value>;             // {documents, shapes:[{id, count, fields:[{path,type}]}], paths:{path:{type:count}}}
  pub fn changes_since(&self, ts: u64, coll: Option<&str>, limit: usize) -> Result<Vec<crate::changes::Change>>;
  pub fn explain(&self, txn: &mut Txn, coll: &CollectionMeta, filter: &Document) -> Result<Value>;

  // blobs
  pub fn put_blob(&self, data: &[u8]) -> Result<Value>;         // Value::Blob{hash,len}
  pub fn put_blob_stream(&self, r: &mut dyn std::io::Read) -> Result<Value>;
  pub fn get_blob(&self, hash: &[u8; 32]) -> Result<Vec<u8>>;
  pub fn open_blob(&self, hash: &[u8; 32]) -> Result<std::fs::File>;

  // live pipelines
  pub fn live_register(&self, name: &str, request: Value, persist: bool) -> Result<Value>;   // returns initial snapshot {name, docs}
  pub fn live_poll(&self, name: &str) -> Result<(u64 /*generation*/, Vec<crate::live::Delta>)>; // refreshes if commits happened
  pub fn live_snapshot(&self, name: &str) -> Result<Vec<Document>>;
  pub fn live_list(&self) -> Vec<Value>;
  pub fn live_drop(&self, name: &str) -> Result<()>;

  // sync (mergeable collections)
  pub fn clock(&self) -> Result<crate::crdt::Clock>;
  pub fn ops_since(&self, since: &crate::crdt::Clock, collections: Option<&[String]>, filter: Option<&Document>, limit: usize) -> Result<Vec<crate::crdt::Op>>;
  pub fn apply_remote_ops(&self, ops: &[crate::crdt::Op]) -> Result<usize>;  // applied count

  // ops
  pub fn maintenance(&self) -> Result<Value>;   // TTL sweep, trim change log + oplog; returns report
  pub fn stats(&self) -> Value;
  pub fn verify(&self) -> Result<Vec<String>>;
  pub fn backup_to(&self, dest: &std::path::Path) -> Result<()>;
  pub fn flush(&self) -> Result<()>;
}

pub struct CollectionSpec { pub name: String, pub key: crate::catalog::KeyMode, pub validation: Option<serde_json::Value>, pub history_ns: Option<i64>, pub ttl: Option<crate::catalog::TtlSpec>, pub mergeable: bool }
impl CollectionSpec { pub fn from_value(name: &str, options: Option<&Document>) -> Result<CollectionSpec> } // parses {key:"id"|"bytes", validation:{...}, history:"7d"|0, ttl:{path, after:"30m"}, mergeable:true}
pub struct IndexSpec { pub name: Option<String>, pub kind: IndexKind }
impl IndexSpec { pub fn from_value(v: &Document) -> Result<IndexSpec> } // {name?, kind:"path"|"text"|"vector"|"geo", paths:[..]|path:"..", unique?, sparse?, dims?, metric?}; also Mongo-style {keys:{a:1,b:-1}, unique}
#[derive(Default)] pub struct FindOpts { pub projection: Option<Document>, pub sort: Option<Document>, pub limit: Option<usize>, pub skip: usize }
#[derive(Default)] pub struct UpdateOpts { pub upsert: bool, pub multi: bool, pub return_docs: bool }
pub struct UpdateResult { pub matched: u64, pub modified: u64, pub upserted_id: Option<Value>, pub docs: Vec<Document> }
pub fn apply_projection(doc: &Document, proj: &Document) -> Result<Document>; // inclusion/exclusion/computed expressions, _id default included
pub fn sort_docs(docs: &mut [Document], sort: &Document) -> Result<()>;      // {path: 1|-1,...}; also {"$score": -1}
```

Text search results carry the score; `find_docs` adds `_score` to docs when the filter used `$text`.

## pipeline.rs (agent A)

```rust
pub enum Source<'a> { Collection(&'a CollectionMeta), Docs(Vec<Document>) }
pub fn run(engine: &Engine, txn: &mut Txn, source: Source<'_>, stages: &[Value], vars: &crate::expr::Vars) -> Result<Vec<Document>>;
pub fn explain(stages: &[Value]) -> Value; // stage names + notes
```
Stages: `$match` (first stage on a collection uses `engine.candidates` then `filter::matches`; later stages filter in memory),
`$project`, `$addFields`/`$set`, `$unset`, `$replaceRoot`/`$replaceWith`, `$unwind` (string or {path, preserveNullAndEmptyArrays, includeArrayIndex}),
`$group` ({_id: expr|null, field: {$sum|$avg|$min|$max|$first|$last|$push|$addToSet|$count|$stdDevPop|$stdDevSamp|$median|$percentile{input,p}|$mergeObjects|$distinct}}),
`$sort`, `$limit`, `$skip`, `$sample {size}`, `$count "name"`, `$documents [..]`,
`$lookup` ({from, localField, foreignField, as} and {from, let, pipeline, as}; uses engine.find_docs with an equality filter per local value; batch via $in when possible),
`$traverse` ({from: expr for start id(s) (default "$_id"), via: ref path name (or "*" = any ref path), direction: "out"|"in"|"both", depth: [min,max] (default [1,1]), filter, as, unique: "node"|"path", includeStart}) — `out` reads ref values at `via` from the current doc and fetches targets with engine.get_doc; `in` uses engine.adjacency_in and filters by path; results placed under `as` as an array of docs each carrying `_depth`,
`$graphLookup` (Mongo-compatible shape: from, startWith, connectFromField, connectToField, as, maxDepth, depthField),
`$search` ({text:{path(s), query, weight}, vector:{path, query, k, weight}, geo:{path, near:[lon,lat], decay:"10km", weight}, recency:{path, halfLife:"30d", weight}, filter, fusion:"rrf"|"sum", limit}) producing `_score`; each retriever ranks candidates (text via engine.text_search, vector via engine.vector_search, geo/recency by scoring all docs of the collection that pass filter), fuse by reciprocal rank fusion (k=60) weighted or weighted sum of normalised scores,
`$knn` / `$vectorSearch` ({path, query (vector), k, filter, as: score field default "_distance"}),
`$geoNear` ({near, distanceField, maxDistance, key, query}),
`$window` ({$timeBucket:{path, size:"1h", partitionBy: expr?, output:{field: accumulator}}} → one doc per (partition, bucket) with `bucket` timestamp; `$locf:{path, partitionBy, sortBy}` fill nulls forward; `$rank:{sortBy, partitionBy, as}`; `$cumulativeSum:{path, partitionBy, sortBy, as}`),
`$bucket` ({groupBy, boundaries, default, output}), `$sortByCount expr`, `$facet {name: [stages]}`,
`$validate {schema}` → each doc gets `_valid: bool, _errors: [..]`,
`$graphStats` ({via, as}) → adds `_degree` (count of refs at via) — simple,
`$out "coll"` (replace collection contents within the txn: delete all then insert) and `$merge {into, on: "_id", whenMatched: "replace"|"merge"|"keepExisting", whenNotMatched: "insert"|"discard"}` using engine.ensure_collection + replace_doc/insert_doc,
`$fn` → Err(Unsupported("WASM functions are not built yet")).
Accumulators and expressions use `crate::expr::eval`. Sorting uses `engine::sort_docs`; projection `engine::apply_projection`.

## request.rs (agent B)

```rust
pub fn execute(engine: &Engine, req: &Value) -> Result<Value>;                 // auto-commits; handles DDL + everything
pub fn execute_in(engine: &Engine, txn: &mut Txn, req: &Value) -> Result<Value>; // txn-scoped data ops only
pub fn error_value(e: &EngineError) -> Value;                                   // {error:{code,message,status}}
```
Request documents (first matching key wins; collection names are strings). Common options: `"asOf": "<rfc3339>"|{"$date":..}` (read at that time), `"isolation": "snapshot"|"serializable"`, `"explain": true`.
- `{"insert": coll, "docs": [..] | "doc": {..}}` → `{inserted: n, ids: [..]}` (auto-creates the collection)
- `{"find": coll, "filter", "project"|"projection", "sort", "limit", "skip"}` → `{docs: [..]}`; `{"findOne": coll, "filter"}` → `{doc: {..}|null}`
- `{"update": coll, "filter", "patch": {update doc} (the key `update` already holds the collection name), "upsert", "multi" (default true), "returnDocs"}` → `{matched, modified, upsertedId?, docs?}`; `{"updateOne": ...}` sets multi=false
- `{"replace": coll, "id", "doc"}`; `{"delete": coll, "filter", "multi" (default true)}` → `{deleted}`; `{"deleteOne": ...}`
- `{"count": coll, "filter"}` → `{count}`; `{"aggregate": coll, "pipeline": [..], "let": {..}}` → `{docs}`; `{"aggregate": null, "pipeline": [{"$documents": [..]}, ...]}` allowed
- KV: `{"get": coll, "key"}` → `{key, value|null}`; `{"put": coll, "key", "value", "ttl": "30m"}` → `{ok:true}`; `{"del": coll, "key"}` → `{deleted}`; `{"scan": coll, "from", "to", "limit", "reverse"}` → `{items:[{key,value}]}` (KV collections are created with key mode bytes on first put; value stored as document `{_id: key, value: ...}`; `get` returns the stored value)
- DDL: `{"createCollection": name, "options": {...}}`, `{"dropCollection": name}`, `{"listCollections": true}` → `{collections:[meta...]}`, `{"createIndex": coll, "index": {...}}`, `{"dropIndex": coll, "name"}`, `{"listIndexes": coll}`
- `{"shapes": coll}`; `{"history": coll, "id", "limit"}` → `{versions:[{ts, time, doc|null}]}`; `{"diff": coll, "id", "from", "to"}` → `{from:{ts,doc}, to:{ts,doc}, changes:[{path, from, to}]}` (compute a flat path diff);
- `{"changes": true, "since": ts|rfc3339, "collection", "limit"}` → `{changes:[..], next: ts}`
- `{"live": "create", "name", "request": {...}, "persist"}`, `{"live": "poll", "name"}` → `{generation, deltas}`, `{"live": "snapshot", "name"}`, `{"live": "list"}`, `{"live": "drop", "name"}`
- `{"sync": "clock"}` → `{clock}`; `{"sync": "pull", "since": {clock}, "collections": [..], "filter": {...}, "limit"}` → `{ops, clock}`; `{"sync": "push", "ops": [..]}` → `{applied, clock}`
- `{"transaction": [req, req, ...], "isolation"}` → `{results: [..], ts}` all in one txn
- `{"stats": true}`, `{"verify": true}`, `{"maintenance": true}`, `{"ping": true}` → `{ok: true, version}`
- `{"explain": true, "find": coll, "filter"}` → plan description
Unknown op → `EngineError::BadRequest`. Values travel as extended JSON (`json::from_json` on input, `json::to_json` on output).

## mmdb-server (agent C) — crate `crates/mmdb-server`, lib + nothing else (CLI starts it)

`pub async fn serve(engine: std::sync::Arc<Engine>, addr: std::net::SocketAddr, token: Option<String>) -> anyhow::Result<()>` using axum 0.7, tokio.
Routes (JSON bodies are request documents; responses are `json::to_json` of result values; errors → status from `EngineError::status()` with `{error:{code,message}}`):
- `GET /healthz` → `{ok:true}`; `GET /v1/stats`
- `POST /v1/db` → `request::execute`
- `GET/PUT/DELETE /v1/kv/{coll}/{key}` (PUT body = JSON value, `?ttl=30m`), `GET /v1/kv/{coll}?from=&to=&limit=`
- `GET /v1/collections`, `POST /v1/collections/{coll}/docs` (insert), `GET /v1/collections/{coll}/docs?filter=<json>&sort=&limit=&skip=`, `GET/PUT/PATCH/DELETE /v1/collections/{coll}/docs/{id}` (PATCH body = update operators)
- `POST /v1/blobs` (raw body, returns `{"$blob":{hash,len}}`), `GET /v1/blobs/{hash}` (streams file), 
- `GET /v1/changes?since=&collection=` → SSE stream (`event: change`), long-poll loop using `engine.notifier.wait_past`
- `POST /v1/live/{name}` (body = request doc, registers if missing) → SSE: first `event: snapshot` then `event: delta` items as they happen
- `GET /v1/sync/clock`, `POST /v1/sync/pull` (body `{since, collections?, filter?, limit?}`), `POST /v1/sync/push` (body `{ops}`) → `{applied, clock}`
- Bearer token auth if `token` is Some (header `Authorization: Bearer ..`), permissive CORS, request body limit 64 MiB.
- A background tokio task runs `engine.maintenance()` every 60 s (via `spawn_blocking`).
Engine calls are blocking: wrap in `tokio::task::spawn_blocking`.

## mmdb-cli (agent D) — binary `mmdb`

clap subcommands: `serve <store> [--listen 127.0.0.1:7777] [--token T]`, `shell <store|http://url> [--token]` (JSON REPL: each line is a request document; `.help`), `exec <store|url> <json>`,
`verify <store>`, `stats <store>`, `backup <store> <dest>`, `export <store> <coll> [--out file]` (JSON Lines), `import <store> <coll> <file>`,
`sync <store> --remote <url> [--collections a,b] [--loop <secs>] [--token]` (bidirectional, via `mmdb_core::sync::sync_with` with an `HttpPeer` implemented with `ureq` against the `/v1/sync/*` routes),
`maintenance <store>`. Store options via `--memtable-mb`, `--cache-mb`.

## clients/js (agent D) — `clients/js/src/index.ts` (+ package.json, tsconfig, README)

`new Mmdb({url, token})` with `collection(name).insert/find/findOne/update/delete/count/aggregate`, `kv.get/put/del`, `blobs.put/get`, `changes(since, cb)` (EventSource/fetch SSE), `live(name, request, cb)`, `execute(req)`.
`new OfflineStore({ actor?, storage?: Storage-like })`: local in-memory document map per mergeable collection with CRDT semantics mirroring `crdt.rs` (LWW per path, inc counters, add/rem sets, delete) using its own HLC and actor id; `insert/update/delete/find` work offline and append ops to an outbox; `sync(client)` pushes outbox to `/v1/sync/push` and pulls from `/v1/sync/pull` with its clock, applying ops; persists state to `storage` (localStorage-like) under a key. Ops wire format = `crdt::Op::to_value` JSON: `{hlc, actor, seq, coll, id, op: set|unset|inc|add|rem|insert|delete, path?, value?}`.
