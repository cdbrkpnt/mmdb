---
title: Geospatial queries
section: guides
order: 9
summary: Store points and polygons, index them with geohash cells, and query by distance or containment.
---

## Store geometry

Geometry can be written as `{"$geo": GeoJSON}`, as a GeoJSON object, as `[lon, lat]` or as `{"lon", "lat"}`:

```json
{"_id": "blr", "name": "Bengaluru office", "loc": {"$geo": {"type": "Point", "coordinates": [77.59, 12.97]}}}
```

Longitude comes first, as in GeoJSON.

## Index

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"createIndex": "places", "index": {"kind": "geo", "path": "loc"}}'
```
```cli
mmdb exec ./data '{"createIndex": "places", "index": {"keys": {"loc": "2dsphere"}}}'
```
```js
await db.collection("places").createIndex({ kind: "geo", path: "loc" });
```
:::

Points are indexed by their geohash cell at precision 7 (about 150 m); polygons and lines are covered by up to 64 cells. Queries cover their circle or bounding box with cells, prefix-scan them, then verify every candidate exactly. `explain` reports `geo index <name>`.

## Query

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"find": "places", "filter": {"loc": {"$near": {"point": [77.6, 12.98], "maxDistance": 20000}}}, "limit": 10}'
curl -s -XPOST localhost:7777/v1/db -d '{"find": "places", "filter": {"loc": {"$geoWithin": {"$box": [[77.4, 12.8], [77.8, 13.1]]}}}}'
curl -s -XPOST localhost:7777/v1/db -d '{"aggregate": "places", "pipeline": [{"$geoNear": {"near": [77.6, 12.98], "distanceField": "metres", "maxDistance": "25km", "key": "loc"}}, {"$limit": 5}]}'
```
```cli
mmdb exec ./data '{"find": "places", "filter": {"loc": {"$near": {"point": [77.6, 12.98], "maxDistance": 20000}}}}'
```
```js
const near = await db.collection("places").find({ loc: { $near: { point: [77.6, 12.98], maxDistance: 20000 } } }, { limit: 10 });
```
:::

- `$near` and `$nearSphere` take `point` (or `$geometry`), `maxDistance` and `minDistance` in metres; results come back nearest first. Without `maxDistance`, the index widens rings of neighbouring cells until enough candidates are found.
- `$geoWithin` takes `$geometry` (a polygon), `$box`, `$center` (metres) or `$centerSphere` (radians).
- `$geoIntersects` performs a bounding-box test (exact for points).
- `$geoNear` is the pipeline form and adds a distance field.

Distances use the haversine formula on a sphere of radius 6,371,008.8 m. Polygons are matched by the even-odd rule on the lon/lat plane and polygon distance uses the centroid.
