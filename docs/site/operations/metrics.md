---
title: Metrics and monitoring
section: operations
order: 3
summary: OpenMetrics output for Prometheus, the stats document, request logging and what to alert on.
---

`GET /metrics` returns OpenMetrics text:

```text
# TYPE mmdb_writes gauge
mmdb_writes 1024
mmdb_flushes 3
mmdb_compactions 1
mmdb_segments_l0 1
mmdb_segments_l1 2
mmdb_segment_bytes 18329984
mmdb_memtable_bytes 2048
mmdb_cache_hits 912
mmdb_cache_misses 41
mmdb_wal_bytes 65536
mmdb_open_snapshots 0
mmdb_collections 4
mmdb_indexes 2
mmdb_live_pipelines 1
mmdb_http_requests_total{route="/v1/db",status="200"} 1832
mmdb_http_request_duration_seconds_bucket{le="0.005"} 1700
mmdb_uptime_seconds 86400
```

Every numeric field of `{"stats": true}` is exported as a gauge, plus request counters by route and status and a latency histogram.

## Prometheus scrape

```text
scrape_configs:
  - job_name: mmdb
    static_configs: [{ targets: ["mmdb:7777"] }]
    authorization: { credentials: "<token>" }
```

## What to watch

| Signal | Meaning |
|--------|---------|
| `mmdb_segments_l0` rising | compaction cannot keep up; writes will be slowed |
| `mmdb_wal_bytes` large | the memtable has not flushed recently; expected right after a burst |
| `mmdb_cache_misses` / hits | cache too small for the working set |
| `mmdb_open_snapshots` stuck above zero | a long-running read or change stream pins old versions |
| 503 responses on `/v1/db` | this node is a read-only follower; check the leader |
| `mmdb_http_request_duration_seconds` p99 | end-to-end latency including JSON parsing |

## Logs

`MMDB_LOG=1` prints one line per request. Engine warnings (failed flush, compaction retry, trigger errors) go to stderr.

## Console

The Cluster view renders the same metrics as a table and shows read-only state, the leader and router topology.
