---
title: Databases and collections
section: concepts
order: 2
summary: Collections hold documents; databases (v0.2) group collections into namespaces; options control validation, history, expiry, merge and time-series behaviour.
---

## Collections

A collection is created explicitly with `createCollection` or implicitly by the first `insert`, `update`, `replace`, `put` or `createIndex`. Its metadata holds:

| Option | Meaning | Default |
|--------|---------|---------|
| `key` | `"id"` documents keyed by `_id`, or `"bytes"` key-value mode | `"id"` |
| `validation` | a JSON Schema subset enforced on every write | none |
| `history` | how long old versions stay readable (`"7d"`, `"1h"`, `0`) | `"7d"` |
| `ttl` | `{"path": "createdAt", "after": "30d"}` expires documents | none |
| `mergeable` | documents are CRDTs and take part in sync | `false` |
| `timeseries` | `{"timeField", "metaField", "granularity", "retention"}` | none |

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"createCollection": "events", "options": {"history": "30d", "ttl": {"path": "at", "after": "90d"}, "validation": {"type": "object", "required": ["at", "kind"]}}}'
curl -s -XPOST localhost:7777/v1/db -d '{"listCollections": true}'
```
```cli
mmdb exec ./data '{"createCollection": "events", "options": {"history": "30d", "ttl": {"path": "at", "after": "90d"}}}'
mmdb exec ./data '{"listCollections": true}'
```
```js
await db.execute({ createCollection: "events", options: { history: "30d", ttl: { path: "at", after: "90d" } } });
const { collections } = await db.execute({ listCollections: true });
```
:::

Dropping a collection removes its documents, indexes, shapes and history. Names match `[A-Za-z0-9_-]{1,64}`.

## Databases (v0.2)

Databases are namespaces for collections. A collection's full name is `<database>.<collection>`; a name without a dot belongs to the database `default`. The reserved database `_system` holds internal collections such as `_system.users`.

Any request may carry `"db"`, and unqualified collection names in that request are then qualified with it, including `$lookup.from`, `$out`, `$merge.into`, `createIndex`, `history`, `shapes`, `changes.collection`, items of a `transaction`, and inner requests of `live`.

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"createDatabase": "shop"}'
curl -s -XPOST localhost:7777/v1/db -d '{"db": "shop", "insert": "orders", "docs": [{"total": 12.5}]}'
curl -s -XPOST localhost:7777/v1/db -d '{"db": "shop", "listCollections": true}'
curl -s -XPOST localhost:7777/v1/db -d '{"listDatabases": true}'
curl -s -XPOST localhost:7777/v1/db -d '{"dropDatabase": "shop"}'
```
```cli
mmdb exec ./data '{"db": "shop", "find": "orders"}'
mmdb exec ./data '{"find": "shop.orders"}'      # fully qualified, same thing
```
```js
const shop = new Mmdb({ url, db: "shop" });    // every request carries db: "shop"
await shop.collection("orders").insert({ total: 12.5 });
const { databases } = await db.execute({ listDatabases: true });
```
:::

`listDatabases` returns `{databases: [{name, collections, documents}]}`; `createDatabase` makes an empty database visible; `dropDatabase` removes every collection in it. MongoDB drivers map their database name to `db` automatically, so `use shop; db.orders.find()` reads `shop.orders`. The console shows a database selector and scopes every view to it.

> **Note:** Before v0.2 landed, all collections lived in one namespace; they are the `default` database now and keep working unchanged.
