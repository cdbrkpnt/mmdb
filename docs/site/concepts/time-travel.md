---
title: Time travel
section: concepts
order: 6
summary: Read any collection as it was at an instant, list a document's versions, and diff two moments.
---

The storage kernel keeps old versions of every key inside each collection's **history window** (7 days by default, set with the `history` option, `0` to keep only the latest). Within the window, three things are available:

| Request | Result |
|---------|--------|
| any read with `"asOf": t` | the data as it was at `t` (RFC 3339, `{"$date"}`, `"now"`, or a raw HLC integer) |
| `{"history": coll, "id": id, "limit": n}` | versions newest first; `doc: null` marks a deletion |
| `{"diff": coll, "id": id, "from": t, "to": t}` | the two versions and a flat list of path changes |

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"find": "orders", "filter": {"status": "open"}, "asOf": "2026-12-20T10:00:00Z"}'
curl -s -XPOST localhost:7777/v1/db -d '{"history": "orders", "id": "o-17", "limit": 20}'
curl -s -XPOST localhost:7777/v1/db -d '{"diff": "orders", "id": "o-17", "from": "2026-12-01T00:00:00Z", "to": "now"}'
```
```cli
mmdb exec ./data '{"findOne": "orders", "filter": {"_id": "o-17"}, "asOf": "2026-12-20T10:00:00Z"}'
```
```js
const before = await db.collection("orders").find({ status: "open" }, { asOf: "2026-12-20T10:00:00Z" });
const versions = await db.collection("orders").history("o-17", 20);
const { changes } = await db.execute({ diff: "orders", id: "o-17", from: "2026-12-01T00:00:00Z", to: "now" });
```
:::

```json
{"changes": [{"path": "status", "from": "open", "to": "shipped", "kind": "changed"}, {"path": "shippedAt", "to": {"$date": "2026-12-21T08:00:00Z"}, "kind": "added"}]}
```

## Rules

- An `asOf` request is read-only.
- `asOf` earlier than the history window answers `410 snapshot_too_old`.
- Indexes are versioned with their collections, so an `asOf` query can still use them.
- Compaction drops versions older than the window; the newest version is always kept.
- A Raft follower that caught up from a snapshot holds history only from the snapshot forward.
- Point-in-time restore (`mmdb restore --until`) builds a fresh store from one instant; it is the tool for "the database as of Tuesday" when you need a whole new copy rather than a query.
