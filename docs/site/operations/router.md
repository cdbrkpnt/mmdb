---
title: Sharding with the router
section: operations
order: 6
summary: A stateless router that spreads documents over several servers by hash of _id and merges results.
---

```sh
mmdb router --shards http://s1:7777,http://s2:7777,http://s3:7777 --listen 0.0.0.0:7700 --token secret
```

The router exposes the same HTTP API as a server. It keeps no data.

## Placement and routing

A document lives on shard `fnv1a64(memcomparable(_id)) mod N`. Inserts without `_id` get one in the router so every document has a home.

| Request | Routing |
|---------|---------|
| by `_id` (findOne, update, delete, replace, get, put, del, history, diff, and find or count that pin `_id`) | only the owning shard |
| find without `_id` | scatter with `limit + skip`, merge, re-sort, then skip and limit |
| count, update, delete without `_id` | scatter and sum |
| aggregate | leading `$match` as a find on every shard; remaining stages run in the router |
| DDL | fanned out to every shard |
| transaction | forwarded when every operation targets one shard, else 501 |

`GET /v1/router/topology` returns every shard with its URL, health and engine stats (`{shards: [{index, url, healthy, stats}], placement}`); the console's **Sharding** view shows it when connected to a router, or lets you point it at one.

## Not available through the router

Cross-shard transactions, change streams, live pipelines, sync, blobs, shapes, functions and triggers, maintenance, verify, upserts without `_id`, and pipeline stages that need a base collection after the scatter (`$lookup`, `$traverse`, `$search`, `$knn`, `$geoNear`, `$out`, `$merge`, `$fn`). Address a shard directly for those.

## Combining with Raft

Each shard can be a Raft group; point the router at the leader address or at a proxy that follows the leader.

## Adding shards

Placement is modulo the shard count, so changing the count moves documents. Export and re-import the affected collections, or start a new router over the new layout and migrate collection by collection. Consistent hashing is on the roadmap.
