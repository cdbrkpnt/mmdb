---
title: Limits and defaults
section: reference
order: 11
summary: Built-in sizes, windows and defaults.
---

| Item | Value |
|------|-------|
| Request body (HTTP) | 64 MiB |
| Memtable | 64 MB (`--memtable-mb`) |
| Block cache | 128 MB (`--cache-mb`), minimum 16 MB |
| Segment block | 32 KB with a per-entry offset table |
| History window | 7 days per collection (`history`) |
| Change-log retention | 24 hours |
| Operation-log retention (sync) | 30 days |
| Maintenance interval | 60 seconds |
| `$traverse` max depth | 64 |
| `$search` default limit | 50 |
| `$knn` default k | 10 |
| HNSW parameters | M 16, efConstruction 200 |
| Geohash precision | 7 for points, up to 64 cells per polygon |
| WASM fuel / memory | 50,000,000 units / 64 MiB per call |
| Session idle / absolute expiry (v0.2) | 24 hours / 7 days |
| Raft election timeout / heartbeat | 150 to 300 ms / 50 ms |
| Raft `keep_tail` | 1000 entries |
| Mongo cursor batch | 101 first, 1000 after, 10-minute idle |
| Names | `[A-Za-z0-9_-]{1,64}` for databases and collections |
