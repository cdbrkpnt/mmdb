---
title: Documents and extended JSON
section: concepts
order: 1
summary: The value types mmdb stores, how they travel as JSON, and how paths address them.
---

A document is a map from field names to values with a required `_id`. Values form a closed type system, and every value has a JSON form.

## Types

| Type | JSON form | Notes |
|------|-----------|-------|
| `null`, `bool`, `int`, `float`, `text` | plain JSON | integral numbers within 64 bits are `int`, others `float` |
| `timestamp` | `{"$date": "2026-12-22T10:00:00Z"}` | nanosecond precision, always rendered in UTC; a number is milliseconds since the epoch; aliases `$ts`, `$timestamp` |
| `duration` | `{"$duration": "1h30m"}` | units `ns us ms s m h d w`; a bare number is nanoseconds |
| `uuid` | `{"$uuid": "6ba7b810-..."}` | |
| `bytes` | `{"$bytes": "AQID"}` | base64; alias `$binary` |
| `ref` | `{"$ref": {"coll": "users", "id": "u1"}}` | a typed pointer; every ref is a graph edge |
| `vector` | `{"$vector": [0.1, 0.2]}` | 32-bit floats; a plain numeric array is accepted where a vector is expected |
| `geo` | `{"$geo": {"type": "Point", "coordinates": [lon, lat]}}` | GeoJSON Point, LineString, Polygon (outer ring) |
| `blob` | `{"$blob": {"hash": "<64 hex>", "len": 123}}` | reference into the blob store |
| `array`, `map` | plain JSON | maps keep keys sorted; two documents with the same content have the same encoding |

```json
{
  "_id": "p-100",
  "title": "Trail shoe",
  "price": 89.5,
  "listedAt": {"$date": "2026-12-20T10:15:00Z"},
  "supplier": {"$ref": {"coll": "suppliers", "id": "s-7"}},
  "embedding": {"$vector": [0.12, 0.88, 0.05]},
  "warehouse": {"$geo": {"type": "Point", "coordinates": [77.59, 12.97]}},
  "photo": {"$blob": {"hash": "caa434...92c8", "len": 48213}},
  "tags": ["trail", "running"]
}
```

## Paths

Paths are dotted: `addr.city`, `items.0.sku` or `items[0].sku`. In filters, a field segment that meets an array descends into every element, so `tags: "trail"` matches a document whose `tags` contains `"trail"`, and `items.sku: "a"` matches if any item has that sku. In expressions, `"$items.sku"` maps over the array and yields an array.

## Ordering across types

When values of different types are compared or sorted, they order by type class: `null < bool < numbers < text < bytes < timestamp < duration < uuid < ref < array < map < vector < geo < blob`. Integers and floats compare numerically with each other. Range operators (`$gt` and friends) only match within the same class, so `{"age": {"$gt": "4"}}` never matches a number.

## Storage encoding

On disk a document is a 4-byte shape id followed by MCV, a compact binary tree with per-node offset tables. Readers can jump to a field without decoding its siblings, which is what lets `find` with a projection decode only the fields it needs. Keys use a memcomparable encoding so that byte order equals value order; that is why range scans by `_id` or by an indexed value are plain prefix scans in the kernel.
