---
title: Benchmark results
section: benchmarks
order: 1
summary: Measured throughput and latency of mmdb against SQLite on one laptop, with the second run after the read-path fixes.
---

Identical single-threaded workloads, one client, same process and machine: Intel Core i7-8565U, 8 cores, Linux 7.0. mmdb runs embedded and over loopback HTTP; SQLite is the bundled 3.4x build with WAL, a table of `id, user, score, doc` and FTS5 for text. `os-buffer` and `synchronous=NORMAL` acknowledge after the OS has the data; `fsync` and `FULL` wait for the disk. Reproduce with `cargo run --release -p mmdb-bench -- --scale 1`.

## Second run (after the read-path fixes)

| Workload | SQLite | mmdb embedded | mmdb HTTP |
|----------|-------:|--------------:|----------:|
| Insert 100k docs, batches of 1000, durable | 246,056/s | 86,677/s | |
| Insert 100k docs, batches of 1000, relaxed | 528,673/s | 114,052/s | 71,413/s |
| Point read by `_id` from the write buffer | 280,781/s (3 µs) | 204,047/s (4 µs) | 8,521/s |
| Point read by `_id` from disk segments | 281,587/s (3 µs) | 99,348/s (5 µs) | 7,809/s |
| Filtered query, no index (per query) | 9.2 ms | 69 ms | 80 ms |
| Filtered query with (user, score) index | 12,421/s (79 µs) | 3,421/s (284 µs) | 1,299/s |
| Update by `_id`, durable | 529/s | 533/s | |
| Update by `_id`, relaxed | 39,831/s (11 µs) | 56,545/s (16 µs) | 6,923/s |
| Group by user over 100k rows | 8.9 ms | 283 ms | 267 ms |
| Phrase text search, 20k docs | 2,763/s (0.22 ms) | 354/s (1.4 ms) | 341/s |
| Vector k-NN k 10, 20k × 64 dims, HNSW | n/a | 1,969/s (0.5 ms) | |
| Vector k-NN brute force | n/a | 38.5/s (26 ms) | |
| Time-travel read `asOf` | n/a | 285,380/s (3 µs) | |
| CRDT sync, 10k offline updates per side | n/a | 30,000 ops in 0.85 s | |

## Change from the first run

| Measurement | First run | Second run | Factor |
|-------------|----------:|-----------:|-------:|
| Point read from segments | 17,507/s | 99,348/s | 5.7 |
| Indexed filtered query | 384/s | 3,421/s | 8.9 |
| Unindexed filtered query | 4.9/s | 14.4/s | 2.9 |
| Phrase text search | 1.4/s | 354/s | 253 |
| Index build, 100k rows | 2.5 s | 0.3 s | 8 |

The fixes: binary-searchable entry offset tables in segment blocks, cached parsed blocks, L1 range lookup, streaming two-phase scans that decode only filter fields first, text postings carrying document length with rarest-term-first intersection, and a single-pass index backfill. The first run is archived in `bench/run1/`.

## Reading the numbers

- Writes are competitive where durability is equal; relaxed batched inserts are limited by one write-ahead log lock.
- Point reads are within 3× of SQLite; the gap is JSON decoding and the versioned key layout.
- Aggregation over everything is the real gap: the pipeline decodes whole documents. Field pushdown into pipelines and a columnar layout are the planned remedies.
- The HTTP numbers include JSON serialisation and a loopback round trip per request; batch where you can.
