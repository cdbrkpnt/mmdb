---
title: JavaScript client API
section: reference
order: 9
summary: The Mmdb client, collections, key-value, blobs, streams, auth and the OfflineStore.
---

## Mmdb

| Member | Description |
|--------|-------------|
| `new Mmdb({url, token, db})` | `db` (v0.2) qualifies unqualified collection names |
| `execute(request)` | any request document |
| `collection(name)` | a `Collection` |
| `kv.get/put/del/scan` | key-value |
| `blobs.put(data)`, `blobs.get(hash)` | blobs |
| `changes(since, cb, collection?)` | SSE change stream; returns a stop function |
| `live(name, request, cb)` | SSE live pipeline; `cb(event, data)` |
| `syncClock()`, `syncPull(since, collections, limit, filter)`, `syncPush(ops)` | sync routes |
| `ping()`, `stats()` | |
| `auth.status()`, `auth.setup()`, `auth.login()`, `auth.logout()`, `auth.me()`, `auth.users.*`, `setToken()` (v0.2) | sessions and users |

## Collection

`insert(doc | docs)`, `find(filter, {sort, limit, skip, projection, asOf})`, `findOne`, `get(id)`, `update(filter, patch, {upsert, multi, returnDocs})`, `updateOne`, `replace(id, doc)`, `delete(filter, multi)`, `count(filter)`, `aggregate(pipeline, vars)`, `history(id, limit)`, `shapes()`, `createIndex(index)`.

## OfflineStore

| Member | Description |
|--------|-------------|
| `new OfflineStore({storage, actor?, key?})` | `storage` is localStorage-like for persistence |
| `collection(name)` | an `OfflineCollection` |
| `sync(client, collections?, batch?)` | push then pull; returns `{pushed, pulled}` |
| `autoSync(client, everyMs, collections?, onError?)` | returns a stop function |
| `onChange(cb)` | called with the collection name after local or remote changes |
| `pending()`, `getClock()`, `reset()` | |

## OfflineCollection

`insert(doc)`, `get(id)`, `find(filter, {sort, skip, limit, projection})`, `findOne`, `count`, `aggregate(pipeline, vars)`, `update(filter, patch)` (`$set`, `$unset`, `$inc`, `$addToSet`, `$pull`, `$push`), `delete(filter)`.

Exports for local evaluation: `matches(filter, doc)`, `runPipeline(docs, stages, vars)`, `evalExpr`, `compare`, `applyOp`, `isDeleted`.
