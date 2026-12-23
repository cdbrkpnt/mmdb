---
title: Maintenance, TTL and retention
section: operations
order: 8
summary: What the periodic maintenance pass does and how to tune expiry and log retention.
---

The server runs `maintenance` every 60 seconds; `mmdb maintenance ./data` or `{"maintenance": true}` runs it on demand. One pass:

| Step | Effect | Reported as |
|------|--------|-------------|
| TTL sweep | deletes documents whose `ttl` timestamp plus `after` has passed, and key-value items past `_expires` | `expired` |
| Time-series retention | deletes points older than the collection's `retention` | `retentionDeleted` |
| Change-log trim | removes entries older than the change-log retention (24 h) | `changesTrimmed` |
| Operation-log trim | removes CRDT operations older than 30 days | `oplogTrimmed` |
| Blob garbage collection | removes blobs with zero references that are older than an hour | `blobsRemoved` |

Each step works in bounded batches so a backlog is drained over several passes.

## Compaction and history

Compaction runs in the background when enough segments accumulate. It merges segments, drops versions older than each collection's `history` window (keeping the newest) and removes tombstones. Long history windows cost space proportional to the update rate.

## Tuning

- Keep `history` short on high-churn collections (`"1h"`), long on records you audit.
- Prefer `ttl` and `retention` to application-side delete jobs: they run in bulk and never block.
- Watch `mmdb_segments_l0` and `mmdb_wal_bytes` after bursts.
- `mmdb verify` on a schedule catches disk corruption early.
