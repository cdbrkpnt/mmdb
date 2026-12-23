# @mmdb/client

JavaScript/TypeScript client for mmdb. No runtime dependencies; works in
browsers, Node 18+, Deno and Bun (anything with `fetch`).

Two layers:

- **`Mmdb`**: the HTTP API. Request documents, collections, KV, blobs,
  change streams and live pipelines.
- **`OfflineStore`**: an offline-first store for *mergeable* collections.
  Every write works without a network and is recorded as a CRDT operation;
  `sync()` exchanges operations with the server and all replicas converge.

## Online usage

```ts
import { Mmdb } from "@mmdb/client";

const db = new Mmdb({ url: "http://localhost:7777", token: process.env.MMDB_TOKEN });

const users = db.collection("users");
await users.insert({ _id: "u1", name: "Ada", tags: ["x"] });
await users.update({ _id: "u1" }, { $inc: { visits: 1 } });
const found = await users.find({ tags: "x" }, { sort: { name: 1 }, limit: 20 });

// pipelines
const top = await db.collection("orders").aggregate([
  { $match: { status: "paid" } },
  { $group: { _id: "$customer", total: { $sum: "$amount" } } },
  { $sort: { total: -1 } },
  { $limit: 10 },
]);

// key-value
await db.kv.put("sessions", "abc", { uid: "u1" }, "30m");
const session = await db.kv.get("sessions", "abc");

// blobs
const ref = await db.blobs.put(new Blob(["hello"]));
await db.collection("files").insert({ name: "hello.txt", data: ref });

// time travel
const yesterday = await users.find({}, { asOf: "2026-12-21T10:00:00Z" });

// change stream
const stop = db.changes(null, (change) => console.log(change), "users");

// live pipeline: a snapshot, then deltas as data changes
const stopLive = db.live("paid-orders", { find: "orders", filter: { status: "paid" } }, (event, data) => {
  if (event === "snapshot") render(data.docs);
  else applyDelta(data);
});
```

## Offline-first usage

Mark the collection as mergeable on the server once:

```ts
await db.execute({ createCollection: "todos", options: { mergeable: true } });
```

Then on every device:

```ts
import { Mmdb, OfflineStore } from "@mmdb/client";

const db = new Mmdb({ url: "https://api.example.com" });
const store = new OfflineStore({ storage: localStorage });   // persists across reloads
const todos = store.collection("todos");

// Works with no network at all:
const id = todos.insert({ title: "Buy milk", done: false, tags: ["home"] });
todos.update({ _id: id }, { $set: { done: true }, $inc: { edits: 1 }, $addToSet: { tags: "urgent" } });
console.log(todos.find({ done: true }));

// Query locally with the server's filter language and pipeline stages, no network:
todos.find({ done: false, tags: { $in: ["home", "work"] } }, { sort: { title: 1 }, limit: 20, projection: { title: 1 } });
todos.count({ $text: "milk" });                                               // text search offline
todos.aggregate([{ $match: { done: true } }, { $group: { _id: "$owner", n: { $count: {} } } }, { $sort: { n: -1 } }]);
todos.aggregate([{ $knn: { path: "embedding", query: queryVector, k: 5 } }]);   // vectors offline too
todos.aggregate([{ $window: { $timeBucket: { path: "createdAt", size: "1d", output: { n: { $count: {} } } } } }]);

// Re-render whenever local or synced data changes:
store.onChange((coll) => render(todos.find()));

// When connectivity returns (or on an interval): push our ops, pull theirs.
await store.sync(db);
// or keep it going in the background:
const stop = store.autoSync(db, 5000);
```

What converges and how (same rules as the server, see `crates/mmdb-core/src/crdt.rs`):

| Operation            | Merge rule                                                            |
|----------------------|-----------------------------------------------------------------------|
| `$set` / `$unset`    | Last writer wins per path, ordered by (HLC, actor). A newer write to a parent path overrides older child writes. |
| `$inc`               | PN-counter: every replica's contributions are summed; a later `$set` resets it. |
| `$addToSet` / `$pull`| Add-wins set keyed by element value.                                 |
| `insert`             | Per-field `$set` with one stamp; concurrent inserts of the same `_id` merge field-wise. |
| `delete`             | Tombstone; a write with a newer stamp resurrects the document.       |

Two phones that edit the same todo while offline, one toggling `done` and
the other adding a tag, both keep their change after sync. Two phones that
both set `title` keep the later one.

Sync is idempotent and resumable: the outbox is cleared only after the
server acknowledges it, and pulls resume from a per-actor vector clock.

## Local query engine

`src/query.ts` runs the server's query language on the device's copy, so a
page keeps answering with no network:

- Filters: every operator the server has except `$jsonSchema` (`$eq`,
  `$ne`, `$gt`..`$lte`, `$in`, `$nin`, `$exists`, `$type`, `$regex`,
  `$all`, `$size`, `$elemMatch`, `$mod`, `$startsWith`, `$endsWith`,
  `$contains`, `$not`, `$and`, `$or`, `$nor`, `$expr`, `$text`).
- `find(filter, { sort, skip, limit, projection })`, `findOne`, `count`.
- `aggregate(pipeline)`: `$match`, `$project`, `$addFields`/`$set`,
  `$unset`, `$replaceRoot`/`$replaceWith`, `$unwind`, `$group` (`$sum`,
  `$avg`, `$min`, `$max`, `$first`, `$last`, `$push`, `$addToSet`, `$count`,
  `$distinct`, `$stdDevPop`, `$mergeObjects`), `$sort`, `$limit`, `$skip`,
  `$count`, `$sample`, `$documents`, `$sortByCount`, `$facet`, `$bucket`,
  `$knn`/`$vectorSearch` (brute force, cosine, l2 or dot), `$window` with
  `$timeBucket`.
- Expressions: arithmetic, comparison, boolean, conditionals, strings,
  arrays, objects, dates, `$cosineSimilarity`, `$vectorDistance`.

Stages that need a base collection or the server throw instead of guessing:
`$lookup`, `$graphLookup`, `$traverse`, `$search`, `$out`, `$merge`, `$fn`
and other `$window` forms. Use `db.collection(name).aggregate(...)` online
for those. Unsupported operators throw too, so a query is never silently
wrong.

## Build

```sh
npm install
npm run build      # emits dist/
npm run check      # type-check only
npm test           # local query engine (node 22+, no server needed)
MMDB_URL=http://127.0.0.1:7782 npm run test:e2e   # offline sync against a running server
```
