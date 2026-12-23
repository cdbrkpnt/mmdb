# mmdb benchmark results

Date: 2026-12-22T12:52:54.925366128Z  
Machine: Intel(R) Core(TM) i7-8565U CPU @ 1.80GHz (8 cores), Linux version 7.0.0-44-generic  
Scale: 1  
Total run time: 960.8 s

Identical workloads on the same machine, single thread, one client. mmdb runs as an embedded library (documents stored as shape-tagged MCV) and over HTTP on loopback; SQLite is the bundled 3.4x build with a table of `id, user, score, doc(JSON)` plus FTS5 for text. Latency is per operation (W1: per 1000-document batch; W5: per full aggregation). `os-buffer` and `synchronous=NORMAL` acknowledge after the OS has the data; `fsync` and `synchronous=FULL` wait for the disk. Throughput numbers are from a laptop CPU and vary run to run by roughly 10%.

| Workload | System | Mode | ops/s | p50 µs | p99 µs | Notes |
|---|---|---|---:|---:|---:|---|
| W1 insert 100k docs (batches of 1000) | SQLite | WAL, synchronous=FULL | 44,130 | 6,634 | 164,542 | latency per 1000-doc batch |
| W1 insert 100k docs (batches of 1000) | SQLite | WAL, synchronous=NORMAL | 565,361 | 1,127 | 17,061 | latency per 1000-doc batch |
| W1 insert 100k docs (batches of 1000) | mmdb embedded | fsync | 85,442 | 11,122 | 19,634 | latency per 1000-doc batch |
| W1 insert 100k docs (batches of 1000) | mmdb embedded | os-buffer | 90,748 | 10,721 | 13,021 | latency per 1000-doc batch |
| W1 insert 100k docs (batches of 1000) | mmdb http | os-buffer, loopback | 73,908 | 13,328 | 15,459 | latency per 1000-doc batch |
| W2 point read by _id (50k random) | SQLite | WAL, synchronous=NORMAL | 374,456 | 2.0 | 3.0 | 50000 hits; data still in the write buffer (memtable / WAL) |
| W2 point read by _id (50k random) | mmdb embedded | os-buffer | 157,013 | 6.0 | 10.0 | 50000 hits; data still in the write buffer (memtable / WAL) |
| W2 point read by _id (50k random) | mmdb http | os-buffer, loopback | 8,545 | 107.0 | 238.0 | 50000 hits; data still in the write buffer (memtable / WAL) |
| W2b point read by _id after flush to disk (10k random) | SQLite | WAL, synchronous=NORMAL | 356,710 | 2.0 | 4.0 | mmdb: segment files + block cache; SQLite: checkpointed B-tree + page cache |
| W2b point read by _id after flush to disk (10k random) | mmdb embedded | os-buffer | 17,507 | 47.0 | 193.0 | mmdb: segment files + block cache; SQLite: checkpointed B-tree + page cache |
| W2b point read by _id after flush to disk (10k random) | mmdb http | os-buffer, loopback | 5,406 | 157.0 | 356.0 | mmdb: segment files + block cache; SQLite: checkpointed B-tree + page cache |
| W3 filtered query user = X and score > Y, no index (100 queries) | SQLite | WAL, synchronous=NORMAL | 127.4 | 7,827 | 9,267 | full collection/table scan; sampled |
| W3 filtered query user = X and score > Y, no index (100 queries) | mmdb embedded | os-buffer | 4.9 | 201,962 | 262,539 | full collection/table scan; sampled |
| W3 filtered query user = X and score > Y, no index (100 queries) | mmdb http | os-buffer, loopback | 4.9 | 194,764 | 303,321 | full collection/table scan; sampled |
| W3 filtered query with (user, score) index (5k queries) | SQLite | WAL, synchronous=NORMAL | 12,131 | 78.0 | 150.0 | index build 72 ms; ~50 rows per query |
| W3 filtered query with (user, score) index (5k queries) | mmdb embedded | os-buffer | 384.0 | 2,562 | 3,797 | index build 2497 ms; ~50 rows per query |
| W3 filtered query with (user, score) index (5k queries) | mmdb http | os-buffer, loopback | 331.1 | 2,978 | 4,110 | index build 2396 ms; ~50 rows per query |
| W4 update 20k docs by id ($inc score) | SQLite | WAL, synchronous=FULL | 581.9 | 1,457 | 2,496 | one document per call |
| W4 update 20k docs by id ($inc score) | SQLite | WAL, synchronous=NORMAL | 40,707 | 9.0 | 26.0 | one document per call |
| W4 update 20k docs by id ($inc score) | mmdb embedded | fsync | 586.5 | 1,567 | 2,357 | one document per call |
| W4 update 20k docs by id ($inc score) | mmdb embedded | os-buffer | 46,930 | 20.0 | 36.0 | one document per call |
| W4 update 20k docs by id ($inc score) | mmdb http | os-buffer, loopback | 7,822 | 120.0 | 269.0 | one document per call |
| W5 group by user, avg score, count (full scan, 20 runs) | SQLite | WAL, synchronous=NORMAL | 91.1 | 10,803 | 13,909 | 1000 groups over 100000 rows |
| W5 group by user, avg score, count (full scan, 20 runs) | mmdb embedded | os-buffer | 2.8 | 350,964 | 390,120 | 1000 groups over 100000 rows |
| W5 group by user, avg score, count (full scan, 20 runs) | mmdb http | os-buffer, loopback | 3.0 | 318,909 | 378,275 | 1000 groups over 100000 rows |
| W6 full-text two-word phrase search (500 queries, top 20) | SQLite | WAL, synchronous=NORMAL | 2,308 | 271.0 | 2,578 | 20k docs indexed in 107 ms incl. insert; 7.5 hits/query avg; quoted phrase; index read from disk |
| W6 full-text two-word phrase search (500 queries, top 20) | mmdb embedded | os-buffer | 1.4 | 409,889 | 2,779,218 | 20k docs indexed in 1531 ms incl. insert; 7.5 hits/query avg; quoted phrase; index read from disk |
| W6 full-text two-word phrase search (500 queries, top 20) | mmdb http | os-buffer, loopback | 1.5 | 383,798 | 2,545,515 | 20k docs indexed in 1553 ms incl. insert; 7.5 hits/query avg; quoted phrase; index read from disk |
| W7 vector k-NN k=10, 64 dims, 20k vectors, HNSW (1000 queries) | mmdb embedded | HNSW index | 1,834 | 533.0 | 719.0 | index build 34689 ms; approximate |
| W7 vector k-NN k=10, 64 dims, 20k vectors, brute force (50 queries) | mmdb embedded | no index | 36.9 | 26,899 | 30,070 | exact scan; SQLite has no native ANN |
| W8 time-travel point read asOf (10k reads) | mmdb embedded | os-buffer | 275,915 | 3.0 | 3.0 | 10000/10000 returned the pre-update version; not applicable to SQLite |
| W9 CRDT sync: 10k offline updates on each of two replicas | mmdb embedded | direct peer | 34,601 | 867,032 | 867,032 | 30000 ops exchanged in one sync call; offline writes took 1164 ms; converged=true; not applicable to SQLite |

Reproduce: `cargo run --release -p mmdb-bench -- --scale 1` (use `--scale 0.1` for a quick run, `--only w1,w2` to pick workloads).
