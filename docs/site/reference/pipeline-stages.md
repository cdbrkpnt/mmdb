---
title: Pipeline stages and accumulators
section: reference
order: 5
summary: Exact arguments of every aggregation stage.
---

| Stage | Arguments |
|-------|-----------|
| `$match` | filter |
| `$project` | projection |
| `$addFields` / `$set` | `{field: expression}` |
| `$unset` | `"path"` or `["path", ...]` |
| `$replaceRoot {newRoot}` / `$replaceWith expr` | expression yielding a document |
| `$unwind` | `"$path"` or `{path, preserveNullAndEmptyArrays, includeArrayIndex}` |
| `$group` | `{_id: expr \| null, field: {accumulator}}` |
| `$sort`, `$limit`, `$skip`, `$sample {size}`, `$count "name"` | |
| `$documents` | `[doc, ...]` with `aggregate: null` |
| `$lookup` | `{from, localField, foreignField, as}` or `{from, let, pipeline, as}` |
| `$traverse` | `{from, via, direction, depth, filter, as, unique, includeStart, collection}` |
| `$graphLookup` | `{from, startWith, connectFromField, connectToField, as, maxDepth, depthField, restrictSearchWithMatch}` |
| `$search` | `{text: {path, query, weight}, vector: {path, query, k, weight, metric}, geo: {path, near, decay, weight}, recency: {path, halfLife, weight}, filter, fusion: "rrf" \| "sum", limit}` |
| `$knn` / `$vectorSearch` | `{path, query, k, filter, as, metric}` |
| `$geoNear` | `{near, distanceField, maxDistance, minDistance, key, query, limit}` |
| `$window` | one of `{$timeBucket: {path, size, partitionBy, output, fill}}`, `{$locf: {path, partitionBy, sortBy}}`, `{$rank: {sortBy, partitionBy, as}}`, `{$cumulativeSum: {path, partitionBy, sortBy, as}}` |
| `$downsample` | `{path, size, of, keep, partitionBy, fill}` |
| `$bucket` | `{groupBy, boundaries, default, output}` |
| `$sortByCount` | expression |
| `$facet` | `{name: [stages]}` |
| `$validate` | `{schema}` or a schema; adds `_valid`, `_errors` |
| `$graphStats` | `{via, as}` |
| `$out` | `"coll"` or `{coll}` |
| `$merge` | `"coll"` or `{into, on, whenMatched: replace \| merge \| keepExisting \| fail, whenNotMatched: insert \| discard \| fail}` |
| `$fn` | `"name"` or `{name, input, as}` |

Accumulators: `$sum`, `$avg`, `$min`, `$max`, `$first`, `$last`, `$push`, `$addToSet`, `$count {}`, `$distinct`, `$stdDevPop`, `$stdDevSamp`, `$median`, `$percentile {input, p}`, `$mergeObjects`; inside `$timeBucket` also `$rate`.

Router note: after the scattered leading `$match`, stages that need a base collection are not available through the sharding router.
