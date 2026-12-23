---
title: Update operators
section: guides
order: 3
summary: Change parts of a document with set, increment, array and rename operators, including upserts.
---

Operators go in the `patch` of `update`, `updateOne` and the REST `PATCH` route. Field names are paths; intermediate maps are created.

```json
{"$set": {"status": "shipped", "addr.city": "Berlin"},
 "$inc": {"visits": 1},
 "$push": {"log": {"$each": [{"at": {"$date": "2026-12-22T10:00:00Z"}, "msg": "shipped"}], "$slice": -50}},
 "$addToSet": {"tags": "eu"},
 "$unset": {"draft": ""},
 "$currentDate": {"updatedAt": true}}
```

| Operator | Effect |
|----------|--------|
| `$set` | set a value; an expression document is evaluated against the document first |
| `$setOnInsert` | only when an upsert creates the document |
| `$unset` | remove a field |
| `$inc`, `$mul` | arithmetic on numbers (missing counts as 0) |
| `$min`, `$max` | replace when lower or higher |
| `$rename` | move a field |
| `$currentDate` | set the current timestamp |
| `$push`, `$addToSet` | append (with `$each`, `$position`, `$slice`, `$sort`); `$addToSet` skips duplicates |
| `$pop` | remove the last (`1`) or first (`-1`) element |
| `$pull`, `$pullAll` | remove matching elements |

`_id` cannot be changed. `$bit` is not implemented.

## Computed set

```json
{"$set": {"total": {"$multiply": ["$price", "$qty"]}}}
```

## Upsert

An upsert seeds the new document from the filter's equality fields, applies the operators, then `$setOnInsert`:

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"updateOne": "counters", "filter": {"_id": "pageviews"}, "patch": {"$inc": {"n": 1}, "$setOnInsert": {"createdAt": {"$date": "2026-12-22T00:00:00Z"}}}, "upsert": true}'
```
```cli
mmdb exec ./data '{"updateOne": "counters", "filter": {"_id": "pageviews"}, "patch": {"$inc": {"n": 1}}, "upsert": true}'
```
```js
await db.collection("counters").updateOne({ _id: "pageviews" }, { $inc: { n: 1 } }, { upsert: true });
```
:::

## On mergeable collections

`$inc` becomes a counter operation, `$addToSet`/`$pull value`/`$pullAll` become set operations, `$unset` an unset, and every other operator a last-writer-wins set of the resulting value. See [Mergeable collections](@/concepts/mergeable-collections.html).
