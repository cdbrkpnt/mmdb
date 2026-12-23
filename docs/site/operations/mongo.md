---
title: MongoDB wire protocol compatibility
section: operations
order: 7
summary: Connect MongoDB drivers and tools to mmdb for the common CRUD, aggregation and index commands.
---

```sh
mmdb serve ./data --mongo-listen 127.0.0.1:27017 --mongo-users app:secret,ro:readonly
mongosh "mongodb://app:secret@127.0.0.1:27017/shop"
```

```mongosh
use shop
db.orders.insertOne({ customer: "c1", total: 12.5, tags: ["new"] })
db.orders.find({ total: { $gt: 10 } }).sort({ total: -1 }).limit(5)
db.orders.updateOne({ customer: "c1" }, { $inc: { total: 1 } })
db.orders.createIndex({ customer: 1, total: -1 })
db.orders.aggregate([{ $group: { _id: "$customer", sum: { $sum: "$total" } } }])
```

## Supported

- Handshake: `hello`/`isMaster` (reports `readOnly` on followers), `ping`, `buildInfo` (7.0.0-mmdb, wire version 17), `getParameter`, `whatsmyuri`, `connectionStatus`, `endSessions`, `listDatabases`, `dbStats`, `collStats`, `serverStatus` and friends.
- Authentication: SCRAM-SHA-256 with `--mongo-users`; without it any `saslStart` succeeds (protect the port).
- CRUD: `insert` with per-document write errors, `find` with projection, sort, limit, skip and batch cursors, `getMore`, `killCursors`, `update` (operator, replacement and pipeline forms, upsert, multi), `delete`, `count`, `distinct`, `findAndModify`, `aggregate`, `explain`.
- DDL: `createIndexes` (`1`/`-1`, `unique`, `sparse`, `"text"`, `"2dsphere"`), `listIndexes`, `dropIndexes`, `listCollections`, `create` (with `validator.$jsonSchema`, extra mmdb options under `mmdb: {...}`), `drop`, `dropDatabase`.
- Databases (v0.2): the command's `$db` maps to the request `db`, so `shop.orders` is the collection `orders` in database `shop`.

## Type mapping

double and ints to mmdb numbers, string to text, ObjectId to 24-hex text (and back on top-level `_id`), binary subtype 4 to uuid, datetime to timestamp, regex to `{$regex, $options}`, decimal128 to float (precision note), minKey and maxKey to tagged documents. mmdb-only types travel as their extended JSON tags.

## Not supported

SASLprep for non-ASCII passwords, SCRAM-SHA-1, sessions and multi-document transaction semantics over the wire (`lsid` and `txnNumber` are ignored), JavaScript and DBPointer types, pipeline-form `findAndModify`. The server does not advertise itself as a replica set.
