---
title: Extended JSON
section: reference
order: 6
summary: Wire forms for the types JSON lacks.
---

| Wire form | Type | Notes |
|-----------|------|-------|
| `{"$date": "2026-12-22T10:00:00Z"}` | timestamp | nanosecond precision; a number is milliseconds; aliases `$ts`, `$timestamp` |
| `{"$duration": "1h30m"}` | duration | units `ns us ms s m h d w`; a number is nanoseconds |
| `{"$uuid": "..."}` | uuid | |
| `{"$bytes": "AQID"}` | bytes | base64; alias `$binary` |
| `{"$ref": {"coll": "users", "id": "u1"}}` | ref | `collection` accepted for `coll` |
| `{"$vector": [0.1, 0.2]}` | vector | 32-bit floats; plain numeric arrays accepted on input |
| `{"$geo": GeoJSON}` | geo | Point, LineString, Polygon (outer ring) |
| `{"$blob": {"hash", "len"}}` | blob | reference into the blob store |
| `{"$float": "NaN"}` | float | only emitted for non-finite floats |

Integral JSON numbers within 64 bits become `int`; others `float`. Output always uses these forms, timestamps in UTC with the fewest fractional digits that preserve the value. Maps are stored with sorted keys.
