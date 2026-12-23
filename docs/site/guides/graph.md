---
title: Graph traversal
section: guides
order: 8
summary: Any $ref is an edge. Traverse outbound and inbound relationships without defining an edge collection.
---

## References are edges

```json
{"_id": "a", "name": "Ada", "friends": [{"$ref": {"coll": "people", "id": "b"}}], "employer": {"$ref": {"coll": "orgs", "id": "acme"}}}
```

The engine maintains a reverse adjacency index for every ref value, so inbound traversal (`who points at b?`) is an index scan.

## $traverse

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"aggregate": "people", "pipeline": [
  {"$match": {"_id": "a"}},
  {"$traverse": {"via": "friends", "direction": "out", "depth": [1, 3], "as": "network", "unique": "node"}},
  {"$project": {"name": 1, "network": {"$map": {"input": "$network", "as": "p", "in": {"name": "$$p.name", "depth": "$$p._depth"}}}}}
]}'
```
```cli
mmdb exec ./data '{"aggregate": "people", "pipeline": [{"$match": {"_id": "c"}}, {"$traverse": {"via": "friends", "direction": "in", "depth": [1, 1], "as": "followers"}}]}'
```
```js
const net = await db.collection("people").aggregate([
  { $match: { _id: "a" } },
  { $traverse: { via: "friends", direction: "out", depth: [1, 3], as: "network" } },
]);
```
:::

| Argument | Meaning |
|----------|---------|
| `from` | expression for the start (default `"$_id"`) |
| `via` | ref path to follow, or `"*"` for any ref |
| `direction` | `out`, `in` or `both` |
| `depth` | `[min, max]`, default `[1, 1]`, max 64 |
| `filter` | filter applied to visited documents |
| `as` | output array field; each entry carries `_depth` and `_collection` |
| `unique` | `node` (default) or `path` |
| `includeStart` | include the start document at depth 0 |

Edges with properties are documents holding two refs; traverse `via` the first ref to reach the edge document and then its second ref.

## $graphLookup

The MongoDB-shaped alternative: `{from, startWith, connectFromField, connectToField, as, maxDepth, depthField, restrictSearchWithMatch}`.

## $graphStats

`{"$graphStats": {"via": "friends", "as": "_degree"}}` adds the out-degree of each document.

Cross-collection refs work the same way: a ref may point into another collection, and `in` traversal from a target returns sources from every collection that references it.
