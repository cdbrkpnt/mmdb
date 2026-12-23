---
title: Keys and ids
section: concepts
order: 4
summary: How documents are identified and ordered, and what to choose as an _id.
---

Every document has an `_id`. Any value type works: text, integers, UUIDs, arrays, even maps. If an inserted document has none, mmdb assigns a UUIDv7 rendered as text; UUIDv7 sorts by creation time, so new documents land at the end of the key space and inserts stay sequential.

## Ordering

Keys are encoded memcomparably, so documents are physically ordered by `_id` value order. A range filter on `_id` becomes a key range scan, and `scan` in key-value mode walks that order. Time-series collections exploit this by giving points an `_id` of `[timestamp, uuid]`.

## Key-value mode

A collection created with `key: "bytes"` (or by the first `put`) stores one document per key: `{"_id": key, "value": ..., "_expires"?: timestamp}`. Keys are usually text; `scan` takes `from` (inclusive) and `to` (exclusive) bounds in key order.

## Uniqueness

`_id` is unique by construction. Other uniqueness is enforced with a unique path index; a violation answers `409 duplicate` with the index name and the value.

## References

A `{"$ref": {"coll": "users", "id": "u1"}}` value points at a document by collection and `_id`. The engine maintains a reverse adjacency index for every ref, which is what `$traverse` uses to walk inbound edges. A ref to a missing document is allowed; traversal simply finds nothing there.

## Ids over HTTP and in the router

In REST paths (`/v1/collections/users/docs/{id}`) an id is parsed as JSON when it is an integer, object, array or boolean, and taken as text otherwise. The sharding router places documents by a hash of the encoded `_id`, which is why it assigns ids itself when an insert omits them.
