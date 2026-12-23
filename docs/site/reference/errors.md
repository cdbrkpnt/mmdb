---
title: Error codes
section: reference
order: 10
summary: Codes, HTTP statuses and meanings.
---

| code | status | meaning |
|------|--------|---------|
| `bad_request` | 400 | malformed request |
| `validation` | 400 | schema, vector dimension or time-series constraint failed |
| `type` | 400 | bad extended JSON or path |
| `not_found`, `no_collection`, `no_index`, `blob_not_found` | 404 | |
| `invalid_credentials` (v0.2) | 401 | login failed |
| `forbidden` | 403 | role does not allow the operation |
| `duplicate` | 409 | unique index or `_id` violation |
| `conflict` | 409 | write-write or serializable conflict after retries |
| `collection_exists` | 409 | |
| `snapshot_too_old` | 410 | `asOf` outside the history window |
| `unsupported` | 501 | not implemented |
| `read_only` | 503 | Raft follower; body carries `leader` |
| `kernel`, `error` | 500 | storage or internal failure |

Errors are `{"error": {"code", "message", "status", ...}}`. The MongoDB listener maps them to Mongo codes (11000 duplicate, 26 namespace not found, 112 write conflict, 121 validation, 13 unauthorized, 18 authentication failed, 43 cursor not found).
