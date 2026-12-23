# mmdb API reference

This is the reference for everything a client can do with mmdb as it is
implemented today: the request-document language, the HTTP routes, the
`mmdb` command line, and the JavaScript client. Anything that exists in the
design but is not built yet is marked **not implemented** or **stubbed**.

Contents

1. [Values and extended JSON](#1-values-and-extended-json)
2. [Request documents](#2-request-documents)
3. [Filters](#3-filters)
4. [Update operators](#4-update-operators)
5. [Projections and sorting](#5-projections-and-sorting)
6. [Expressions](#6-expressions)
7. [Pipelines](#7-pipelines)
8. [Collections and indexes](#8-collections-and-indexes)
9. [Errors](#9-errors)
10. [HTTP API](#10-http-api)
11. [Command line](#11-command-line)
12. [JavaScript client and offline sync](#12-javascript-client-and-offline-sync)
13. [WASM functions and triggers](#13-wasm-functions-and-triggers)
14. [Replication (Raft)](#14-replication-raft)
15. [MongoDB wire protocol](#15-mongodb-wire-protocol)
16. [Sharding router](#16-sharding-router)

---

## 1. Values and extended JSON

Every value travels as JSON. Plain JSON maps directly: objects are documents,
arrays are arrays, strings are text, `true`/`false`/`null` as expected, and
numbers become `int` when integral (and within 64 bits) or `float`
otherwise. Types that JSON lacks are written as a single-key object:

| Wire form                                          | Type        | Notes                                                      |
|----------------------------------------------------|-------------|------------------------------------------------------------|
| `{"$date": "2026-12-22T10:00:00Z"}`                | `timestamp` | RFC 3339; nanosecond precision kept. Aliases `$ts`, `$timestamp`. A number is milliseconds since the epoch. |
| `{"$duration": "1h30m"}`                           | `duration`  | Units `ns us ms s m h d w`; a bare number is nanoseconds.   |
| `{"$uuid": "6ba7b810-9dad-11d1-80b4-00c04fd430c8"}`| `uuid`      |                                                            |
| `{"$bytes": "AQID"}`                               | `bytes`     | Standard base64. Alias `$binary`.                          |
| `{"$ref": {"coll": "users", "id": "u1"}}`          | `ref`       | Typed pointer to another document; every ref is a graph edge (see `$traverse`). `collection` is accepted for `coll`. |
| `{"$vector": [0.1, 0.2, 0.3]}`                     | `vector`    | 32-bit floats. Plain numeric arrays are also accepted wherever a vector is expected. |
| `{"$geo": {"type": "Point", "coordinates": [lon, lat]}}` | `geo` | GeoJSON `Point`, `LineString`, `Polygon` (outer ring only). |
| `{"$blob": {"hash": "<64 hex chars>", "len": 123}}`| `blob`      | Reference to content in the blob store (see `POST /v1/blobs`). |
| `{"$float": "NaN"}`                                | `float`     | Only emitted for non-finite floats.                        |

Output uses the same forms. Timestamps are always rendered in UTC with the
fewest fractional digits that preserve the value.

Documents are maps with a required `_id`. If an inserted document has no
`_id`, mmdb assigns a UUIDv7 as text. Any value type can be an `_id`.

Paths are dotted: `addr.city`, `items.0.sku` or `items[0].sku`. In filters,
a field segment that meets an array descends into it (so `tags: "x"`
matches a document whose `tags` array contains `"x"`).

---

## 2. Request documents

Every operation is a JSON document. The first recognised key names the
operation; the remaining keys are its arguments. The same documents are
accepted by `POST /v1/db`, by the `mmdb exec` and `mmdb shell` commands, and
by the JavaScript client's `execute()`.

Options accepted by every data operation:

| Key         | Meaning                                                                                          |
|-------------|--------------------------------------------------------------------------------------------------|
| `asOf`      | Read the data as it was at a point in time: RFC 3339 text, `{"$date": ...}`, `"now"`, or a raw HLC timestamp integer. The request becomes read-only. Fails with `snapshot_too_old` if the time is outside the collection's history window. |
| `isolation` | `"snapshot"` (default; alias `"si"`) or `"serializable"`.                                        |
| `explain`   | With `find`, `count` or `aggregate`: return the plan instead of running the query.               |
| `db`        | Database for every unqualified collection name in the request (default `default`). See 2.0.    |

### 2.0 Databases

A collection's full name is `<database>.<collection>`, for example
`shop.orders`. A name without a dot belongs to the `default` database, so
`{"find": "users"}` reads `default.users`. Both parts match
`[A-Za-z0-9_-]{1,64}`; a full name has exactly one dot.

`"db": "<name>"` on a request qualifies every unqualified collection name in
it: the operation's collection, `collection` arguments (`changes`,
`createTrigger`, `timeseries`), `$lookup.from`, `$graphLookup.from`,
`$out`, `$merge.into`, `$traverse.collection` (also inside `$facet` and
`$lookup.pipeline`), `sync.collections`, the inner request of `live`
`create`, and every item of a `transaction`. Names that already contain a
dot are left alone, so a request can mix databases. An unqualified `$ref`
inside a document points into the same database as the document that holds it.

The database `_system` is reserved for internal collections (`_system.users`,
`_system.live_<name>` for persisted live pipelines). It is hidden from
`listDatabases` and `listCollections` unless `"includeSystem": true`.

| Request | Response |
|---------|----------|
| `{"listDatabases": true, "includeSystem"?: bool}` | `{"databases": [{"name", "collections": n, "documents": n}]}` (`default` appears once it has a collection) |
| `{"createDatabase": name}` | `{"ok": true, "database": name}`; registers an empty database so it is listed |
| `{"dropDatabase": name}` | `{"dropped": n, "database": name}`; drops every collection in it (`_system` cannot be dropped) |
| `{"listCollections": true, "db": name}` | that database only; `"all": true` lists every database |

The MongoDB wire listener maps a command's `$db` to this `db` (`admin`,
`local`, `config` and the legacy `mmdb` map to `default`), so `use shop`
followed by `db.orders.find()` reads `shop.orders`; `listDatabases` and
`dropDatabase` map to the ops above.

A single-statement request runs in its own transaction and is retried up to
three times on a write conflict. Writes are durable (fsynced) when the
response arrives.

### 2.1 Documents

| Request | Response |
|---------|----------|
| `{"insert": coll, "docs": [doc, ...]}` or `{"insert": coll, "doc": {...}}` | `{"inserted": n, "ids": [...]}` |
| `{"find": coll, "filter": {...}, "project": {...}, "sort": {...}, "limit": n, "skip": n}` | `{"docs": [...]}` |
| `{"findOne": coll, "filter": {...}, "project": {...}, "sort": {...}}` | `{"doc": {...} \| null}` |
| `{"update": coll, "filter": {...}, "patch": {...}, "upsert": bool, "multi": bool, "returnDocs": bool}` | `{"matched": n, "modified": n, "upsertedId"?: id, "docs"?: [...]}` |
| `{"updateOne": coll, ...}` | same, with `multi` forced to `false` |
| `{"replace": coll, "id": id, "doc": {...}}` | `{"ok": true, "id": id}` (creates the document if missing) |
| `{"delete": coll, "filter": {...}, "multi": bool}` | `{"deleted": n}` |
| `{"deleteOne": coll, "filter": {...}}` | `{"deleted": n}` |
| `{"count": coll, "filter": {...}}` | `{"count": n}` |
| `{"aggregate": coll \| null, "pipeline": [...], "let": {...}}` | `{"docs": [...]}` |

Notes:

- `insert`, `update`, `replace` and `createIndex` create the collection
  with default options if it does not exist. `find`, `count`, `delete`
  on a missing collection return empty results rather than an error.
- The update document goes in **`patch`** (aliases `u`, `ops`), because
  `update` already holds the collection name. `patch` may hold update
  operators (`{"$set": ...}`) or a full replacement document.
- `multi` defaults to `true` for `update` and `delete`.
- `upsert` seeds the new document from the equality fields of the filter,
  applies the operators, then `$setOnInsert`.
- `project` (alias `projection`) and `sort` are described in section 5.
- `aggregate: null` runs a pipeline that starts from `$documents`.
- `let` binds variables readable as `"$$name"` inside the pipeline.

Example:

```json
{"update": "users", "filter": {"_id": "u1"}, "patch": {"$inc": {"visits": 1}, "$set": {"last": {"$date": "2026-12-22T10:00:00Z"}}}, "upsert": true, "returnDocs": true}
```

```json
{"matched": 1, "modified": 1, "docs": [{"_id": "u1", "last": {"$date": "2026-12-22T10:00:00Z"}, "visits": 3}]}
```

### 2.2 Key-value

A key-value collection stores one document per key: `{"_id": key, "value": ..., "_expires"?: timestamp}`. The first `put` creates it in bytes key mode with per-item expiry.

| Request | Response |
|---------|----------|
| `{"get": coll, "key": k}` | `{"key": k, "value": v \| null}` (expired items read as `null`) |
| `{"put": coll, "key": k, "value": v, "ttl": "30m"}` | `{"ok": true, "key": k}`; `ttl` is a duration string, a `$duration`, or seconds as an integer |
| `{"del": coll, "key": k}` | `{"deleted": 0 \| 1}` |
| `{"scan": coll, "from": k, "to": k, "limit": n, "reverse": bool}` | `{"items": [{"key": k, "value": v}, ...]}`; `from` inclusive, `to` exclusive, default limit 1000 |

Keys may be any value; text keys are the common case. Expired items are
removed by maintenance (section 2.7) and hidden from reads before that.

### 2.3 Collections and indexes

| Request | Response |
|---------|----------|
| `{"createCollection": name, "options": {...}}` | `{"collection": meta}` |
| `{"dropCollection": name}` | `{"ok": true}` (deletes all documents, indexes and shapes) |
| `{"listCollections": true, "db"?: name, "all"?: bool, "includeSystem"?: bool}` | `{"collections": [meta, ...], "database": name or null}`; each meta carries the full `name` plus `database` and `collection` |
| `{"createIndex": coll, "index": {...}}` | `{"index": meta}` |
| `{"dropIndex": coll, "name": name}` | `{"ok": true}` |
| `{"listIndexes": coll}` | `{"indexes": [meta, ...]}` |
| `{"shapes": coll}` | `{"collection", "documents": n, "shapes": [{"id", "count", "fields": [{"path", "type"}]}], "paths": {path: {type: count}}}` |
| `{"timeseries": "stats", "collection": coll}` | `{"collection", "timeField", "granularity", "documents", "approxBytes", "from", "to", "buckets", "series"?, "retention"}` for a time-series collection (section 8.3) |

Collection options and index definitions are described in section 8. A
collection `meta` has `id`, `name` (full, `db.collection`), `database`, `collection`, `key` (`"id"` or `"bytes"`),
`validation`, `history_ns` and `history` (a duration string), `ttl`,
`mergeable`, `created_ns`.

### 2.4 Time travel

| Request | Response |
|---------|----------|
| `{"history": coll, "id": id, "limit": n}` | `{"versions": [{"ts": hlc, "time": {"$date"}, "doc": {...} \| null}, ...]}` newest first; `doc: null` is a deletion; default limit 100 |
| `{"diff": coll, "id": id, "from": t, "to": t}` | `{"from": version, "to": version, "changes": [{"path", "from"?, "to"?, "kind": "added" \| "removed" \| "changed"}]}` |

`from` and `to` accept the same forms as `asOf` plus `"now"`; `from`
defaults to the oldest retained version, `to` to the newest. The diff is a
flat path-level comparison (arrays compare as whole values).

Plus `asOf` on any read, for example `{"find": "orders", "filter": {...}, "asOf": "2026-12-20T10:00:00Z"}`.

Versions are kept for the collection's `history` window (default 7 days);
older versions are dropped at compaction.

### 2.5 Change streams and live pipelines

| Request | Response |
|---------|----------|
| `{"changes": true, "since": ts, "collection": name, "limit": n}` | `{"changes": [{"ts", "time", "collection", "id", "op": "insert" \| "update" \| "delete", "doc"?}], "next": ts}` |
| `{"live": "create", "name": n, "request": {...}, "persist": bool}` | `{"name": n, "docs": [...]}` the initial result (alias `"register"`) |
| `{"live": "poll", "name": n}` | `{"generation": g, "deltas": [{"kind": "add" \| "change" \| "remove", "key", "doc"?}]}` |
| `{"live": "snapshot", "name": n}` | `{"name": n, "docs": [...]}` |
| `{"live": "list"}` | `{"live": [{"name", "request", "persist", "created_ns"}]}` |
| `{"live": "drop", "name": n}` | `{"ok": true}` |

`since` is a raw HLC timestamp (use the `next` or a change's `ts` as the
resume token) or a time in any `asOf` form; omitted means from the start of
the retained log. The change log is retained for 24 hours by default.

A live pipeline's `request` is any `find` or `aggregate` request. The engine
re-evaluates it after commits and reports deltas keyed by `_id` (or a hash
of the document when there is none). With `persist: true` the current result
is also written to a collection named `_live_<name>`. Live pipelines survive
restarts.

### 2.6 Sync (mergeable collections)

| Request | Response |
|---------|----------|
| `{"sync": "clock"}` | `{"clock": {actorHex: hlc, ...}}` |
| `{"sync": "pull", "since": clock, "collections": [names], "filter": {...}, "limit": n}` | `{"ops": [op, ...], "clock": clock}`; limit 1..10000, default 1000 |
| `{"sync": "push", "ops": [op, ...]}` | `{"applied": n, "clock": clock}` |

See section 12 for the operation wire format and the protocol.

### 2.7 Transactions and administration

| Request | Response |
|---------|----------|
| `{"transaction": [req, req, ...], "isolation": ...}` | `{"results": [...], "ts": commitTs \| null}`; every request runs in one transaction and commits atomically; only the data operations of 2.1 and 2.2 are allowed inside |
| `{"ping": true}` | `{"ok": true, "version", "actor"}` |
| `{"stats": true}` | storage and engine counters (`writes`, `flushes`, `compactions`, `segments_l0`, `segments_l1`, `segment_bytes`, `memtable_bytes`, `cache_hits`, `cache_misses`, `wal_bytes`, `open_snapshots`, `collections`, `indexes`, `livePipelines`, `actor`, `version`, `hlc`) |
| `{"verify": true}` | `{"ok": bool, "report": ["segment 00000001: ok (n entries)", "blob ...: ok", ...]}` |
| `{"maintenance": true}` | `{"expired": n, "changesTrimmed": n, "oplogTrimmed": n, "blobsRemoved": n}` |
| `{"explain": true, "find": coll, "filter": {...}}` | `{"collection", "plan": {"collection", "plan": "index idx_age (3 candidates)" \| "_id lookup" \| "text index ..." \| "collection scan", "indexes": [...]}}` |
| `{"explain": true, "aggregate": coll, "pipeline": [...]}` | as above plus `"stages": [{"stage", "note"}]` |
| `{"createFunction": name, "wasm": {"$bytes": base64} \| {"$blob": ...}, "fuel"?: n, "memoryBytes"?: n}` | `{"function": {"name", "hash", "len", "fuel", "memory_bytes", "created_ns"}}`; validates and compiles the module before storing it as a blob (section 13) |
| `{"dropFunction": name}` | `{"ok": true}` |
| `{"listFunctions": true}` | `{"functions": [...]}` |
| `{"callFunction": name, "input": value}` | `{"output": value}` |
| `{"createTrigger": name, "collection": coll, "function": fn | "webhook": "https://...", "on": ["insert","update","delete"]}` | `{"trigger": {...}}`; empty `on` means every operation; a webhook trigger POSTs `{trigger, collection, id, op, doc, ts}` as JSON with a 5 s timeout and one retry (section 13) |
| `{"dropTrigger": name}` / `{"listTriggers": true}` | `{"ok": true}` / `{"triggers": [...]}` |
| `{"runTriggers": true, "since": ts}` | `{"last": ts, "fired": n}`: runs triggers for changes after `since` (the server does this continuously with `--triggers`) |
| `{"runEmbeddings": true, "since": ts}` | `{"last": ts, "embedded": n}`: embeds changed documents of `embed` collections (section 17; the server runs this continuously) |

Concurrency: snapshot isolation detects write-write conflicts on documents
of non-mergeable collections and on catalog entries; serializable
transactions also abort when a key range they read was written by a later
commit. Mergeable collections never conflict: concurrent updates merge.

Read-only nodes: a Raft follower (section 14) or a store opened read-only
rejects every write with `read_only` (HTTP 503) and, over HTTP, names the
leader.

Projection pushdown: `find` with a plain inclusive projection decodes only
the projected, filtered and sorted top-level fields from each stored
document (through the MCV offset table) when the document's shape is
considerably wider than what the query needs. Results are identical to a
full decode.

---

## 3. Filters

A filter is a document of `path: condition` pairs and logical operators;
all pairs must match. A condition is either a literal (equality, with array
containment) or an operator document.

| Operator | Meaning |
|----------|---------|
| `{path: value}` / `$eq` | Equal, or an array at `path` contains `value`. `null` also matches a missing path. |
| `$ne` | Not `$eq`. |
| `$gt`, `$gte`, `$lt`, `$lte` | Ordered comparison; only within the same type class (numbers with numbers, text with text, ...). |
| `$in: [...]`, `$nin: [...]` | Any / none of the values equal (regex documents allowed inside `$in`). |
| `$exists: bool` | Path present or absent. |
| `$type: "text"` or `["int", "float"]` | Type name: `null bool int float text bytes timestamp duration uuid ref array map vector geo blob`; `string`, `number`, `date`, `object` are accepted aliases. |
| `$regex: "pat"`, `$options: "imsx"` | Regular expression on text values (`i`, `m`, `s` flags honoured). |
| `$startsWith`, `$endsWith`, `$contains` | Substring tests on text. |
| `$all: [...]` | Array contains every value. |
| `$size: n` | Array length. |
| `$elemMatch: {...}` | Some array element matches the sub-filter (or operator document). |
| `$mod: [d, r]` | Integer modulus. |
| `$within: "24h"` | Timestamp is within the last duration (`now - d <= value`). |
| `$near`, `$nearSphere` | `{"point": [lon, lat] \| geo, "maxDistance": m, "minDistance": m}` (also `$geometry`, `$maxDistance`); distances in metres on a sphere. A bare point means no distance limit. |
| `$geoWithin` | `{"$geometry": polygon}`, `{"$box": [[lon,lat],[lon,lat]]}`, `{"$center": [[lon,lat], metres]}`, `{"$centerSphere": [[lon,lat], radians]}`. |
| `$geoIntersects` | `{"$geometry": ...}` bounding-box test, exact for points. |
| `$not: {...}` | Negates an operator document at the path. |

Top-level logical operators: `$and: [f, ...]`, `$or: [...]`, `$nor: [...]`,
`$not: {filter}`, `$expr: expression` (section 6; truthy means match),
`$text: "query"` or `{"$search": "query"}`, `$jsonSchema: {...}` (section 8),
`$comment` (ignored).

Text queries: words are terms (lower-cased, light stemming, stop-words
dropped); `"quoted words"` is a phrase; `-word` excludes. All terms must
match. With a text index the planner ranks candidates by BM25 and `find`
adds a `_score` field to each document; without one it scans and matches
all text in the document.

Geometry can be written as `$geo`, as a GeoJSON object, as `[lon, lat]`, or
as `{"lon": x, "lat": y}`.

---

## 4. Update operators

Used in `patch`. Field names are paths; intermediate maps are created.

| Operator | Effect |
|----------|--------|
| `$set: {path: value}` | Set. If the value is an expression document (`{"$add": [...]}`) it is evaluated against the document before the update. |
| `$setOnInsert: {...}` | Applied only when an upsert creates the document. |
| `$unset: {path: ""}` | Remove. |
| `$inc`, `$mul` | Add to or multiply a number (missing counts as 0). |
| `$min`, `$max` | Replace if the new value is lower / higher. |
| `$rename: {old: "new"}` | Move a field. |
| `$currentDate: {path: true}` | Set to the current timestamp. |
| `$push: {path: v}` or `{path: {"$each": [...], "$position": i, "$slice": n, "$sort": spec}}` | Append; negative `$slice` keeps the tail. |
| `$addToSet` | Like `$push` but skips values already present. |
| `$pop: {path: 1 \| -1}` | Remove last / first element. |
| `$pull: {path: value \| condition}` | Remove matching elements; a condition may be a filter on element documents or an operator document on the element itself. |
| `$pullAll: {path: [...]}` | Remove every listed value. |
| `$bit` | **not implemented** (returns `unsupported`). |

`_id` cannot be modified. A `patch` without operators replaces the whole
document (keeping `_id`).

On mergeable collections these operators are translated to CRDT operations:
`$inc` → counter, `$addToSet` / `$pull value` / `$pullAll` → set add/remove,
`$unset` → unset, everything else → last-writer-wins set of the resulting
value.

---

## 5. Projections and sorting

Projection (`project`):

- Inclusion `{"name": 1, "addr.city": 1}` keeps `_id` unless `"_id": 0`.
- Exclusion `{"secret": 0}` keeps everything else.
- Computed fields `{"total": {"$multiply": ["$price", "$qty"]}}` use
  expressions; `{"score": {"$meta": "textScore"}}` copies `_score`.
- Inclusion and exclusion cannot be mixed (except `_id`).

Sort (`sort`): `{"age": -1, "name": 1}`; `1`/`-1`, `"asc"`/`"desc"`;
`{"$score": -1}` or `{"score": {"$meta": "textScore"}}` sorts by text score.
Values of different types order as `null < bool < numbers < text < bytes <
timestamp < duration < uuid < ref < array < map < vector < geo < blob`.

---

## 6. Expressions

Expressions appear in `$expr`, `$project`, `$addFields`, `$group`
accumulators, `$set` with an expression document, and most pipeline
arguments.

- `"$path"` reads a field; through arrays it maps over elements
  (`"$items.sku"` gives an array).
- `"$$ROOT"` / `"$$CURRENT"` is the document, `"$$NOW"` the current time,
  `"$$name"` a variable from `let`, `$filter`/`$map` (`$$this`), or
  `$reduce` (`$$value`, `$$this`). `"$$var.path"` reads inside a variable.
- `{"$literal": v}` is a literal; any other single-`$`-key document is an
  operator; other documents and arrays are evaluated element-wise.

| Group | Operators |
|-------|-----------|
| Arithmetic | `$add` (numbers, or timestamp + duration / milliseconds), `$subtract` (timestamps give a duration), `$multiply`, `$divide`, `$mod`, `$abs`, `$floor`, `$ceil`, `$round [x, places]`, `$trunc`, `$sqrt`, `$pow`, `$exp`, `$ln`, `$log10`, `$max`, `$min`, `$sum`, `$avg` |
| Comparison | `$eq`, `$ne`, `$gt`, `$gte`, `$lt`, `$lte`, `$cmp` |
| Boolean | `$and`, `$or`, `$not`, `$cond` (`[if, then, else]` or `{if, then, else}`), `$ifNull [a, b, ...]`, `$switch {branches: [{case, then}], default}` |
| Text | `$concat`, `$toLower`, `$toUpper`, `$trim`, `$strLenCP`, `$substr`/`$substrCP [s, start, len]`, `$split [s, sep]`, `$indexOfCP [s, sub]`, `$regexMatch {input, regex, options}` |
| Conversion | `$toString`, `$toInt`, `$toDouble`, `$toBool`, `$toDate`, `$type`, `$isArray`, `$isNumber` |
| Arrays | `$size`, `$arrayElemAt [a, i]`, `$first`, `$last`, `$in [v, array]`, `$concatArrays`, `$setUnion`, `$setIntersection`, `$setDifference`, `$slice`, `$reverseArray`, `$filter {input, as, cond}`, `$map {input, as, in}`, `$reduce {input, initialValue, in}`, `$range [start, end, step]`, `$zip {inputs}` |
| Objects | `$objectToArray`, `$arrayToObject`, `$mergeObjects`, `$getField {input, field}` |
| Dates | `$year`, `$month`, `$dayOfMonth`, `$hour`, `$minute`, `$second`, `$millisecond`, `$dayOfWeek` (1 = Sunday), `$dateTrunc {date, unit, binSize}`, `$dateAdd` / `$dateSubtract {startDate, unit, amount}`, `$dateDiff {startDate, endDate, unit}`, `$dateToString {date}` (RFC 3339). Units: `millisecond second minute hour day week month quarter year` or a duration string. |
| Vectors | `$vectorDistance [a, b, metric]` (`l2` default, `cosine`, `dot`), `$cosineSimilarity [a, b]`, `$dotProduct [a, b]` |
| Other | `$rand` |

---

## 7. Pipelines

`{"aggregate": coll, "pipeline": [stage, ...]}`. Each stage is a
single-key document. When the pipeline opens on a collection, a leading
`$match` uses the planner and indexes, and `$search` / `$knn` / `$geoNear`
use the search, vector and geo paths directly; everything else runs on the
materialised document set.

| Stage | Arguments |
|-------|-----------|
| `$match` | filter (section 3) |
| `$project` | projection (section 5) |
| `$addFields` / `$set` | `{field: expression}` |
| `$unset` | `"path"` or `["path", ...]` |
| `$replaceRoot {newRoot: expr}` / `$replaceWith expr` | the expression must yield a document |
| `$unwind` | `"$path"` or `{path, preserveNullAndEmptyArrays, includeArrayIndex}` |
| `$group` | `{_id: expr \| null, field: {accumulator}}` |
| `$sort` | sort spec |
| `$limit`, `$skip` | integer |
| `$sample` | `{size: n}` |
| `$count` | `"fieldName"` |
| `$documents` | `[doc, ...]` starts a pipeline from literals (use `aggregate: null`) |
| `$lookup` | `{from, localField, foreignField, as}` (batched `$in` lookups, index-aware) or `{from, let, pipeline, as}`; both may be combined |
| `$traverse` | `{from: expr (default "$_id"), via: refPath \| "*", direction: "out" \| "in" \| "both", depth: [min, max] (default [1,1], max 64), filter, as (default "traversed"), unique: "node" \| "path", includeStart, collection}`. `out` follows `ref` values at `via`; `in` uses the automatic reverse-adjacency index. Each result carries `_depth` and `_collection`. `collection` is needed only when the input is not a collection. |
| `$graphLookup` | `{from, startWith, connectFromField, connectToField, as, maxDepth, depthField, restrictSearchWithMatch}` |
| `$search` | `{text: {path \| [paths], query, weight}, vector: {path, query, k, weight, metric}, geo: {path, near, decay: "10km", weight}, recency: {path, halfLife: "30d", weight}, filter, fusion: "rrf" \| "sum", limit (default 50)}`. Each retriever ranks candidates; `rrf` sums `weight / (60 + rank)`, `sum` adds weighted normalised scores. Adds `_score`. At least one retriever is required. |
| `$knn` / `$vectorSearch` | `{path, query \| queryVector, k \| limit (default 10), filter, as (default "_distance"), metric}`; uses the HNSW index when one exists on `path`, otherwise scans |
| `$geoNear` | `{near, distanceField (default "_distance"), maxDistance, minDistance, key, query, limit}`; distances in metres, strings like `"10km"` accepted |
| `$window` | exactly one of `{$timeBucket: {path, size: "1h", partitionBy, output: {field: accumulator}, fill}}` (emits `bucket`, `partition`; `output` accepts every group accumulator plus `{$rate: expr}` = (last − first) / bucket seconds; `fill: "locf" \| "linear" \| "zero" \| "null"` emits the missing buckets between the first and last of each partition with `filled: true`), `{$locf: {path, partitionBy, sortBy}}` (fill nulls forward), `{$rank: {sortBy, partitionBy, as}}`, `{$cumulativeSum: {path, partitionBy, sortBy, as}}` |
| `$downsample` | `{path, size: "10m", of: expr (default "$value"), keep: ["avg","min","max","first","last","count","sum"] (default avg, min, max, count), partitionBy, fill}`: one document per (partition, bucket) with the kept statistics of `of`; a shorthand over `$timeBucket` |
| `$bucket` | `{groupBy, boundaries, default, output}` |
| `$sortByCount` | expression |
| `$facet` | `{name: [stages], ...}` |
| `$validate` | `{schema: {...}}` or a schema; adds `_valid` and `_errors` to each document |
| `$graphStats` | `{via, as (default "_degree")}`: count of refs at `via` |
| `$out` | `"coll"` or `{coll \| into}`: replaces the collection's contents, inside the transaction |
| `$merge` | `"coll"` or `{into, on (default "_id"), whenMatched: "replace" \| "merge" \| "keepExisting" \| "fail", whenNotMatched: "insert" \| "discard" \| "fail"}` |
| `$fn` | `"name"` or `{name, input: expr (default `$$ROOT`), as: field}`: calls a registered WASM function (section 13) once per document with the evaluated input as JSON. With `as`, the output is stored at that path; without it the output document replaces the document and a `null` output drops it. |

Accumulators (in `$group`, `$bucket`, `$timeBucket` output): `$sum`,
`$avg`, `$min`, `$max`, `$first`, `$last`, `$push`, `$addToSet`, `$count`
(`{}`), `$distinct` (exact distinct count), `$stdDevPop`, `$stdDevSamp`,
`$median`, `$percentile {input, p: [0.5, 0.95]}`, `$mergeObjects`.

Example (hybrid retrieval, graph reach, time series in one pipeline):

```json
{"aggregate": "products", "let": {"q": "trail running shoe", "qvec": {"$vector": [0.1, 0.9, 0.2]}}, "pipeline": [
  {"$search": {"text": {"path": ["title", "description"], "query": "$$q"},
               "vector": {"path": "embedding", "query": "$$qvec", "k": 200, "weight": 1.5},
               "geo": {"path": "warehouse", "near": [77.59, 12.97], "decay": "10km"},
               "filter": {"stock.qty": {"$gt": 0}}, "fusion": "rrf", "limit": 50}},
  {"$traverse": {"from": "$supplier", "via": "partners", "depth": [0, 2], "as": "reach"}},
  {"$lookup": {"from": "price_history", "localField": "_id", "foreignField": "product",
               "pipeline": [{"$window": {"$timeBucket": {"path": "ts", "size": "1h", "output": {"avgPrice": {"$avg": "$price"}}}}}],
               "as": "prices"}},
  {"$project": {"title": 1, "_score": 1, "prices": 1}}
]}
```

---

## 8. Collections and indexes

### 8.1 Collection options

`{"createCollection": name, "options": {...}}`:

| Option | Values | Default |
|--------|--------|---------|
| `key` | `"id"` (documents keyed by `_id`) or `"bytes"` (key-value mode) | `"id"` |
| `validation` (alias `schema`) | JSON Schema subset enforced on every write: `type`, `properties`, `required`, `additionalProperties`, `items`, `minItems`, `maxItems`, `uniqueItems`, `enum`, `const`, `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, `minLength`, `maxLength`, `pattern`, `minProperties`, `anyOf`, `allOf`, `oneOf`, `not`, `nullable`; type names include mmdb types (`timestamp`, `vector`, ...) | none |
| `history` | duration string (`"7d"`, `"1h"`), a `$duration`, or `0` to keep only the latest version | `"7d"` |
| `ttl` | `{"path": "createdAt", "after": "30d"}`: documents expire `after` the timestamp at `path`; removed by maintenance | none |
| `mergeable` | `true` makes documents CRDTs that take part in sync (section 12) | `false` |
| `timeseries` | `{"timeField": "ts", "metaField": "tags", "granularity": "seconds" \| "minutes" \| "hours", "retention": "30d"}` makes a time-series collection (section 8.3) | none |
| `embed` | `{"paths": ["title", "body"], "into": "embedding", "provider": "default"}`: the embedding runner keeps a vector of the text at `paths` in `into`, and a cosine HNSW index on `into` is created with the collection (section 17) | none |

### 8.3 Time-series collections

A collection created with `timeseries` stores points ordered by time:

- Every document must carry a `timestamp` at `timeField`; inserts without it fail with `validation`.
- A document without `_id` gets `_id = [<timestamp>, <uuid7>]`. Because keys are memcomparable, the collection is physically ordered by time.
- The planner turns any range or equality on `timeField` into an `_id` range (`explain` shows `_id range (timeseries ts)`), so time-window queries read only the window.
- `retention` deletes documents whose time is older than the window during `maintenance` (reported as `retentionDeleted`).
- `metaField` names the series tags; `timeseries stats` counts distinct series by it and `$downsample` can partition by it.
- `{"timeseries": "stats", "collection": c}` returns `{collection, timeField, granularity, documents, approxBytes, from, to, buckets, series?, retention}` where `buckets` is the number of `granularity`-sized buckets that hold data.
- A collection cannot be both `mergeable` and `timeseries`.

### 8.2 Index kinds

`{"createIndex": coll, "index": {...}}`. `name` is optional (generated as
`idx_<paths>`, `text_<paths>`, `vec_<path>`, `geo_<path>`). Creating an
identical index is idempotent. Indexes are backfilled immediately and
maintained in the writing transaction.

| Kind | Definition | Used by |
|------|------------|---------|
| path | `{"kind": "path", "paths": ["age"] \| "path": "age", "unique": bool, "sparse": bool}`; Mongo form `{"keys": {"a": 1, "b": -1}, "unique": true}` also accepted | equality, `$in`, ranges on leading paths; `unique` rejects duplicates (`duplicate`, 409); arrays index each element |
| text | `{"kind": "text", "paths": ["title", "body"]}` or `{"keys": {"body": "text"}}` | `$text` with BM25 ranking, `$search.text` |
| vector | `{"kind": "vector", "path": "emb", "metric": "cosine" \| "l2" \| "dot", "dims": n}` | `$knn`, `$search.vector`; in-memory HNSW (M=16, efConstruction=200), rebuilt lazily on first use after a restart; `dims` is validated on write when set |
| geo | `{"kind": "geo", "path": "loc"}` or `{"keys": {"loc": "2dsphere"}}` | `$near`/`$nearSphere`, `$geoWithin`, `$geoIntersects` on that path. Geohash cells: points at precision 7 (about 150 m), polygons and lines covered at the finest precision that fits in 64 cells. A query covers its circle or bounding box with cells and prefix-scans them; without `maxDistance`, `$near` widens rings of neighbour cells until enough candidates are found. Candidates are re-checked exactly and `$near` results come back nearest first. `explain` reports `geo index <name>`. |

Reverse adjacency for `ref` values is maintained automatically; no index
definition is needed for `$traverse`.

---

## 9. Errors

Errors are `{"error": {"code", "message", "status", ...}}`. The HTTP
status matches `status`.

| code | status | meaning |
|------|--------|---------|
| `bad_request` | 400 | malformed request |
| `validation` | 400 | document fails the collection schema or an index constraint on vector dims |
| `type` | 400 | bad extended JSON or path |
| `not_found`, `no_collection`, `no_index`, `blob_not_found` | 404 | with `name` for collections and indexes |
| `duplicate` | 409 | unique index violation; includes `index` and `value` |
| `conflict` | 409 | write-write or serializable conflict after retries |
| `collection_exists` | 409 | |
| `snapshot_too_old` | 410 | `asOf` is outside the history window |
| `unsupported` | 501 | not implemented (`$bit`, unknown operators) |
| `read_only` | 503 | the node is a Raft follower (or was set read-only); the HTTP body carries `"leader": "<id>@<host:port>"` and the response has an `X-Mmdb-Leader` header |
| `forbidden` | 403 | the bearer token's roles do not allow this op on this collection (section 10.1) |
| `kernel`, `error` | 500 | storage or internal failure |

---

## 10. HTTP API

Start a server with `mmdb serve ./store --listen 127.0.0.1:7777 [--token T] [--auth-file auth.json] [--no-ui]`.
The server also ships the web client: open `http://127.0.0.1:7777/ui/` in a
browser (`/` redirects there). The UI files are embedded in the binary from
the repository's `web/` folder and are served without authentication; every
API call the UI makes carries the bearer token you enter in it, so access
control is unchanged. `--no-ui` (or `ServerOptions { ui: Some(false) }`)
turns the UI routes off.
All bodies are JSON (extended JSON values); a `Content-Type` header is not
required, so `curl -d '{...}'` works as is. Responses are the result values
of section 2. Request bodies are limited to 64 MiB. CORS is permissive
(any origin, preflight answered). When a token or an auth file is
configured, every route except `GET /healthz` and the `/ui/` files requires
`Authorization: Bearer <token>` and answers 401 otherwise. Set `MMDB_LOG=1`
to log one line per request (`METHOD path status ms`). A sharding router
(section 16) exposes the same entry points over several servers.

| Method and path | Body / query | Does |
|-----------------|--------------|------|
| `GET /healthz` | | `{"ok": true, "version"}` |
| `GET /` | | 302 redirect to `/ui/` (when the UI is on) |
| `GET /ui/`, `GET /ui/index.html` | | the web client (`text/html`, `Cache-Control: no-cache`, a strict `Content-Security-Policy`); any other `/ui/<page>` path returns the same page for hash routing |
| `GET /ui/styles.css`, `GET /ui/app.js`, `GET /ui/vendor/{file}` | | the UI's stylesheet and scripts (`mmdb-client.js`, `index.js`, `query.js` compiled from `clients/js`) |
| `GET /v1/stats` | | `{"stats": true}` |
| `GET /metrics` | | OpenMetrics text: every numeric field of `stats` as a gauge, `mmdb_http_requests_total{route,status}`, `mmdb_http_request_duration_seconds` histogram, uptime |
| `POST /v1/db` | any request document | the universal entry point |
| `GET /v1/collections` | | `listCollections` |
| `POST /v1/collections/{coll}/docs` | a document or an array of documents | `insert` |
| `GET /v1/collections/{coll}/docs` | `?filter=<json>&sort=<json>&project=<json>&limit=&skip=&asOf=` | `find` |
| `GET /v1/collections/{coll}/docs/{id}` | `?asOf=` | `findOne` by `_id` |
| `PUT /v1/collections/{coll}/docs/{id}` | document | `replace` |
| `PATCH /v1/collections/{coll}/docs/{id}` | update operators, `?upsert=true` | `updateOne` with `returnDocs` |
| `DELETE /v1/collections/{coll}/docs/{id}` | | `deleteOne` |
| `GET /v1/kv/{coll}` | `?from=&to=&limit=&reverse=` | `scan` |
| `GET /v1/kv/{coll}/{key}` | | `get` |
| `PUT /v1/kv/{coll}/{key}` | any JSON value, `?ttl=30m` | `put` |
| `DELETE /v1/kv/{coll}/{key}` | | `del` |
| `POST /v1/blobs` | raw bytes | stores a blob; returns `{"$blob": {"hash", "len"}}` |
| `GET /v1/blobs/{hash}` | | streams the bytes (`application/octet-stream`, `Content-Length` set) |
| `GET /v1/changes` | `?since=<hlc or RFC 3339>&collection=&limit=` | Server-Sent Events, `event: change`, `id: <ts>`; without `since` streams only new changes |
| `POST /v1/live/{name}` | request document, or `{"request": {...}, "persist": bool}` | SSE: one `event: snapshot` (`{"name", "docs"}`) then `event: delta` items as they happen; registers the live pipeline if the name is unknown |
| `GET /v1/sync/clock` | | `{"clock"}` |
| `POST /v1/sync/pull` | `{"since": clock, "collections"?, "filter"?, "limit"?}` | `{"ops", "clock"}` |
| `POST /v1/sync/push` | `{"ops": [...]}` | `{"applied", "clock"}` |

Document ids in paths are parsed as JSON when they are integers, objects,
arrays or booleans, and taken as text otherwise. Maintenance (TTL sweep,
log trimming, unreferenced blob removal) runs every 60 seconds inside the
server. With `--triggers` (default on) a background thread follows the
change log and fires WASM triggers (section 13).

### 10.1 Access control

`--token T` is a single shared secret. `--auth-file auth.json` enables
role-based access control:

```json
{
  "tokens": { "<token>": { "roles": ["admin"] }, "<token2>": { "roles": ["tenant-a"] } },
  "roles": {
    "admin":    [ { "collections": "*", "ops": "*" } ],
    "reader":   [ { "collections": ["users", "orders"], "ops": ["read"] } ],
    "operator": [ { "collections": "*", "ops": ["maintenance", "verify", "read"] } ],
    "tenant-a": [ { "collections": ["orders"], "ops": ["read", "write"], "filter": { "tenant": "a" } } ]
  }
}
```

- `ops` holds request op names, the aliases `read` (find, findOne, count,
  aggregate, get, scan, shapes, history, diff, changes, live, explain,
  listIndexes, listCollections, stats, ping) and `write` (insert, update,
  updateOne, replace, delete, deleteOne, put, del), or `*`.
- Administrative ops (`createCollection`, `dropCollection`, `createIndex`,
  `dropIndex`, `live` create/drop, `sync` push, `maintenance`, `verify`,
  functions and triggers) need the `admin` role or an explicit grant naming
  the op; ops without a collection need a `collections: "*"` rule.
- A rule with `filter` is a document-level policy: the filter is merged
  with `$and` into find/findOne/count/update/delete filters and into the
  leading `$match` of `aggregate` (prepended when absent). Several
  filtered rules OR together; an unfiltered matching rule lifts the
  restriction. Under a policy, `insert`, `replace`, key-value ops,
  `changes` and `$lookup` from that collection are denied.
- Pipelines are checked for `$lookup.from` and `$graphLookup.from`
  (need `aggregate`) and `$out` / `$merge.into` (need `insert` and
  `delete` on the target). `$traverse` targets are known only at run time
  and are authorised against the base collection.
- `transaction` arrays are checked item by item; `live` create checks the
  inner request. Denials answer 403 `forbidden`.

```sh
# insert and query
curl -s -XPOST localhost:7777/v1/db -H 'content-type: application/json' \
  -d '{"insert":"users","docs":[{"_id":"u1","name":"Ada","age":36},{"_id":"u2","name":"Grace","age":45}]}'
curl -s 'localhost:7777/v1/collections/users/docs?filter=%7B%22age%22%3A%7B%22%24gt%22%3A40%7D%7D'
curl -s -XPATCH localhost:7777/v1/collections/users/docs/u1 -H 'content-type: application/json' -d '{"$inc":{"age":1}}'

# key-value with expiry
curl -s -XPUT 'localhost:7777/v1/kv/sessions/abc?ttl=30m' -H 'content-type: application/json' -d '{"uid":"u1"}'
curl -s localhost:7777/v1/kv/sessions/abc

# blobs
HASH=$(curl -s -XPOST localhost:7777/v1/blobs --data-binary @photo.jpg | python3 -c 'import sys,json;print(json.load(sys.stdin)["$blob"]["hash"])')
curl -s -o photo-copy.jpg localhost:7777/v1/blobs/$HASH

# change stream from the beginning of the retained log
curl -N 'localhost:7777/v1/changes?since=0&collection=users'

# live pipeline
curl -N -XPOST localhost:7777/v1/live/adults -H 'content-type: application/json' \
  -d '{"find":"users","filter":{"age":{"$gte":18}}}'

# sync
curl -s localhost:7777/v1/sync/clock
curl -s -XPOST localhost:7777/v1/sync/pull -H 'content-type: application/json' -d '{"since":{},"collections":["todos"]}'

# with a token
curl -s -H 'Authorization: Bearer secret' localhost:7777/v1/stats

# metrics (Prometheus / OpenMetrics)
curl -s localhost:7777/metrics

# a follower in a Raft cluster refuses writes and names the leader
curl -si -XPOST localhost:7782/v1/db -d '{"insert":"x","docs":[{}]}' | grep -i 'x-mmdb-leader\|"leader"'
```

---

### 10.2 Authentication: users, sessions and login

Users live in the reserved collection `_system.users` with PBKDF2-HMAC-SHA256
password hashes (100 000 iterations, 32-byte salt). Logging in returns a
session token (`mms_` + 43 characters) used as a bearer token; sessions
expire after 24 h idle or 7 days, and live only in the server process.

| Route | Auth | Body | Response |
|-------|------|------|----------|
| `GET /v1/auth/status` | public | | `{setupRequired, authRequired, user: {name, roles} \| null, version}` |
| `POST /v1/auth/setup` | public, only while no user exists | `{user, password}` | `{token, user, expires}`; creates the first `admin` |
| `POST /v1/auth/login` | public | `{user, password}` | `{token, user: {name, roles}, expires}`; 401 `invalid_credentials` otherwise |
| `POST /v1/auth/logout` | bearer | | `{ok: true}`; the session is revoked |
| `GET /v1/auth/me` | bearer | | `{user: {name, roles}}` (`anonymous: true` for shared-token or development-mode callers) |
| `GET /v1/auth/users` | admin | | `{users: [{name, roles, createdAt}]}` |
| `POST /v1/auth/users` | admin | `{user, password, roles}` (roles default `["reader"]`) | `{user}` |
| `PUT /v1/auth/users/{name}` | admin, or the user themself for `password` only | `{password?, roles?}` | `{user}`; a role change logs that user out everywhere |
| `DELETE /v1/auth/users/{name}` | admin | | `{ok: true}`; the last admin cannot be deleted |

Roles: with no `--auth-file`, the built-in roles are `admin` (everything,
including the `_system` database), `writer` (`read` + `write` on every
collection) and `reader` (`read` on every collection). With an auth file,
its roles apply and the built-ins are added when the file does not define
them. Only `admin` may read or write collections in `_system`, through
`/v1/db` or the REST routes; everyone else gets 403.

When auth is required: as soon as `--token` is set, the auth file has
tokens, or at least one user exists. Before that the server runs in
development mode: requests without a token act as an anonymous
administrator and the console shows the first-run setup screen. Shared
`--token` callers and auth-file tokens keep working alongside sessions.

`curl` example:

```sh
curl -XPOST localhost:7777/v1/auth/setup -d '{"user":"root","password":"s3cret"}'   # once
TOKEN=$(curl -s -XPOST localhost:7777/v1/auth/login -d '{"user":"root","password":"s3cret"}' | jq -r .token)
curl -XPOST localhost:7777/v1/db -H "authorization: Bearer $TOKEN" -d '{"listCollections":true}'
curl -XPOST localhost:7777/v1/auth/users -H "authorization: Bearer $TOKEN" -d '{"user":"bob","password":"pw","roles":["reader"]}'
```

## 11. Command line

`mmdb [--memtable-mb 64] [--cache-mb 128] <command>`

| Command | Description |
|---------|-------------|
| `serve <store> [--listen 127.0.0.1:7777] [--token T] [--auth-file f] [--no-ui] [--mongo-listen host:port] [--mongo-users name:pass,...] [--triggers] [--raft-id n --raft-listen host:port --raft-peers id=host:port,...]` | Serve a store over HTTP (section 10) with the embedded web UI at `/ui/` (`--no-ui` disables it), optionally also over the MongoDB wire protocol (section 15) with SCRAM-SHA-256 users, with RBAC, WASM triggers (on by default) and Raft replication (section 14). |
| `router --shards url,url,... [--listen 127.0.0.1:7700] [--token T]` | Stateless sharding router over several servers (section 16). `--token` is required from clients and forwarded to the shards. |
| `shell <store \| http(s)://url> [--token T]` | Interactive JSON shell: each line is a request document; results print as pretty extended JSON. `.help`, `.quit`. |
| `exec <store \| url> '<json>' [--token T]` | Run one request document and print the result. |
| `verify <store>` | Check every segment and blob checksum. |
| `stats <store>` | Print `{"stats": true}`. |
| `backup <store> <dest>` | Consistent copy: segments and blobs hard-linked (or copied), manifest and WAL copied. |
| `restore <backup> <dest> [--until <rfc3339>]` | Build a new store at `dest` from a backup (or a closed store). With `--until`, only state committed at or before that instant is restored: the result is a clean single-version store at that time (history before it is not carried over). |
| `export <store> <collection> [--out file]` | JSON Lines, paged by `_id`. |
| `import <store> <collection> <file>` | JSON Lines or a JSON array, in batches of 1000. |
| `sync <store> --remote <url> [--collections a,b] [--loop <secs>] [--token T] [--batch 500]` | Two-way sync of mergeable collections with a server over `/v1/sync/*`; `--loop` repeats. |
| `maintenance <store>` | Run the TTL sweep and log trimming now. |

A store directory is opened exclusively; a second process gets
"store is locked by another process".

---

## 12. JavaScript client and offline sync

Usage of `@mmdb/client` (the `Mmdb` REST client and the `OfflineStore`) is
documented in [clients/js/README.md](../clients/js/README.md). It has no
runtime dependencies and runs anywhere `fetch` exists. Updates sent by the
client use the `patch` field described in section 2.1.

### 12.0 Local queries in the offline store

`OfflineCollection` answers queries from the device's own copy with the
same language as the server (`clients/js/src/query.ts`):

- `find(filter, {sort, skip, limit, projection})`, `findOne`, `count`:
  every filter operator of section 3 except `$jsonSchema`; `$text` matches
  with the same tokenizer and stemmer as the server; `$expr` evaluates the
  expression subset below.
- `aggregate(pipeline, vars?)`: `$match`, `$project`, `$addFields`/`$set`,
  `$unset`, `$replaceRoot`/`$replaceWith`, `$unwind`, `$group` (`$sum`,
  `$avg`, `$min`, `$max`, `$first`, `$last`, `$push`, `$addToSet`, `$count`,
  `$distinct`, `$stdDevPop`, `$mergeObjects`), `$sort`, `$limit`, `$skip`,
  `$count`, `$sample`, `$documents`, `$sortByCount`, `$facet`, `$bucket`,
  `$knn`/`$vectorSearch` (brute force over local vectors, `metric`
  cosine|l2|dot), `$window` with `$timeBucket` (`partitionBy`, `output`).
- Expressions: arithmetic, comparison, boolean, `$cond`/`$ifNull`/`$switch`,
  string, array (`$filter`, `$map`, `$reduce`, `$slice`, set operators),
  object, date (`$year`..`$second`, `$dateTrunc`, `$dateDiff`, `$toDate`),
  `$cosineSimilarity`, `$vectorDistance`.
- Stages that need a base collection or the server throw a clear error:
  `$lookup`, `$graphLookup`, `$traverse`, `$search`, `$out`, `$merge`, `$fn`,
  other `$window` forms. Run those with `Mmdb.collection(...).aggregate`.

`npm test` runs the local engine test; `npm run test:e2e` runs the offline
sync test against a server at `MMDB_URL` (default `http://127.0.0.1:7782`).

### 12.1 Operation wire format

Sync exchanges operations, each a JSON document:

```json
{"hlc": 7364349513064484864, "actor": "e44aba6f84e54d78ba97ea0820b8883f", "seq": 1,
 "coll": "todos", "id": "t1", "op": "set", "path": "title", "value": "Buy oat milk"}
```

| Field | Meaning |
|-------|---------|
| `hlc` | Hybrid logical clock timestamp of the commit: 52 bits of wall-clock microseconds, 12 bits of counter. Integers above 2^53 may be sent as decimal strings; the server accepts both and emits integers. |
| `actor` | 16-byte replica id, hex. Every store and every `OfflineStore` has its own. |
| `seq` | Order within one commit (all ops of a commit share an `hlc`). |
| `coll`, `id` | Target document. |
| `op` | `set` (`path`, `value`), `unset` (`path`), `inc` (`path`, numeric `value`), `add` / `rem` (`path`, element `value`), `insert` (`value` is the document), `delete`. |

Merge rules, identical in `crates/mmdb-core/src/crdt.rs` and the client:

| Operation | Rule |
|-----------|------|
| `set`, `unset`, `insert` | Last writer wins per path, ordered by (`hlc`, `actor`). A newer write to a parent path overrides older child writes. |
| `inc` | PN-counter: contributions are summed per actor on top of a base; a `set` newer than every `inc` resets the counter, an older one only redefines the base. |
| `add`, `rem` | Add-wins set keyed by element value: an element is present when its latest `add` is newer than its latest `rem`. A `set` of the array redefines membership at its time. |
| `delete` | Tombstone; a write with a newer stamp resurrects the document (fields older than the delete are dropped). |

### 12.2 Protocol

Each replica keeps a vector clock: `{actorHex: highest hlc applied from
that actor}`. A sync round is:

1. `GET /v1/sync/clock` to learn what the peer has; push our ops that are
   newer than the peer's clock entry for each actor (`POST /v1/sync/push`),
   in batches, until none remain.
2. `POST /v1/sync/pull` with our clock, applying returned ops and advancing
   our clock, repeating until a page comes back empty.

Properties:

- **Idempotent.** An op whose `hlc` is at or below the receiver's clock entry
  for its actor is ignored; applying the same batch twice changes nothing.
  Ops of one commit share an `hlc`, so receivers judge a whole batch against
  the clock as it was before the batch.
- **Resumable.** Pulls continue from the clock; the client's outbox is
  cleared only after the server acknowledges a push.
- **Relayed.** A server forwards ops it received from one replica to
  others, under the original actor and stamp, so any topology converges.
- **Scoped.** `collections` limits a pull to named collections; `filter`
  (a section 3 filter evaluated against the current state of the op's
  target document) lets a device sync only its slice.
- Mergeable writes never conflict on the server: concurrent transactions on
  the same document both commit and merge.
- Operation logs are retained for 30 days by default (`oplogTrimmed` in
  maintenance); a replica offline longer than that must re-pull from an
  empty clock.

Server-to-server sync uses the same routes through `mmdb sync`; two engines
in one process can sync directly with `mmdb_core::sync::sync_with` and a
`LocalPeer`.


---

## 13. WASM functions and triggers

Functions are WebAssembly modules run by the `wasmi` interpreter inside
the engine. Each call gets a fresh instance, a fuel budget (default
50,000,000 units; `fuel` on `createFunction`) and a linear-memory limit
(default 64 MiB; `memoryBytes`). Running out of fuel or memory fails that
call only. Compiled modules are cached by content hash; the bytes live in
the blob store.

ABI (any language that targets `wasm32`):

| Export | Signature | Meaning |
|--------|-----------|---------|
| `memory` | linear memory | shared with the host |
| `alloc` | `(len: i32) -> i32` | return a pointer to `len` writable bytes |
| `run` | `(ptr: i32, len: i32) -> i64` | input is UTF-8 extended JSON at `ptr..ptr+len`; return `(out_ptr << 32) \| out_len` pointing at UTF-8 JSON output. An empty output means `null`. |

No imports are provided: functions are pure transforms of their input.

Where functions run:

- `{"callFunction": name, "input": v}` → `{"output": v'}`.
- `{"$fn": {"name", "input", "as"}}` pipeline stage, once per document
  (section 7).
- Webhook triggers: `{"createTrigger": name, "collection": coll, "webhook": "https://host/hook", "on": ["insert"]}` POSTs each change as JSON (`{trigger, collection, id, op, doc, ts}`), 5 s timeout, one retry; failures are logged and never block writes. A trigger has a `function` or a `webhook`.
- Triggers: `createTrigger` binds a function to a collection and
  operations. The server's trigger runner (`serve --triggers`, default on)
  follows the change log and calls the function with
  `{"trigger", "collection", "id", "op", "doc"?}`. If the output is a
  document with a `"requests"` array, each element is executed as a
  request document. `{"runTriggers": true, "since": ts}` runs them on
  demand. Trigger-caused writes are themselves changes: a function must
  not write back to its own trigger collection without a stopping
  condition.

`mmdb_core::wasm::echo_module()` returns a hand-assembled module that
echoes its input; the test suite and `scripts/e2e.sh` use it.

---

## 14. Replication (Raft)

`mmdb serve <store> --raft-id 1 --raft-listen 127.0.0.1:7791 --raft-peers 2=host2:7792,3=host3:7793`
on each node (ids 1..n, each listing the others) forms a cluster. The
leader runs every commit through a hook that appends the batch to its Raft
log (`<store>/raft/log.bin`, fsynced; `meta.json` holds term, vote,
snapshot index/term and applied index) and waits until a majority has it
(5 s timeout); then the local write happens. Followers apply committed
batches with the leader's timestamps, reload the catalog when it changes,
and stay read-only: a write on a follower answers 503 `read_only` with
`"leader": "<id>@<host:port>"` and an `X-Mmdb-Leader` header. Reads on
followers are served from the follower's own copy (eventually consistent).
Elections use randomised 150 to 300 ms timeouts with 50 ms heartbeats and
a pre-vote round, so a node that was partitioned or restarted cannot
depose a healthy leader by bumping terms. A single-node cluster commits
immediately.

Log compaction: every node drops the log prefix below
`min(applied index, match index of every live peer) - keep_tail`
(`keep_tail` 1000 by default; a peer silent for 5 s does not hold the floor
back), rewriting the log atomically. Snapshot catch-up: when a peer needs
entries that were compacted away, the leader streams it the whole key
space as visible at one timestamp in 4 MB chunks (InstallSnapshot); the
follower applies them through the normal replicated-write path without
reopening its store, reloads the catalog, and continues from the snapshot
index. Such a follower holds the current state but loses per-key history
older than the snapshot (time travel on it starts there). The applied
index is persisted (every 64 applies and on shutdown), so a restarted node
resumes instead of replaying its log.

`status` (through the handle, shown in the server log) reports `role`,
`term`, `leader`, `lastIndex`, `commitIndex`, `appliedIndex`,
`durableAppliedIndex`, `firstIndex`, `snapshotIndex`, `snapshotTerm`,
`matchIndex`, `pending`, `logBytes`, `keepTail`.

Limitations: static membership (no add or remove peer at run time), no
leader leases (follower reads are eventually consistent), snapshots are a
full state scan rather than incremental, and a restart may re-apply up to
64 already-applied entries (idempotent). Mergeable-collection peer sync
(section 12) is independent of Raft and works between any two stores or
clusters.

---

## 15. MongoDB wire protocol

`mmdb serve <store> --mongo-listen 127.0.0.1:27017 [--mongo-users app:secret,ro:pass]`
lets MongoDB drivers and tools connect (`mongosh mongodb://app:secret@127.0.0.1:27017`). The database name
is ignored (one namespace); the server reports itself as `7.0.0-mmdb` with
`maxWireVersion` 17. OP_MSG (sections kind 0 and 1) and the legacy
OP_QUERY handshake are supported.

| Area | Commands |
|------|----------|
| Handshake and session | `hello`/`isMaster` (reports `readOnly` on followers, `saslSupportedMechs` when asked), `ping`, `buildInfo`, `getParameter`, `whatsmyuri`, `connectionStatus` (reports the user), `endSessions`, `startSession`, `getLog`, `hostInfo`, `serverStatus`, `currentOp`, `listDatabases`, `dbStats`, `collStats`, `validate` |
| Authentication | SCRAM-SHA-256 (RFC 5802/7677) over `saslStart`/`saslContinue` when `--mongo-users` is set: PBKDF2-HMAC-SHA256 with 15000 iterations and a 16-byte salt per user, channel binding refused, failures answer code 18 `AuthenticationFailed`; until a connection authenticates every command except `hello`/`isMaster`, `ping`, `buildInfo`, `saslStart`, `saslContinue`, `getParameter`, `endSessions`, `logout`, `whatsmyuri` answers code 13 `Unauthorized`; `logout` clears the session. Without `--mongo-users` any `saslStart` succeeds (protect the port at the network level). Not implemented: SASLprep for non-ASCII passwords, SCRAM-SHA-1, `authenticate` (answers `BadValue`), roles beyond a single read-write report |
| Cursors | `find` honours `batchSize` (default 101) and `singleBatch`/negative `limit`; `aggregate` honours `cursor.batchSize`; remaining documents live in a per-connection cursor table (random non-zero id, 10-minute idle timeout, about 15 MB per batch); `getMore` returns `nextBatch` (default 1000 documents) and id 0 when exhausted, code 43 `CursorNotFound` for unknown ids; `killCursors` reports `cursorsKilled`/`cursorsNotFound`. The engine materialises the whole result; paging is over that result |
| CRUD | `insert` (per-document `writeErrors`, 11000 on duplicates), `find` (filter, projection, sort, limit, skip), `update` (`q`, `u`, `upsert`, `multi`; operator and replacement forms, and pipeline-form `u: [stages]` run through `$documents` plus the stages and written back with `replace`, upsert seeded from the filter's equality fields), `delete`, `count`, `aggregate`, `distinct`, `findAndModify` (document-form updates only), `explain` |
| DDL | `createIndexes` (`{a: 1}`, `unique`, `sparse`, `name`; `"text"` → text index, `"2dsphere"` → geo index), `listIndexes`, `dropIndexes`, `listCollections`, `create` (`validator.$jsonSchema` → validation; extra mmdb options under `mmdb: {...}`, e.g. `mergeable`), `drop`, `dropDatabase` |

Type mapping: double ↔ `float`; string ↔ `text`; ObjectId ↔ 24-hex `text`
(a top-level `_id` of 24 hex characters is sent back as ObjectId); binary
subtype 4 ↔ `uuid`, other subtypes ↔ `bytes`; UTC datetime ↔ `timestamp`;
regex ↔ `{$regex, $options}`; int32/int64 ↔ `int`; BSON timestamp → `int`.
mmdb-only types (`ref`, `vector`, `geo`, `blob`, `duration`) travel as
their extended-JSON tagged documents. decimal128 decodes to `float`
through an f64 (15 to 17 significant digits kept, the quantum lost; NaN and
infinities preserved) and is never encoded back; minKey and maxKey decode
to `{"$minKey": 1}` and `{"$maxKey": 1}` documents. Not supported:
JavaScript code and DBPointer (decode errors), sessions and transaction
semantics (`lsid`, `txnNumber` are ignored), pipeline-form `findAndModify`.

---

## 16. Sharding router

`mmdb router --shards http://s1:7777,http://s2:7777,http://s3:7777 --listen 127.0.0.1:7700 [--token T]`
starts a stateless router that speaks the HTTP API of section 10 over
several independent mmdb servers (each a single node or a Raft cluster
behind its leader address). It keeps no data of its own.

Placement: a document lives on shard `fnv1a64(memcomparable(_id)) mod N`.
`insert` assigns missing ids in the router (UUIDv7 text) so every document
has a home before it is sent; ids are returned in the original order.

| Request | Routing |
|---------|---------|
| `findOne`, `update`, `updateOne`, `delete`, `deleteOne`, `replace`, `get`, `put`, `del`, `history`, `diff`, and `find`/`count` whose filter pins `_id` (equality or `$in`, also inside `$and`) | sent only to the owning shard(s) |
| `find` without `_id` | scattered with `limit + skip` and no skip, merged, re-sorted in the router, then skip and limit applied |
| `count`, `update`, `delete` without `_id` | scattered; `count`, `matched`, `modified`, `deleted` summed (`updateOne`/`deleteOne` stop at the first shard that matches) |
| `scan` | scattered and merged in key order |
| `aggregate` | leading `$match` stages become one `find` on the shards (routed by `_id` when they pin it); the remaining stages run in the router on the merged documents (`$group`, `$sort`, `$project`, `$unwind`, `$facet`, ...), with `let` supported |
| `createCollection`, `dropCollection`, `createIndex`, `dropIndex` | fanned out to every shard; first result returned |
| `listCollections` | merged by name; `listIndexes` from shard 0; `stats`, `explain` return one entry per shard; `ping` answered locally |
| `transaction` | forwarded whole when every operation addresses documents by `_id` on one shard; otherwise 501 |
| `GET /v1/collections`, `GET`/`POST /v1/collections/{coll}/docs` | translated to `find`/`insert`; `/v1/collections/{coll}/docs/{id}` and `/v1/kv/{coll}/{key}` forwarded verbatim to the owner shard |
| `GET /healthz`, `GET /v1/router/topology` | router health and per-shard reachability |

Shard errors propagate with their status and body; an unreachable shard
answers 502. With `--token` the router requires that bearer token from
clients and forwards it to the shards.

Not available through the router in this version (501 with a message,
address a shard directly): cross-shard transactions, `changes`, `live`,
`sync`, blobs, `shapes`, functions and triggers, `maintenance`, `verify`,
upserts whose filter has no `_id`, and in-router pipeline stages that need
a base collection (`$lookup`, `$graphLookup`, `$traverse`, `$search`,
`$knn`, `$geoNear`, `$out`, `$merge`, `$fn`). Routing is by `_id` only
(no secondary-key placement) and fan-out is sequential.

## 17. AI: ask, embeddings, memory

The engine calls an **AI provider** (trait `mmdb_core::ai::AiProvider`, installed
with `Engine::set_ai`) for embeddings and natural-language questions. The
`mmdb-ai` crate supplies it; the server installs it at start-up (`serve --ai`,
on by default). `{"stats": true}` reports `ai: {askProvider, embedProvider,
dims, askAvailable, askProviders: [{id, kind, model, url, default}]}`.

### 17.1 Providers, credentials and environment

`ask` can run on several language-model providers at once. Two kinds exist:
`anthropic` (Claude through the official Anthropic SDK; the default when its
credentials exist) and `openai` (any OpenAI-compatible `/chat/completions`
API with function calling: DeepSeek, OpenAI, Groq, OpenRouter, Mistral,
Gemini's compatibility endpoint, Ollama, vLLM, LM Studio, ...). A request
chooses with `"provider": "<id>"` and may override `"model"`; without
`provider` the default one answers. Without any provider everything else
still works and `ask` returns `unsupported` with instructions.

Anthropic credentials: run
`ant auth login   # or set ANTHROPIC_API_KEY, ant CLI: https://platform.claude.com/docs/en/cli-sdks-libraries/cli/quickstart`
before starting the server.

Providers come from three sources, later ones overriding earlier ones by id:

1. Environment variables (table below): each known vendor key adds a provider
   with that vendor's id.
2. The config file `MMDB_AI_CONFIG` (default `$XDG_CONFIG_HOME/mmdb/ai.json`,
   mode 0600): `{"default": "deepseek", "providers": [{"id": "deepseek",
   "kind": "openai", "url": "https://api.deepseek.com/v1", "apiKey": "sk-..."
   or "env:DEEPSEEK_API_KEY", "model": "deepseek-chat"}, {"id": "anthropic",
   "kind": "anthropic", "model": "claude-opus-5-6"}]}`.
3. The admin endpoints below, which edit that file and apply it live.

| Variable | Meaning |
|---|---|
| `ANTHROPIC_API_KEY` | Anthropic key for provider `anthropic` (or sign in with `ant auth login`); `ANTHROPIC_MODEL` default `claude-opus-5-6` |
| `DEEPSEEK_API_KEY` | adds `deepseek` (`https://api.deepseek.com/v1`, `deepseek-chat`); `DEEPSEEK_MODEL`, `DEEPSEEK_BASE_URL` |
| `OPENAI_API_KEY` | adds `openai` (`gpt-4.1`); `OPENAI_MODEL`, `OPENAI_BASE_URL` |
| `GROQ_API_KEY` | adds `groq` (`llama-3.3-70b-versatile`) |
| `OPENROUTER_API_KEY` | adds `openrouter` (`deepseek/deepseek-chat`) |
| `MISTRAL_API_KEY` | adds `mistral` (`mistral-large-latest`) |
| `GEMINI_API_KEY` | adds `gemini` (Google's OpenAI-compatible endpoint, `gemini-2.5-flash`) |
| `OLLAMA_MODEL` | adds `ollama` at `OLLAMA_HOST` (default `http://127.0.0.1:11434`), no key |
| `MMDB_ASK_URL` | adds `custom`: any OpenAI-compatible base URL; `MMDB_ASK_API_KEY`, `MMDB_ASK_MODEL` |
| `MMDB_ASK_PROVIDER` | id of the default provider (else `anthropic` when available, else the first configured) |
| `MMDB_ASK_MODEL` | overrides the default provider's model |
| `MMDB_ASK_EFFORT` | Anthropic only: `low` \| `medium` (default) \| `high` \| `xhigh` \| `max` |
| `MMDB_ASK_STREAM` | Anthropic only: `0` disables streaming responses (default on) |

Admin HTTP endpoints (role `admin`; absent with `serve --no-ai`):

| Route | Body | Returns |
|---|---|---|
| `GET /v1/ai/providers` | | `{active: [{id, kind, model, url, default}], default, stored: [{id, kind, model, url, hasKey, default}], presets, configPath, anthropicSignedIn}` |
| `PUT /v1/ai/providers/:id` | `{kind, url?, apiKey?, model?, default?: bool, test?: bool}` | `{ok, id, summary, test?: {ok, model?, answer?, error?}}`; an update without `apiKey` keeps the stored key; `test` (default true) sends one tiny question |
| `DELETE /v1/ai/providers/:id` | | `{ok, removed, summary}` |
| `POST /v1/ai/providers/default` | `{id}` | `{ok, summary}` |
| `MMDB_EMBED_PROVIDER` | `local` \| `voyage` \| `openai`; default: `voyage` when `VOYAGE_API_KEY` is set, `openai` when `MMDB_EMBED_URL` is set, else `local` |
| `VOYAGE_API_KEY` | Voyage AI key; model `voyage-3-large` or `MMDB_EMBED_MODEL` |
| `MMDB_EMBED_URL` | Base URL of an OpenAI-compatible API (e.g. `https://api.openai.com/v1` or a local server); `MMDB_EMBED_API_KEY`, `MMDB_EMBED_MODEL` |

The local embedder (`local-hash-256`) hashes unigrams and bigrams into 256
dimensions: deterministic, offline, adequate for recall over an agent's own
notes; use a model-backed provider for semantic quality.

### 17.2 Ask

`{"ask": "which customers spent most last week?", "db": "shop", "collections": ["orders"]?, "maxSteps": 6?, "readonly": true?, "asOf": "<rfc3339>"?, "provider": "deepseek"?, "model": "deepseek-reasoner"?}`
→ `{"answer": "...", "steps": [{"request": {...}, "result": {...}, "elapsedMs": n}], "model": "...", "usage": {"inputTokens": n, "outputTokens": n}}`.

The model sees the shapes and indexes of the database's collections and
three tools: `list_collections`, `describe_collection` and `run_request`
(one mmdb request document). Every request it ran is returned in `steps`
with a result summary, so the answer is auditable. In readonly mode (the
default) mutating ops (`insert`, `update`, `delete`, `put`, DDL, …) are
refused; `asOf` pins every read to an instant. On Anthropic, requests use
adaptive thinking, medium effort, streaming, and server-side refusal
fallbacks; a refusal surfaces as an error, a cut-off answer is marked as
such. On OpenAI-compatible providers the same three tools are sent as
functions and the loop runs over `tool_calls`. A provider's HTTP error
(bad key, unreachable host) comes back as the request's error message.

### 17.3 Embeddings and `embed` collections

- `{"embed": ["text", ...]}` → `{"vectors": [{"$vector": [...]}], "dims": n, "provider": "..."}`.
- Collection option `embed` (section 8.1): the **embedding runner** follows the
  change log; for each insert or update of such a collection it concatenates
  the text at `paths`, hashes it into `_embedHash`, and when the hash changed
  writes the vector into `into` with a `$set` that does not retrigger itself.
  `{"runEmbeddings": true, "since": 0}` runs one pass by hand. Query the
  vectors with `$knn`/`$search` on the `into` path.

### 17.4 Agent memory

Memories live in `<db>.memories` (`{_id, text, metadata, embedding, createdAt}`).

| Request | Result |
|---|---|
| `{"remember": {"text": "...", "metadata": {...}?, "id": ...?}, "db": "agent"}` (or `"remember": "text"`) | `{"id": ...}`; embeds the text when a provider exists and creates a vector index on first use |
| `{"recall": {"query": "...", "k": 10?, "filter": {...}?, "recency": "30d"?}, "db": "agent"}` (or `"recall": "text"`) | `{"memories": [{"_id", "text", "metadata", "createdAt", "score"}]}`; vector k-NN (or text search without a provider) fused with recency: `0.8 * similarity + 0.2 * 0.5^(age / halfLife)` |
| `{"forget": {"id": ...}}` or `{"forget": {"filter": {...}}}` with `"db"` | `{"forgotten": n}` |
