---
title: Your first documents
section: getting-started
order: 3
summary: Insert, query, update and time-travel in five minutes with curl.
---

Every operation is a JSON request document sent to `POST /v1/db`. No `Content-Type` header is needed.

## Insert

```sh
curl -s -XPOST localhost:7777/v1/db -d '{
  "insert": "users",
  "docs": [
    {"_id": "u1", "name": "Ada", "age": 36, "tags": ["math", "eng"], "addr": {"city": "London"}},
    {"_id": "u2", "name": "Grace", "age": 45, "tags": ["navy", "eng"]},
    {"name": "Linus", "age": 28, "tags": ["os"]}
  ]
}'
```

```json
{"ids": ["u1", "u2", "0193c2f4-8b1e-7c1f-9a8e-3d2a1f0b6c55"], "inserted": 3}
```

The collection was created on first insert. A document without `_id` received a UUIDv7.

## Find

```sh
curl -s -XPOST localhost:7777/v1/db -d '{"find": "users", "filter": {"tags": "eng", "age": {"$gte": 30}}, "sort": {"age": -1}, "project": {"name": 1, "age": 1}}'
```

```json
{"docs": [{"_id": "u2", "age": 45, "name": "Grace"}, {"_id": "u1", "age": 36, "name": "Ada"}]}
```

`tags: "eng"` matches documents whose array contains the value. Filters, projections and sort are described in the [guides](@/guides/filters.html).

## Update

```sh
curl -s -XPOST localhost:7777/v1/db -d '{"update": "users", "filter": {"_id": "u1"}, "patch": {"$inc": {"visits": 1}, "$set": {"addr.country": "UK"}}}'
```

The update operators go in `patch`, because `update` names the collection.

## Aggregate

```sh
curl -s -XPOST localhost:7777/v1/db -d '{"aggregate": "users", "pipeline": [
  {"$unwind": "$tags"},
  {"$group": {"_id": "$tags", "people": {"$push": "$name"}, "avgAge": {"$avg": "$age"}}},
  {"$sort": {"_id": 1}}
]}'
```

## Time travel

```sh
T1=$(date -u +%Y-%m-%dT%H:%M:%SZ)
curl -s -XPOST localhost:7777/v1/db -d '{"update": "users", "filter": {"_id": "u1"}, "patch": {"$set": {"age": 37}}}' >/dev/null
curl -s -XPOST localhost:7777/v1/db -d "{\"findOne\": \"users\", \"filter\": {\"_id\": \"u1\"}, \"asOf\": \"$T1\"}"
curl -s -XPOST localhost:7777/v1/db -d '{"history": "users", "id": "u1"}'
```

The first read returns the age before the update; `history` lists every retained version.

## Watch changes

```sh
curl -N 'localhost:7777/v1/changes?since=0&collection=users'
```

Leave it running and insert in another terminal: the events arrive as Server-Sent Events.

## Next

- Do the same from the [CLI](cli.html) or the [JavaScript client](js-client.html).
- Open the [web console](web-console.html) to browse what you created.
