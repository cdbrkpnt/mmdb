---
title: Live pipelines and change streams
section: guides
order: 13
summary: Tail committed changes, or subscribe to a query and receive deltas as results change.
---

## Change streams

:::tabs
```curl
curl -N 'localhost:7777/v1/changes?since=0&collection=orders'
# event: change
# id: 7364349513064484864
# data: {"ts": 7364349513064484864, "time": {"$date": "..."}, "collection": "orders", "id": "o1", "op": "insert", "doc": {...}}
curl -s -XPOST localhost:7777/v1/db -d '{"changes": true, "since": 7364349513064484864, "collection": "orders", "limit": 100}'
```
```cli
mmdb exec ./data '{"changes": true, "since": 0, "limit": 20}'
```
```js
const stop = db.changes(null, (change) => render(change), "orders");   // null = from now
// later: stop();
```
:::

`since` is a resume token (the `ts` of the last change you saw) or an RFC 3339 time; omitted over HTTP means only new changes. The log is retained for 24 hours.

## Live pipelines

A live pipeline is a named `find` or `aggregate` whose result the engine keeps current.

:::tabs
```curl
curl -N -XPOST localhost:7777/v1/live/open-orders -d '{"find": "orders", "filter": {"status": "open"}, "sort": {"placedAt": -1}}'
# event: snapshot   data: {"name": "open-orders", "docs": [...]}
# event: delta      data: {"kind": "add" | "change" | "remove", "key": "...", "doc": {...}}
curl -s -XPOST localhost:7777/v1/db -d '{"live": "list"}'
curl -s -XPOST localhost:7777/v1/db -d '{"live": "drop", "name": "open-orders"}'
```
```cli
mmdb exec ./data '{"live": "create", "name": "open-orders", "request": {"find": "orders", "filter": {"status": "open"}}}'
mmdb exec ./data '{"live": "poll", "name": "open-orders"}'
```
```js
const stop = db.live("open-orders", { find: "orders", filter: { status: "open" } }, (event, data) => {
  if (event === "snapshot") setRows(data.docs);
  else applyDelta(data);          // {kind, key, doc}
});
```
:::

- Deltas are keyed by `_id` (or a hash of the document for grouped results).
- `persist: true` also writes the current result to a collection, giving you a materialized view.
- Live pipelines survive restarts; the result always equals a fresh evaluation of the request.

## Patterns

- Dashboards: one live aggregate per tile.
- Alerts: a live `find` with the alert condition; a delta of kind `add` is the alert.
- Denormalised read models: `persist: true` and read the collection with ordinary queries.
