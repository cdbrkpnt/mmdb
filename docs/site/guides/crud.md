---
title: Create, read, update, delete
section: guides
order: 1
summary: The document operations and their options, with the same example in curl, the CLI and JavaScript.
---

## Insert

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"insert": "users", "docs": [{"_id": "u1", "name": "Ada", "age": 36}, {"name": "Grace"}]}'
```
```cli
mmdb exec ./data '{"insert": "users", "docs": [{"_id": "u1", "name": "Ada", "age": 36}, {"name": "Grace"}]}'
```
```js
const { inserted, ids } = await db.collection("users").insert([{ _id: "u1", name: "Ada", age: 36 }, { name: "Grace" }]);
```
:::

`{"inserted": 2, "ids": ["u1", "0193..."]}`. Inserting an existing `_id` answers `409 duplicate`. Use `replace` to overwrite.

## Read

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"find": "users", "filter": {"age": {"$gte": 30}}, "sort": {"name": 1}, "project": {"name": 1}, "limit": 10, "skip": 0}'
curl -s -XPOST localhost:7777/v1/db -d '{"findOne": "users", "filter": {"_id": "u1"}}'
curl -s localhost:7777/v1/collections/users/docs/u1
```
```cli
mmdb exec ./data '{"findOne": "users", "filter": {"_id": "u1"}}'
```
```js
const rows = await db.collection("users").find({ age: { $gte: 30 } }, { sort: { name: 1 }, projection: { name: 1 }, limit: 10 });
const one = await db.collection("users").get("u1");
```
:::

`count` takes the same filter. `find` on a missing collection returns an empty list.

## Update

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"update": "users", "filter": {"age": {"$lt": 18}}, "patch": {"$set": {"minor": true}}, "multi": true}'
curl -s -XPOST localhost:7777/v1/db -d '{"updateOne": "users", "filter": {"_id": "u9"}, "patch": {"$setOnInsert": {"createdAt": {"$date": "2026-12-22T00:00:00Z"}}, "$inc": {"visits": 1}}, "upsert": true, "returnDocs": true}'
curl -s -XPATCH localhost:7777/v1/collections/users/docs/u1 -d '{"$inc": {"age": 1}}'
```
```cli
mmdb exec ./data '{"update": "users", "filter": {"_id": "u1"}, "patch": {"$inc": {"age": 1}}}'
```
```js
await db.collection("users").update({ age: { $lt: 18 } }, { $set: { minor: true } });
const r = await db.collection("users").updateOne({ _id: "u9" }, { $inc: { visits: 1 } }, { upsert: true });
```
:::

The operators live in `patch`. A `patch` without operators replaces the document. `multi` defaults to true for `update`. The [update operators](update-operators.html) page lists them all.

## Replace

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"replace": "users", "id": "u1", "doc": {"name": "Ada Lovelace", "age": 37}}'
curl -s -XPUT localhost:7777/v1/collections/users/docs/u1 -d '{"name": "Ada Lovelace", "age": 37}'
```
```cli
mmdb exec ./data '{"replace": "users", "id": "u1", "doc": {"name": "Ada Lovelace"}}'
```
```js
await db.collection("users").replace("u1", { name: "Ada Lovelace", age: 37 });
```
:::

`replace` creates the document when it does not exist.

## Delete

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"delete": "users", "filter": {"inactiveSince": {"$lt": {"$date": "2025-01-01T00:00:00Z"}}}}'
curl -s -XDELETE localhost:7777/v1/collections/users/docs/u1
```
```cli
mmdb exec ./data '{"deleteOne": "users", "filter": {"_id": "u1"}}'
```
```js
const { deleted } = await db.collection("users").delete({ inactiveSince: { $lt: { $date: "2025-01-01T00:00:00Z" } } });
```
:::

Deleted documents stay readable through `asOf` and `history` for the history window.

## Several operations atomically

Wrap data operations in `transaction`; see [Transactions](@/concepts/transactions.html).
