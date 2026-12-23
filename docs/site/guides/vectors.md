---
title: Vector search
section: guides
order: 7
summary: Store embeddings as vector values and query nearest neighbours with an HNSW index, with filters.
---

## Store vectors

Any field can hold `{"$vector": [...]}` (a plain numeric array is accepted too). Dimensions are fixed per index.

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"insert": "items", "docs": [{"_id": 1, "cat": "shoe", "emb": {"$vector": [0.1, 0.9, 0.2]}}, {"_id": 2, "cat": "bag", "emb": {"$vector": [0.8, 0.1, 0.3]}}]}'
curl -s -XPOST localhost:7777/v1/db -d '{"createIndex": "items", "index": {"kind": "vector", "path": "emb", "metric": "cosine", "dims": 3}}'
```
```cli
mmdb exec ./data '{"createIndex": "items", "index": {"kind": "vector", "path": "emb", "metric": "cosine"}}'
```
```js
await db.collection("items").insert({ _id: 1, cat: "shoe", emb: { $vector: embedding } });
await db.collection("items").createIndex({ kind: "vector", path: "emb", metric: "cosine", dims: embedding.length });
```
:::

Metrics: `cosine` (default), `l2`, `dot`. With `dims` set, writes with another dimension are rejected.

## Query

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"aggregate": "items", "pipeline": [{"$knn": {"path": "emb", "query": [0.1, 0.9, 0.2], "k": 5, "filter": {"cat": "shoe"}}}, {"$project": {"cat": 1, "_distance": 1}}]}'
```
```cli
mmdb exec ./data '{"aggregate": "items", "pipeline": [{"$knn": {"path": "emb", "query": [0.1, 0.9, 0.2], "k": 5}}]}'
```
```js
const near = await db.collection("items").aggregate([{ $knn: { path: "emb", query: embedding, k: 5, filter: { cat: "shoe" } } }]);
```
:::

Each result carries `_distance` (lower is closer). `filter` is applied as a bitmap inside the graph traversal, so filtered queries stay fast and exact with respect to the filter.

Expressions `$vectorDistance`, `$cosineSimilarity` and `$dotProduct` compute distances inside projections and `$expr`.

## How the index works

HNSW (M 16, efConstruction 200) is built in memory from the collection on first use after a restart and maintained on every write. Deletions are tombstoned until a rebuild. Memory is roughly 4 bytes per dimension per vector plus graph links. The benchmark measured about 2,000 queries per second at k 10 over 20k 64-dimensional vectors, 50 times faster than the exact scan; recall is above 0.9 in the test suite.

Embeddings are computed outside the database (your model, your pipeline); a trigger can call a WASM function on insert to validate or transform them.
