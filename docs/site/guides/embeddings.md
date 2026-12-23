---
title: Embeddings
section: guides
order: 20
summary: Embed texts on demand or let a collection embed its own fields on every write, with a local provider that needs no network and hosted providers when you want better vectors.
---

## Providers

| Provider | Configuration | Notes |
|----------|---------------|-------|
| `local-hash-256` | none | built in: feature hashing of unigrams and bigrams into 256 dimensions, L2-normalised. Deterministic, offline, adequate for keyword-like similarity; not a semantic model |
| Voyage AI | `VOYAGE_API_KEY`, optional `MMDB_EMBED_MODEL` (default `voyage-3-large`) | recommended semantic embeddings |
| OpenAI-compatible | `MMDB_EMBED_URL`, `MMDB_EMBED_API_KEY`, `MMDB_EMBED_MODEL` | any server that speaks the `/v1/embeddings` shape |

The server picks a hosted provider when its variables are set and falls back to the local one otherwise (`serve --embed-provider local|voyage|openai` forces a choice). `{"stats": true}` reports the active providers under `ai`.

## Embed on demand

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"embed": ["trail running shoe", "waterproof jacket"]}'
```
```cli
mmdb exec ./data '{"embed": ["trail running shoe"]}'
```
```js
const { vectors, dims, provider } = await db.embed(["trail running shoe", "waterproof jacket"]);
```
:::

The response is `{vectors: [[...], [...]], dims, provider}`. Store a vector in a document as `{"$vector": [...]}` or a plain numeric array and query it with `$knn` or `$search` (see [Vectors](vectors.html)).

## Collections that embed themselves

Give a collection an `embed` option and the server keeps a vector field current:

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"createCollection": "products", "options": {"embed": {"paths": ["title", "description"], "into": "embedding"}}}'
curl -s -XPOST localhost:7777/v1/db -d '{"insert": "products", "docs": [{"title": "Trail shoe", "description": "Grippy, light, for muddy paths"}]}'
curl -s -XPOST localhost:7777/v1/db -d '{"aggregate": "products", "pipeline": [{"$knn": {"path": "embedding", "query": {"$vector": [0.1, 0.2]}, "k": 5}}]}'
```
```js
await db.execute({ createCollection: "products", options: { embed: { paths: ["title", "description"], into: "embedding" } } });
await db.collection("products").insert({ title: "Trail shoe", description: "Grippy, light, for muddy paths" });
```
:::

How it works:

- A background **embedding runner** follows the change log. For inserts and updates on such a collection it concatenates the text at `paths`, compares a hash with the document's `_embedHash`, and when the text changed it computes the embedding and writes `into` with a `$set` that does not re-trigger itself.
- A vector index on `into` is created automatically if none exists, so `$knn` and `$search` use HNSW rather than a scan.
- Documents whose text fields are missing get no vector and are simply skipped by vector search.

> **Warning:** Mixing providers in one collection mixes vector spaces. If you switch from the local embedder to a hosted model, re-embed the collection (update the text fields, or set `_embedHash` to null on every document) so all vectors come from one model.
