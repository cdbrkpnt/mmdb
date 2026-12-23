---
title: Filter operators
section: reference
order: 2
summary: The complete list of filter operators and their arguments.
---

| Operator | Meaning |
|----------|---------|
| `{path: value}` / `$eq` | equal, or an array at `path` contains `value`; `null` also matches a missing path |
| `$ne` | not `$eq` |
| `$gt`, `$gte`, `$lt`, `$lte` | ordered comparison within one type class |
| `$in: [...]`, `$nin: [...]` | any / none of the values equal; regex documents allowed inside `$in` |
| `$exists: bool` | path present or absent |
| `$type: name \| [names]` | `null bool int float text bytes timestamp duration uuid ref array map vector geo blob`; aliases `string number date object` |
| `$regex: pat`, `$options: "ims"` | regular expression on text |
| `$startsWith`, `$endsWith`, `$contains` | substring tests |
| `$all: [...]` | array contains every value |
| `$size: n` | array length |
| `$elemMatch: {...}` | some element matches the sub-filter or operator document |
| `$mod: [d, r]` | integer modulus |
| `$within: "24h"` | timestamp within the last duration |
| `$near`, `$nearSphere` | `{"point", "maxDistance", "minDistance"}` metres; nearest first |
| `$geoWithin` | `{"$geometry"}`, `{"$box"}`, `{"$center"}`, `{"$centerSphere"}` |
| `$geoIntersects` | `{"$geometry"}` |
| `$not: {...}` | negates an operator document at the path |

Top level: `$and`, `$or`, `$nor`, `$not`, `$expr`, `$text` (string or `{"$search"}`), `$jsonSchema`, `$comment`.

Text query syntax: words are terms, `"quoted words"` a phrase, `-word` an exclusion; all terms must match; `_score` is added when a text index ranks the result.
