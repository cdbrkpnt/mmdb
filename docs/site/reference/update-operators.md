---
title: Update operators
section: reference
order: 3
summary: Operators accepted in patch.
---

| Operator | Effect |
|----------|--------|
| `$set: {path: value}` | set; an expression document is evaluated first |
| `$setOnInsert` | only when an upsert creates the document |
| `$unset: {path: ""}` | remove |
| `$inc`, `$mul` | add to or multiply a number (missing counts as 0) |
| `$min`, `$max` | replace if lower / higher |
| `$rename: {old: "new"}` | move |
| `$currentDate: {path: true}` | set the current timestamp |
| `$push: {path: v \| {"$each", "$position", "$slice", "$sort"}}` | append |
| `$addToSet` | append values not already present |
| `$pop: {path: 1 \| -1}` | remove last / first |
| `$pull: {path: value \| condition}` | remove matching elements |
| `$pullAll: {path: [...]}` | remove listed values |
| `$bit` | not implemented |

`_id` cannot be modified. A `patch` without operators replaces the whole document. On mergeable collections: `$inc` becomes a counter op, `$addToSet`/`$pull value`/`$pullAll` set ops, `$unset` an unset, everything else a last-writer-wins set.
