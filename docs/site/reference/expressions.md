---
title: Expression operators
section: reference
order: 4
summary: Expressions used in $expr, projections, $addFields, accumulators and stage arguments.
---

- `"$path"` reads a field (maps over arrays); `"$$ROOT"`, `"$$CURRENT"`, `"$$NOW"`, `"$$var"`, `"$$var.path"`.
- `{"$literal": v}` is a literal; a single-`$`-key document is an operator; other documents and arrays evaluate element-wise.

| Group | Operators |
|-------|-----------|
| Arithmetic | `$add` (numbers, or timestamp plus duration or milliseconds), `$subtract` (timestamps give a duration), `$multiply`, `$divide`, `$mod`, `$abs`, `$floor`, `$ceil`, `$round [x, places]`, `$trunc`, `$sqrt`, `$pow`, `$exp`, `$ln`, `$log10`, `$max`, `$min`, `$sum`, `$avg` |
| Comparison | `$eq`, `$ne`, `$gt`, `$gte`, `$lt`, `$lte`, `$cmp` |
| Boolean | `$and`, `$or`, `$not`, `$cond`, `$ifNull`, `$switch` |
| Text | `$concat`, `$toLower`, `$toUpper`, `$trim`, `$strLenCP`, `$substr`/`$substrCP`, `$split`, `$indexOfCP`, `$regexMatch {input, regex, options}` |
| Conversion | `$toString`, `$toInt`, `$toDouble`, `$toBool`, `$toDate`, `$type`, `$isArray`, `$isNumber` |
| Arrays | `$size`, `$arrayElemAt`, `$first`, `$last`, `$in`, `$concatArrays`, `$setUnion`, `$setIntersection`, `$setDifference`, `$slice`, `$reverseArray`, `$filter`, `$map`, `$reduce`, `$range`, `$zip` |
| Objects | `$objectToArray`, `$arrayToObject`, `$mergeObjects`, `$getField` |
| Dates | `$year`, `$month`, `$dayOfMonth`, `$hour`, `$minute`, `$second`, `$millisecond`, `$dayOfWeek`, `$dateTrunc {date, unit, binSize}`, `$dateAdd`/`$dateSubtract {startDate, unit, amount}`, `$dateDiff {startDate, endDate, unit}`, `$dateToString {date}` |
| Vectors | `$vectorDistance [a, b, metric]`, `$cosineSimilarity`, `$dotProduct` |
| Other | `$rand` |

Date units: `millisecond second minute hour day week month quarter year` or a duration string such as `"90m"`.
