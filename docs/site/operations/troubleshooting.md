---
title: Troubleshooting
section: operations
order: 9
summary: Common messages and what to do about them.
---

| Symptom | Cause | Fix |
|---------|-------|-----|
| `store is locked by another process` | another process has the directory open | stop it, or point this one at another store |
| `format 1 file ... rebuild the store` | a segment written by an older kernel format | export with the old binary, import with the new one, or restore from a backup made after upgrading |
| `409 conflict` after retries | heavy contention on one document under snapshot isolation | batch updates, use `$inc` instead of read-modify-write, or make the collection mergeable |
| `410 snapshot_too_old` | `asOf` earlier than the history window | lengthen `history` or use a point-in-time restore from a backup |
| `503 read_only` with `leader` | the node is a Raft follower | send writes to the leader named in the response |
| `403 forbidden` | the token's roles do not allow the op on the collection | check the auth file; admin ops need `admin` |
| `501 unsupported` from the router | the operation needs a single shard | address a shard directly |
| `validation` on insert | document fails the collection schema, a vector has the wrong dimension, or a time-series point lacks its time field | fix the document or the schema |
| `wasm function exceeded its fuel budget` | the function loops or works too hard | raise `fuel` on `createFunction` or simplify the function |
| Slow full scans | queries without usable indexes | run with `explain: true`, add a path index, or restrict with `_id` ranges |
| Memory grows with vector collections | HNSW indexes live in memory | expect about 4 bytes per dimension per vector plus links; shard or reduce dimensions |

## Collecting diagnostics

```sh
mmdb stats ./data
mmdb verify ./data
curl -s localhost:7777/metrics
MMDB_LOG=1 mmdb serve ./data
```

## Recovering from a crash

Just start again: the write-ahead log is replayed and a torn tail truncated. If a segment is damaged (`verify` reports FAILED), restore it from a backup or let a Raft peer resync the node.
