---
title: Offline-first sync
section: guides
order: 14
summary: Edit on devices without a network and converge with the server and other devices, directly or over the REST API.
---

Three pieces: a **mergeable collection** on the server, a **replica** on each device (the JavaScript `OfflineStore` or a local mmdb store), and the **sync protocol** (`/v1/sync/clock`, `pull`, `push`).

## 1. Mark the collection mergeable

```sh
curl -s -XPOST localhost:7777/v1/db -d '{"createCollection": "todos", "options": {"mergeable": true}}'
```

## 2. Work offline

:::tabs
```js
import { Mmdb, OfflineStore } from "@mmdb/client";
const db = new Mmdb({ url: "https://api.example.com" });
const store = new OfflineStore({ storage: localStorage });   // persists across reloads
const todos = store.collection("todos");

const id = todos.insert({ title: "Buy milk", done: false, tags: ["home"], edits: 0 });
todos.update({ _id: id }, { $set: { done: true }, $inc: { edits: 1 }, $addToSet: { tags: "urgent" } });
todos.find({ done: true }, { sort: { title: 1 } });
todos.aggregate([{ $group: { _id: "$done", n: { $count: {} } } }]);
store.onChange((coll) => render(todos.find()));
```
```cli
mmdb exec ./laptop '{"createCollection": "todos", "options": {"mergeable": true}}'
mmdb exec ./laptop '{"insert": "todos", "docs": [{"_id": "t1", "title": "written offline"}]}'
mmdb exec ./laptop '{"update": "todos", "filter": {"_id": "t1"}, "patch": {"$inc": {"edits": 1}}}'
```
```curl
# the server side of the same collection, edited concurrently
curl -s -XPOST localhost:7777/v1/db -d '{"update": "todos", "filter": {"_id": "t1"}, "patch": {"$set": {"title": "renamed on server"}, "$inc": {"edits": 5}}}'
```
:::

## 3. Sync

:::tabs
```js
const { pushed, pulled } = await store.sync(db);          // once
const stop = store.autoSync(db, 5000);                     // or on an interval while online
```
```cli
mmdb sync ./laptop --remote http://server:7777 --collections todos --loop 30
```
```curl
curl -s localhost:7777/v1/sync/clock
curl -s -XPOST localhost:7777/v1/sync/pull -d '{"since": {}, "collections": ["todos"], "limit": 500}'
curl -s -XPOST localhost:7777/v1/sync/push -d '{"ops": [{"hlc": 7364349513064484864, "actor": "e44a...", "seq": 0, "coll": "todos", "id": "t1", "op": "inc", "path": "edits", "value": 1}]}'
```
:::

After the sync above, both sides hold `edits: 6`, the later `title` and the union of tags.

## Protocol

Each replica keeps a vector clock (actor to highest applied hlc). A round pushes our operations the peer lacks and pulls theirs since our clock, in batches, until both are empty. Operations are idempotent (ignored at or below the clock), resumable (the outbox clears only after acknowledgement), relayed (a server forwards operations from one device to others under their original stamps) and scopable (`collections` and a document `filter` limit a pull). Operation logs are kept for 30 days.

The operation format: `{hlc, actor, seq, coll, id, op: set|unset|inc|add|rem|insert|delete, path?, value?}`. Timestamps above 2^53 may be sent as decimal strings.

## Local queries on the device

The offline store answers `find`, `findOne`, `count` and `aggregate` with the server's filter language and most stages, including `$knn` over local vectors and `$text`. Stages that need the server (`$lookup`, `$traverse`, `$search`, `$out`, `$merge`, `$fn`) throw a clear error; run those online.

## Rules of thumb

- Use `$inc` for counters and `$addToSet`/`$pull` for membership; `$set` is last writer wins.
- Keep documents small; merge metadata grows with the number of distinct paths touched.
- Sync often: a device offline longer than the operation-log retention re-pulls from an empty clock.
