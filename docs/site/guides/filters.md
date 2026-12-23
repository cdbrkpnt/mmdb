---
title: Filters
section: guides
order: 2
summary: Match documents by equality, ranges, arrays, text, regular expressions, geometry and expressions.
---

A filter is a document of `path: condition` pairs; all pairs must match. A condition is a literal (equality, with array containment) or an operator document.

```json
{"status": "open", "total": {"$gte": 100, "$lt": 1000}, "tags": {"$all": ["priority", "eu"]}, "customer.country": {"$in": ["DE", "FR"]}, "$or": [{"rush": true}, {"due": {"$within": "48h"}}]}
```

## Operators by group

| Group | Operators |
|-------|-----------|
| Comparison | `$eq`, `$ne`, `$gt`, `$gte`, `$lt`, `$lte`, `$in`, `$nin` |
| Presence and type | `$exists`, `$type` |
| Text | `$regex` with `$options`, `$startsWith`, `$endsWith`, `$contains`, top-level `$text` |
| Arrays | `$all`, `$size`, `$elemMatch` |
| Numbers | `$mod` |
| Time | `$within: "24h"` (timestamp is within the last duration) |
| Geo | `$near`, `$nearSphere`, `$geoWithin`, `$geoIntersects` |
| Logic | `$and`, `$or`, `$nor`, `$not`, `$expr`, `$jsonSchema` |

Ranges compare only within the same type class: `{"age": {"$gt": "4"}}` never matches a number.

## Arrays

`{"tags": "x"}` matches when `tags` is `"x"` or contains `"x"`. `{"items.price": {"$gt": 10}}` matches when any item's price exceeds 10. To require one element to satisfy several conditions at once use `$elemMatch`:

```json
{"items": {"$elemMatch": {"sku": "a", "qty": {"$gte": 2}}}}
```

## Null and missing

`{"email": null}` matches documents where `email` is null **or absent**. Use `{"email": {"$exists": true}}` or `{"email": {"$type": "text"}}` to distinguish.

## Text

```json
{"$text": "trail \"running shoe\" -cheap"}
```

Words are terms (lower-cased, lightly stemmed, stop words dropped), quoted words form a phrase, `-word` excludes. All terms must match. With a text index the planner ranks by BM25 and adds `_score`; sort with `{"$score": -1}`.

## Expressions

`$expr` evaluates an [expression](@/reference/expressions.html) against the document and matches when it is truthy:

```json
{"$expr": {"$gt": ["$spent", {"$multiply": ["$budget", 0.9]}]}}
```

## Examples

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"find": "orders", "filter": {"status": {"$in": ["open", "paid"]}, "lines": {"$elemMatch": {"sku": "a", "qty": {"$gte": 2}}}, "placedAt": {"$within": "7d"}}}'
```
```cli
mmdb exec ./data '{"count": "orders", "filter": {"customer.country": "DE", "total": {"$gte": 100}}}'
```
```js
await db.collection("orders").find({ status: { $in: ["open", "paid"] }, placedAt: { $within: "7d" } });
```
:::

The complete operator table is in the [filter reference](@/reference/filter-operators.html).
