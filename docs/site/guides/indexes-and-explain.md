---
title: Indexes and the planner
section: guides
order: 17
summary: Which index kinds exist, how the planner picks one, and how to read explain output.
---

## Index kinds

| Kind | Definition | Serves |
|------|------------|--------|
| path | `{"paths": ["user", "score"], "unique": false, "sparse": false}` or `{"keys": {"user": 1, "score": -1}}` | equality, `$in` and ranges on leading paths; uniqueness; arrays are indexed per element |
| text | `{"kind": "text", "paths": ["title", "body"]}` | `$text`, `$search.text` |
| vector | `{"kind": "vector", "path": "emb", "metric": "cosine", "dims": 768}` | `$knn`, `$search.vector` |
| geo | `{"kind": "geo", "path": "loc"}` | `$near`, `$geoWithin`, `$geoIntersects` |

Reverse adjacency for refs and the time ordering of time-series collections need no definition.

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"createIndex": "orders", "index": {"paths": ["customer", "placedAt"]}}'
curl -s -XPOST localhost:7777/v1/db -d '{"createIndex": "users", "index": {"paths": ["email"], "unique": true}}'
curl -s -XPOST localhost:7777/v1/db -d '{"listIndexes": "orders"}'
curl -s -XPOST localhost:7777/v1/db -d '{"dropIndex": "orders", "name": "idx_customer_placedAt"}'
```
```cli
mmdb exec ./data '{"createIndex": "orders", "index": {"paths": ["customer", "placedAt"]}}'
```
```js
await db.collection("orders").createIndex({ paths: ["customer", "placedAt"] });
```
:::

Indexes are backfilled in one streaming pass (about 0.3 s per 100k documents) and maintained inside every writing transaction, so they are always consistent with the data, including under `asOf`.

## The planner

For a filter, the planner tries in order: `_id` equality, `$in` or range; a text index for `$text`; a geo index for geo operators; a time-series range; then path indexes, preferring unique equality, then the most leading equality columns, then a range. The residual filter is always re-applied to the fetched documents, so correctness never depends on the index.

## Explain

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"explain": true, "find": "orders", "filter": {"customer": "c1", "placedAt": {"$gte": {"$date": "2026-12-01T00:00:00Z"}}}}'
```
```cli
mmdb exec ./data '{"explain": true, "aggregate": "orders", "pipeline": [{"$match": {"customer": "c1"}}, {"$group": {"_id": null, "n": {"$count": {}}}}]}'
```
```js
const plan = await db.execute({ explain: true, find: "orders", filter: { customer: "c1" } });
```
:::

```json
{"collection": "orders", "plan": {"collection": "orders", "plan": "index idx_customer_placedAt (42 candidates)", "indexes": [...]}}
```

Plans read `_id lookup`, `_id range`, `index <name>`, `text index <name>`, `geo index <name>`, `_id range (timeseries ts)` or `collection scan`. A scan over a wide collection with a narrow filter still benefits from partial decoding, but an index is the real fix.
