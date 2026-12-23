---
title: Serving and configuration
section: operations
order: 1
summary: Run mmdb as a service: flags, memory, durability, the console and the process model.
---

```sh
mmdb serve ./data --listen 0.0.0.0:7777 --auth-file /etc/mmdb/auth.json --cache-mb 512 --memtable-mb 128
```

## Flags

| Flag | Default | Meaning |
|------|---------|---------|
| `--listen` | `127.0.0.1:7777` | HTTP address |
| `--token` | none | shared bearer token |
| `--auth-file` | none | RBAC configuration |
| `--no-ui` | console on | disable `/ui/` |
| `--mongo-listen`, `--mongo-users` | off | MongoDB wire listener and SCRAM users |
| `--triggers` | on | background WASM trigger runner |
| `--raft-id`, `--raft-listen`, `--raft-peers` | off | replication |
| `--memtable-mb` | 64 | write buffer before a flush |
| `--cache-mb` | 128 | block cache |

Environment: `MMDB_LOG=1` logs one line per request (`METHOD path status ms`).

## Memory

Resident memory is roughly the memtable (up to two of them during a flush), the block cache, in-memory HNSW indexes (about 4 bytes per dimension per vector plus graph links), and request buffers. A server with the defaults idles well under 100 MB.

## Durability modes

The server acknowledges writes after an fsync of the write-ahead log. Embedded users can choose `Durability::OsBuffer` (acknowledge after the OS has the data) for bulk loads; the benchmark reports both.

## Background work

- **Flush** moves the memtable to a segment file when it exceeds its size.
- **Compaction** merges segments, drops versions outside history windows and removes tombstones.
- **Maintenance** every 60 seconds: TTL and retention deletes, change-log and operation-log trimming, unreferenced blob removal.
- **Trigger runner** follows the change log.

All are rate-limited and never block reads.

## Process model

One process owns one store directory (file lock). Run several stores as several processes. For high availability use [Raft](raft.html); for capacity use the [router](router.html).

## Reverse proxy

Put nginx, Caddy or a cloud load balancer in front for TLS. Forward `/v1/`, `/ui/`, `/docs/`, `/metrics` and `/healthz`; allow long-lived responses for `/v1/changes` and `/v1/live/` (Server-Sent Events).

## systemd unit

```text
[Service]
ExecStart=/usr/local/bin/mmdb serve /var/lib/mmdb --listen 127.0.0.1:7777 --auth-file /etc/mmdb/auth.json
Restart=always
User=mmdb
LimitNOFILE=65536
```
