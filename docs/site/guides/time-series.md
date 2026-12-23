---
title: Time series
section: guides
order: 10
summary: Time-ordered collections with retention, bucketed aggregation, downsampling and gap filling.
---

## Create a time-series collection

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"createCollection": "readings", "options": {"timeseries": {"timeField": "ts", "metaField": "sensor", "granularity": "seconds", "retention": "30d"}}}'
curl -s -XPOST localhost:7777/v1/db -d '{"insert": "readings", "docs": [{"ts": {"$date": "2026-12-22T10:00:00Z"}, "sensor": "s1", "temp": 21.5}, {"ts": {"$date": "2026-12-22T10:00:10Z"}, "sensor": "s1", "temp": 21.7}]}'
```
```cli
mmdb exec ./data '{"timeseries": "stats", "collection": "readings"}'
```
```js
await db.execute({ createCollection: "readings", options: { timeseries: { timeField: "ts", metaField: "sensor", granularity: "seconds", retention: "30d" } } });
await db.collection("readings").insert({ ts: { $date: new Date().toISOString() }, sensor: "s1", temp: 21.5 });
```
:::

- Every point must carry a timestamp at `timeField`; a point without `_id` gets `_id = [timestamp, uuid]`, so the collection is physically ordered by time.
- Any range on the time field becomes an `_id` range scan (`explain` shows `_id range (timeseries ts)`), so a window query reads only the window.
- `retention` deletes points older than the window during maintenance.
- `{"timeseries": "stats", "collection": c}` reports counts, the time range, approximate bytes, buckets and distinct series.

## Bucket and aggregate

```json
{"aggregate": "readings", "pipeline": [
  {"$match": {"ts": {"$gte": {"$date": "2026-12-22T00:00:00Z"}}, "sensor": "s1"}},
  {"$window": {"$timeBucket": {"path": "ts", "size": "1h", "partitionBy": "$sensor",
     "output": {"avg": {"$avg": "$temp"}, "max": {"$max": "$temp"}, "n": {"$count": {}}, "rate": {"$rate": "$counter"}},
     "fill": "linear"}}}
]}
```

Each output document has `bucket`, `partition` and the accumulators. `$rate` is (last minus first) divided by the bucket length in seconds. `fill` emits missing buckets between the first and last with `locf`, `linear`, `zero` or `null` values and marks them `filled: true`.

## Downsample

```json
{"$downsample": {"path": "ts", "size": "10m", "of": "$temp", "keep": ["avg", "min", "max", "count"], "partitionBy": "$sensor"}}
```

A shorthand over `$timeBucket` that produces one document per bucket with the kept statistics.

## Other window forms

`{"$window": {"$locf": {"path": "temp", "partitionBy": "$sensor", "sortBy": "ts"}}}` fills nulls forward; `$rank` and `$cumulativeSum` take `sortBy`, `partitionBy` and `as`.

Time-series collections cannot be mergeable. Dates in expressions: `$dateTrunc`, `$dateAdd`, `$dateDiff`, `$year` and friends.
