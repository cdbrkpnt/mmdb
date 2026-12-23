---
title: Request operations
section: reference
order: 1
summary: Every request document the engine accepts, with its response shape.
---

Every operation is a JSON document whose first recognised key names the operation. The same documents are accepted by `POST /v1/db`, `mmdb exec`, `mmdb shell` and the client's `execute()`.

## Options on every data request

| Key | Meaning |
|-----|---------|
| `db` | database for unqualified collection names (v0.2) |
| `asOf` | read at an instant: RFC 3339, `{"$date"}`, `"now"` or an HLC integer; the request becomes read-only |
| `isolation` | `"snapshot"` (default) or `"serializable"` |
| `explain` | with `find`, `count`, `aggregate`: return the plan |

## Documents

| Request | Response |
|---------|----------|
| `{"insert": coll, "docs": [...]}` or `"doc": {...}` | `{"inserted", "ids"}` |
| `{"find": coll, "filter", "project", "sort", "limit", "skip"}` | `{"docs"}` |
| `{"findOne": coll, "filter", "project", "sort"}` | `{"doc"}` |
| `{"update": coll, "filter", "patch", "upsert", "multi", "returnDocs"}` | `{"matched", "modified", "upsertedId"?, "docs"?}` |
| `{"updateOne": coll, ...}` | same, `multi` false |
| `{"replace": coll, "id", "doc"}` | `{"ok", "id"}` |
| `{"delete": coll, "filter", "multi"}` / `{"deleteOne": ...}` | `{"deleted"}` |
| `{"count": coll, "filter"}` | `{"count"}` |
| `{"aggregate": coll \| null, "pipeline", "let"}` | `{"docs"}` |

## Key-value

| Request | Response |
|---------|----------|
| `{"get": coll, "key"}` | `{"key", "value"}` |
| `{"put": coll, "key", "value", "ttl"}` | `{"ok", "key"}` |
| `{"del": coll, "key"}` | `{"deleted"}` |
| `{"scan": coll, "from", "to", "limit", "reverse"}` | `{"items": [{"key", "value"}]}` |

## Collections, databases and indexes

| Request | Response |
|---------|----------|
| `{"createCollection": name, "options"}` | `{"collection"}` |
| `{"dropCollection": name}` | `{"ok"}` |
| `{"listCollections": true, "db"?}` | `{"collections"}` |
| `{"listDatabases": true, "includeSystem"?}` (v0.2) | `{"databases": [{"name", "collections", "documents"}]}` |
| `{"createDatabase": name}` / `{"dropDatabase": name}` (v0.2) | `{"ok"}` / `{"dropped"}` |
| `{"createIndex": coll, "index"}` | `{"index"}` |
| `{"dropIndex": coll, "name"}` | `{"ok"}` |
| `{"listIndexes": coll}` | `{"indexes"}` |
| `{"shapes": coll}` | `{"collection", "documents", "shapes", "paths"}` |
| `{"timeseries": "stats", "collection"}` | time-series statistics |

## Time travel and changes

| Request | Response |
|---------|----------|
| `{"history": coll, "id", "limit"}` | `{"versions": [{"ts", "time", "doc"}]}` |
| `{"diff": coll, "id", "from", "to"}` | `{"from", "to", "changes"}` |
| `{"changes": true, "since", "collection", "limit"}` | `{"changes", "next"}` |
| `{"live": "create" \| "poll" \| "snapshot" \| "list" \| "drop", "name", "request", "persist"}` | see [Live pipelines](@/guides/live-and-changes.html) |

## Sync

| Request | Response |
|---------|----------|
| `{"sync": "clock"}` | `{"clock"}` |
| `{"sync": "pull", "since", "collections", "filter", "limit"}` | `{"ops", "clock"}` |
| `{"sync": "push", "ops"}` | `{"applied", "clock"}` |

## Functions and triggers

| Request | Response |
|---------|----------|
| `{"createFunction": name, "wasm", "fuel", "memoryBytes"}` | `{"function"}` |
| `{"dropFunction": name}` / `{"listFunctions": true}` / `{"callFunction": name, "input"}` | `{"ok"}` / `{"functions"}` / `{"output"}` |
| `{"createTrigger": name, "collection", "function", "on"}` | `{"trigger"}` |
| `{"dropTrigger": name}` / `{"listTriggers": true}` / `{"runTriggers": true, "since"}` | `{"ok"}` / `{"triggers"}` / `{"last", "fired"}` |

## AI and agents

| Request | Response |
|---------|----------|
| `{"ask": question, "db", "collections"?, "maxSteps"? (6), "readonly"? (true), "asOf"?}` | `{"answer", "steps": [{"request", "result_summary", "elapsed_ms"}], "model", "usage"}` |
| `{"embed": [text, ...]}` | `{"vectors", "dims", "provider"}` |
| `{"remember": {"text", "metadata"?, "id"?}, "db"}` | `{"id"}` (stored in `<db>.memories`) |
| `{"recall": {"query", "k"? (10), "filter"?, "recency"? ("30d")}, "db"}` | `{"memories": [{"_id", "text", "metadata", "createdAt", "score"}]}` |
| `{"forget": {"id"} \| {"filter"}, "db"}` | `{"deleted"}` |
| `{"createTrigger": name, "collection", "webhook": url, "on"}` | `{"trigger"}` (webhook alternative to `function`) |

Collection option `embed: {paths, into, provider?}` keeps a vector field current; see [Embeddings](../guides/embeddings.html). These operations need the AI crate and a configured provider; without one they fail with `unsupported`.

## Transactions and administration

| Request | Response |
|---------|----------|
| `{"transaction": [req, ...], "isolation"}` | `{"results", "ts"}` |
| `{"ping": true}` | `{"ok", "version", "actor"}` |
| `{"stats": true}` | engine counters |
| `{"verify": true}` | `{"ok", "report"}` |
| `{"maintenance": true}` | `{"expired", "retentionDeleted", "changesTrimmed", "oplogTrimmed", "blobsRemoved"}` |
