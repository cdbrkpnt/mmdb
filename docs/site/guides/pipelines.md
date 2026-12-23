---
title: Aggregation pipelines
section: guides
order: 5
summary: Compose stages to filter, reshape, group, join, traverse, search and write results.
---

`{"aggregate": coll, "pipeline": [stage, ...], "let": {...}}`. Each stage is a single-key document. A leading `$match` uses indexes; `$search`, `$knn` and `$geoNear` use their index paths; everything else runs on the materialised set in order.

## The stages

| Purpose | Stages |
|---------|--------|
| Filter and shape | `$match`, `$project`, `$addFields`/`$set`, `$unset`, `$replaceRoot`/`$replaceWith`, `$unwind` |
| Group and order | `$group`, `$sort`, `$limit`, `$skip`, `$sample`, `$count`, `$sortByCount`, `$bucket`, `$facet` |
| Join and graph | `$lookup`, `$traverse`, `$graphLookup`, `$graphStats` |
| Search | `$search`, `$knn`/`$vectorSearch`, `$geoNear` |
| Time | `$window` (`$timeBucket`, `$locf`, `$rank`, `$cumulativeSum`), `$downsample` |
| Output | `$out`, `$merge` |
| Other | `$documents`, `$validate`, `$fn` |

Accumulators for `$group`, `$bucket` and `$timeBucket`: `$sum`, `$avg`, `$min`, `$max`, `$first`, `$last`, `$push`, `$addToSet`, `$count`, `$distinct`, `$stdDevPop`, `$stdDevSamp`, `$median`, `$percentile`, `$mergeObjects`.

## Group and join

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"aggregate": "orders", "pipeline": [
  {"$match": {"status": "paid"}},
  {"$group": {"_id": "$customer", "revenue": {"$sum": "$total"}, "orders": {"$count": {}}, "skus": {"$addToSet": "$lines.sku"}}},
  {"$sort": {"revenue": -1}},
  {"$limit": 10},
  {"$lookup": {"from": "customers", "localField": "_id", "foreignField": "_id", "as": "customer"}},
  {"$unwind": "$customer"},
  {"$project": {"name": "$customer.name", "revenue": 1, "orders": 1}}
]}'
```
```cli
mmdb exec ./data '{"aggregate": "orders", "pipeline": [{"$group": {"_id": "$customer", "revenue": {"$sum": "$total"}}}, {"$sort": {"revenue": -1}}, {"$limit": 10}]}'
```
```js
const top = await db.collection("orders").aggregate([
  { $match: { status: "paid" } },
  { $group: { _id: "$customer", revenue: { $sum: "$total" }, orders: { $count: {} } } },
  { $sort: { revenue: -1 } },
  { $limit: 10 },
]);
```
:::

`$lookup` batches the foreign lookups and uses a path index on `foreignField` when one exists. The sub-pipeline form `{from, let, pipeline, as}` is also supported.

## Unwind, bucket and facet

```json
[{"$unwind": {"path": "$lines", "includeArrayIndex": "i"}},
 {"$bucket": {"groupBy": "$lines.qty", "boundaries": [0, 1, 5, 20], "default": "many", "output": {"n": {"$count": {}}}}}]
```

```json
[{"$facet": {"byStatus": [{"$sortByCount": "$status"}], "total": [{"$count": "n"}], "latest": [{"$sort": {"placedAt": -1}}, {"$limit": 3}]}}]
```

## Variables

`let` binds values readable as `"$$name"`; `$$ROOT`, `$$CURRENT` and `$$NOW` are predefined. `aggregate: null` with a leading `$documents` runs a pipeline on literal input.

## Writing results

`$out: "report"` replaces a collection with the result inside the transaction. `$merge: {into, on, whenMatched, whenNotMatched}` upserts.

## Explain

Add `"explain": true` to see the plan for the leading `$match` and a note per stage.

Each stage's exact arguments are in the [pipeline reference](@/reference/pipeline-stages.html).
