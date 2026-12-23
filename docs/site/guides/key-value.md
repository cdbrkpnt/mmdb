---
title: Key-value and TTL
section: guides
order: 11
summary: Fast get, put, delete and range scans with per-item expiry.
---

A key-value collection stores one document per key: `{"_id": key, "value": ..., "_expires"?: timestamp}`. The first `put` creates it in bytes key mode.

:::tabs
```curl
curl -s -XPUT 'localhost:7777/v1/kv/sessions/abc?ttl=30m' -d '{"uid": "u1", "roles": ["admin"]}'
curl -s localhost:7777/v1/kv/sessions/abc
curl -s 'localhost:7777/v1/kv/sessions?from=a&to=b&limit=100'
curl -s -XDELETE localhost:7777/v1/kv/sessions/abc
```
```cli
mmdb exec ./data '{"put": "sessions", "key": "abc", "value": {"uid": "u1"}, "ttl": "30m"}'
mmdb exec ./data '{"get": "sessions", "key": "abc"}'
mmdb exec ./data '{"scan": "sessions", "from": "a", "to": "b", "limit": 100}'
```
```js
await db.kv.put("sessions", "abc", { uid: "u1" }, "30m");
const v = await db.kv.get("sessions", "abc");
const items = await db.kv.scan("sessions", { from: "a", to: "b", limit: 100 });
await db.kv.del("sessions", "abc");
```
:::

- `ttl` is a duration string, a `$duration` or seconds. Expired items read as `null` immediately and are removed by maintenance.
- `scan` walks key order with an inclusive `from` and exclusive `to`; `reverse` flips it.
- Keys can be any value; text is the usual choice.

## Collection-level TTL

For documents rather than key-value items, give the collection a `ttl` option: `{"ttl": {"path": "createdAt", "after": "90d"}}`. Documents expire when the timestamp at `path` plus `after` has passed.

## Counters

Key-value entries are documents, so `$inc` works on them through `update` with `{"_id": key}` as the filter. For contended counters across replicas, use a mergeable collection and `$inc`.
