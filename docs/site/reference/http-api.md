---
title: HTTP API
section: reference
order: 7
summary: Every route the server exposes.
---

Base: `http://host:7777`. Bodies are JSON; a `Content-Type` header is optional. Request bodies are limited to 64 MiB. CORS is permissive. With authentication configured, every route except `/healthz`, the console, the docs and the public auth routes requires `Authorization: Bearer <token>`.

| Method and path | Body or query | Does |
|-----------------|---------------|------|
| `GET /healthz` | | `{"ok", "version"}` |
| `GET /` | | redirect to `/ui/` |
| `GET /ui/`, `/ui/*` | | the console |
| `GET /docs/`, `/docs/*` (v0.2) | | this documentation |
| `GET /v1/stats` | | engine counters, including `ai.askProviders` |
| `GET /v1/cluster/status` | | standalone or Raft member: leader, role, log indexes, peers |
| `GET /v1/ai/providers`, `PUT /v1/ai/providers/:id`, `DELETE /v1/ai/providers/:id`, `POST /v1/ai/providers/default` | admin | manage the language-model providers used by `ask`, applied live |
| `GET /metrics` | | OpenMetrics |
| `POST /v1/db` | request document | the universal entry point |
| `GET /v1/collections` | `?db=` | `listCollections` |
| `POST /v1/collections/{coll}/docs` | document or array | `insert` |
| `GET /v1/collections/{coll}/docs` | `?filter=&sort=&project=&limit=&skip=&asOf=` | `find` |
| `GET /v1/collections/{coll}/docs/{id}` | `?asOf=` | `findOne` |
| `PUT /v1/collections/{coll}/docs/{id}` | document | `replace` |
| `PATCH /v1/collections/{coll}/docs/{id}` | operators, `?upsert=true` | `updateOne` with `returnDocs` |
| `DELETE /v1/collections/{coll}/docs/{id}` | | `deleteOne` |
| `GET /v1/kv/{coll}` | `?from=&to=&limit=&reverse=` | `scan` |
| `GET`/`PUT`/`DELETE /v1/kv/{coll}/{key}` | value, `?ttl=` | `get` / `put` / `del` |
| `POST /v1/blobs` | raw bytes | store a blob |
| `GET /v1/blobs/{hash}` | | stream a blob |
| `GET /v1/changes` | `?since=&collection=&limit=` | Server-Sent Events |
| `POST /v1/live/{name}` | request or `{request, persist}` | SSE snapshot then deltas |
| `GET /v1/sync/clock`, `POST /v1/sync/pull`, `POST /v1/sync/push` | | sync protocol |
| `GET /v1/auth/status`, `POST /v1/auth/setup`, `POST /v1/auth/login`, `POST /v1/auth/logout`, `GET /v1/auth/me` (v0.2) | | sessions |
| `GET`/`POST /v1/auth/users`, `PUT`/`DELETE /v1/auth/users/{name}` (v0.2) | | user management |
| `GET /v1/router/topology` | | router only |

Errors: `{"error": {"code", "message", "status"}}` with a matching HTTP status; see [Errors](errors.html). Followers add `"leader"` and an `X-Mmdb-Leader` header on 503.

`MMDB_LOG=1` logs one line per request.
