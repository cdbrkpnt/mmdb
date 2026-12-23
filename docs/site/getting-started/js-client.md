---
title: The JavaScript client
section: getting-started
order: 5
summary: Talk to a server from Node or the browser, and keep an offline replica that syncs.
---

The client lives in `clients/js` (`@mmdb/client`). It has no runtime dependencies and runs wherever `fetch` exists: browsers, Node 18+, Deno, Bun.

## Online usage

```js
import { Mmdb } from "@mmdb/client";

const db = new Mmdb({ url: "http://127.0.0.1:7777", token: process.env.MMDB_TOKEN });
const users = db.collection("users");

await users.insert({ _id: "u1", name: "Ada", tags: ["math"] });
await users.update({ _id: "u1" }, { $inc: { visits: 1 } });
const adults = await users.find({ age: { $gte: 18 } }, { sort: { name: 1 }, limit: 20 });

const top = await db.collection("orders").aggregate([
  { $match: { status: "paid" } },
  { $group: { _id: "$customer", total: { $sum: "$amount" } } },
  { $sort: { total: -1 } },
  { $limit: 10 },
]);

await db.kv.put("sessions", "abc", { uid: "u1" }, "30m");
const ref = await db.blobs.put(new Blob(["hello"]));
const yesterday = await users.find({}, { asOf: "2026-12-21T10:00:00Z" });
const stop = db.changes(null, (change) => console.log(change), "users");
```

Any request document can be sent with `db.execute({...})`.

## Offline-first usage

```js
import { Mmdb, OfflineStore } from "@mmdb/client";

const db = new Mmdb({ url: "https://api.example.com" });
const store = new OfflineStore({ storage: localStorage });
const todos = store.collection("todos");         // a mergeable collection on the server

const id = todos.insert({ title: "Buy milk", done: false, tags: ["home"] });
todos.update({ _id: id }, { $set: { done: true }, $inc: { edits: 1 }, $addToSet: { tags: "urgent" } });
todos.find({ done: true }, { sort: { title: 1 } });
todos.aggregate([{ $group: { _id: "$done", n: { $count: {} } } }]);

await store.sync(db);             // when online: push ours, pull theirs, converge
const stopAuto = store.autoSync(db, 5000);
```

Local queries use the same filter language and a large subset of the pipeline stages; see [Offline-first sync](@/guides/offline-sync.html).

## Building

```sh
cd clients/js
npm run check        # type-check
npm test             # local query engine test
npm run test:e2e     # offline sync against MMDB_URL
```

The web console embeds a compiled copy; `scripts/build-web.sh` regenerates it.
