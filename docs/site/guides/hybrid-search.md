---
title: Full-text and hybrid search
section: guides
order: 6
summary: BM25 text search with a text index, and the $search stage that fuses text, vectors, geo and recency into one ranking.
---

## Text index and $text

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"createIndex": "products", "index": {"kind": "text", "paths": ["title", "description"]}}'
curl -s -XPOST localhost:7777/v1/db -d '{"find": "products", "filter": {"$text": "trail \"running shoe\" -cheap", "stock": {"$gt": 0}}, "sort": {"$score": -1}, "limit": 20, "project": {"title": 1, "score": {"$meta": "textScore"}}}'
```
```cli
mmdb exec ./data '{"find": "products", "filter": {"$text": "running shoe"}, "sort": {"$score": -1}, "limit": 5}'
```
```js
await db.collection("products").createIndex({ kind: "text", paths: ["title", "description"] });
const hits = await db.collection("products").find({ $text: "running shoe" }, { sort: { $score: -1 }, limit: 20 });
```
:::

Tokenisation lower-cases, splits on non-alphanumerics, drops stop words and applies light stemming (`running` and `runs` both match `run`). Scores are BM25 (k1 1.2, b 0.75). Postings carry term frequency and document length; a query intersects from the rarest term. Without an index `$text` still works by scanning.

## Hybrid search

`$search` runs several retrievers and fuses their rankings:

```json
{"aggregate": "products", "let": {"q": "trail running shoe", "qvec": {"$vector": [0.12, 0.88, 0.05]}}, "pipeline": [
  {"$search": {
     "text":    {"path": ["title", "description"], "query": "$$q", "weight": 1.0},
     "vector":  {"path": "embedding", "query": "$$qvec", "k": 200, "weight": 1.5},
     "geo":     {"path": "warehouse", "near": [77.59, 12.97], "decay": "10km"},
     "recency": {"path": "listedAt", "halfLife": "30d"},
     "filter":  {"stock.qty": {"$gt": 0}},
     "fusion":  "rrf", "limit": 50}},
  {"$project": {"title": 1, "_score": 1}}
]}
```

- `text` uses the text index (BM25) or a scan; `vector` uses the HNSW index or a scan; `geo` scores by distance decay; `recency` by exponential decay with a half-life.
- `filter` is pushed into every retriever.
- `fusion: "rrf"` sums `weight / (60 + rank)` per retriever (robust to score scales); `"sum"` adds weighted normalised scores.
- The stage adds `_score` and returns at most `limit` documents.

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"aggregate": "products", "pipeline": [{"$search": {"text": {"path": "title", "query": "trail shoe"}, "vector": {"path": "embedding", "query": [0.12, 0.88, 0.05], "k": 50}, "limit": 10}}]}'
```
```cli
mmdb exec ./data '{"aggregate": "products", "pipeline": [{"$search": {"text": {"path": "title", "query": "trail shoe"}, "recency": {"path": "listedAt", "halfLife": "30d"}, "limit": 10}}]}'
```
```js
const hits = await db.collection("products").aggregate([{ $search: { text: { path: "title", query: "trail shoe" }, vector: { path: "embedding", query: qvec, k: 50 }, fusion: "rrf", limit: 10 } }]);
```
:::

## Performance notes

A two-word phrase query over 20k documents answers in about 1.5 ms median on a laptop with the index; text indexes are global rather than per segment, which is on the roadmap. See [Benchmarks](@/benchmarks/results.html).
