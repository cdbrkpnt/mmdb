# mmdb benchmark results

Date: 2026-12-22T13:09:16.122583944Z  
Machine: Intel(R) Core(TM) i7-8565U CPU @ 1.80GHz (8 cores), Linux version 7.0.0-44-generic  
Scale: 1  
Total run time: 176.8 s

Identical workloads on the same machine, single thread, one client. mmdb runs as an embedded library (documents stored as shape-tagged MCV) and over HTTP on loopback; SQLite is the bundled 3.4x build with a table of `id, user, score, doc(JSON)` plus FTS5 for text. Latency is per operation (W1: per 1000-document batch; W5: per full aggregation). `os-buffer` and `synchronous=NORMAL` acknowledge after the OS has the data; `fsync` and `synchronous=FULL` wait for the disk. Throughput numbers are from a laptop CPU and vary run to run by roughly 10%.

| Workload | System | Mode | ops/s | p50 µs | p99 µs | Notes |
|---|---|---|---:|---:|---:|---|
| W1 insert 100k docs (batches of 1000) | SQLite | WAL, synchronous=FULL | 246,056 | 2,733 | 33,893 | latency per 1000-doc batch |
| W1 insert 100k docs (batches of 1000) | SQLite | WAL, synchronous=NORMAL | 528,673 | 1,242 | 18,626 | latency per 1000-doc batch |
| W1 insert 100k docs (batches of 1000) | mmdb embedded | fsync | 86,677 | 11,184 | 17,526 | latency per 1000-doc batch |
| W1 insert 100k docs (batches of 1000) | mmdb embedded | os-buffer | 114,052 | 8,530 | 13,235 | latency per 1000-doc batch |
| W1 insert 100k docs (batches of 1000) | mmdb http | os-buffer, loopback | 71,413 | 13,795 | 16,746 | latency per 1000-doc batch |
| W2 point read by _id (50k random) | SQLite | WAL, synchronous=NORMAL | 280,781 | 3.0 | 7.0 | 50000 hits; data still in the write buffer (memtable / WAL) |
| W2 point read by _id (50k random) | mmdb embedded | os-buffer | 204,047 | 4.0 | 8.0 | 50000 hits; data still in the write buffer (memtable / WAL) |
| W2 point read by _id (50k random) | mmdb http | os-buffer, loopback | 8,521 | 108.0 | 250.0 | 50000 hits; data still in the write buffer (memtable / WAL) |
| W2b point read by _id after flush to disk (10k random) | SQLite | WAL, synchronous=NORMAL | 281,587 | 3.0 | 6.0 | mmdb: segment files + block cache; SQLite: checkpointed B-tree + page cache |
| W2b point read by _id after flush to disk (10k random) | mmdb embedded | os-buffer | 99,348 | 5.0 | 54.0 | mmdb: segment files + block cache; SQLite: checkpointed B-tree + page cache |
| W2b point read by _id after flush to disk (10k random) | mmdb http | os-buffer, loopback | 7,809 | 114.0 | 284.0 | mmdb: segment files + block cache; SQLite: checkpointed B-tree + page cache |
| W3 filtered query user = X and score > Y, no index (100 queries) | SQLite | WAL, synchronous=NORMAL | 107.1 | 9,208 | 11,137 | full collection/table scan; sampled |
| W3 filtered query user = X and score > Y, no index (100 queries) | mmdb embedded | os-buffer | 14.4 | 69,305 | 78,387 | full collection/table scan; sampled |
| W3 filtered query user = X and score > Y, no index (100 queries) | mmdb http | os-buffer, loopback | 12.6 | 79,524 | 85,384 | full collection/table scan; sampled |
| W3 filtered query with (user, score) index (5k queries) | SQLite | WAL, synchronous=NORMAL | 12,421 | 79.0 | 118.0 | index build 78 ms; ~50 rows per query |
| W3 filtered query with (user, score) index (5k queries) | mmdb embedded | os-buffer | 3,421 | 284.0 | 501.0 | index build 306 ms; ~50 rows per query |
| W3 filtered query with (user, score) index (5k queries) | mmdb http | os-buffer, loopback | 1,299 | 749.0 | 1,129 | index build 346 ms; ~50 rows per query |
| W4 update 20k docs by id ($inc score) | SQLite | WAL, synchronous=FULL | 528.5 | 1,461 | 3,950 | one document per call |
| W4 update 20k docs by id ($inc score) | SQLite | WAL, synchronous=NORMAL | 39,831 | 11.0 | 28.0 | one document per call |
| W4 update 20k docs by id ($inc score) | mmdb embedded | fsync | 533.4 | 1,565 | 2,539 | one document per call |
| W4 update 20k docs by id ($inc score) | mmdb embedded | os-buffer | 56,545 | 16.0 | 35.0 | one document per call |
| W4 update 20k docs by id ($inc score) | mmdb http | os-buffer, loopback | 6,923 | 134.0 | 302.0 | one document per call |
| W5 group by user, avg score, count (full scan, 20 runs) | SQLite | WAL, synchronous=NORMAL | 111.4 | 8,898 | 9,901 | 1000 groups over 100000 rows |
| W5 group by user, avg score, count (full scan, 20 runs) | mmdb embedded | os-buffer | 3.5 | 282,642 | 338,121 | 1000 groups over 100000 rows |
| W5 group by user, avg score, count (full scan, 20 runs) | mmdb http | os-buffer, loopback | 3.7 | 267,447 | 274,813 | 1000 groups over 100000 rows |
| W6 full-text two-word phrase search (500 queries, top 20) | SQLite | WAL, synchronous=NORMAL | 2,763 | 223.0 | 2,065 | 20k docs indexed in 84 ms incl. insert; 7.5 hits/query avg; quoted phrase; index read from disk |
| W6 full-text two-word phrase search (500 queries, top 20) | mmdb embedded | os-buffer | 353.8 | 1,428 | 13,146 | 20k docs indexed in 991 ms incl. insert; 3.4 hits/query avg; quoted phrase; index read from disk |
| W6 full-text two-word phrase search (500 queries, top 20) | mmdb http | os-buffer, loopback | 340.6 | 1,637 | 12,547 | 20k docs indexed in 1008 ms incl. insert; 3.4 hits/query avg; quoted phrase; index read from disk |
| W7 vector k-NN k=10, 64 dims, 20k vectors, HNSW (1000 queries) | mmdb embedded | HNSW index | 1,969 | 496.0 | 680.0 | index build 36137 ms; approximate |
| W7 vector k-NN k=10, 64 dims, 20k vectors, brute force (50 queries) | mmdb embedded | no index | 38.5 | 25,842 | 30,346 | exact scan; SQLite has no native ANN |
| W8 time-travel point read asOf (10k reads) | mmdb embedded | os-buffer | 285,380 | 3.0 | 7.0 | 10000/10000 returned the pre-update version; not applicable to SQLite |
| W9 CRDT sync: 10k offline updates on each of two replicas | mmdb embedded | direct peer | 35,148 | 853,536 | 853,536 | 30000 ops exchanged in one sync call; offline writes took 1163 ms; converged=true; not applicable to SQLite |

Reproduce: `cargo run --release -p mmdb-bench -- --scale 1` (use `--scale 0.1` for a quick run, `--only w1,w2` to pick workloads).
