---
title: CLI reference
section: reference
order: 8
summary: Every mmdb subcommand and flag.
---

`mmdb [--memtable-mb 64] [--cache-mb 128] <command>`

| Command | Flags | Purpose |
|---------|-------|---------|
| `users <store> list\|add\|set\|remove` | `--roles`, `--password`; password from `MMDB_PASSWORD` or a prompt | manage console/API accounts directly in a stopped store (lockout recovery, scripting) |
| `serve <store>` | `--listen`, `--token`, `--auth-file`, `--no-ui`, `--mongo-listen`, `--mongo-users`, `--triggers`, `--raft-id`, `--raft-listen`, `--raft-peers`, `--no-ai`, `--no-mcp` | HTTP server with console, optional Mongo listener and Raft |
| `router` | `--shards`, `--listen`, `--token` | sharding router |
| `shell <store \| url>` | `--token` | interactive JSON shell (`.help`, `.quit`) |
| `exec <store \| url> '<json>'` | `--token` | run one request |
| `verify <store>` | | checksums |
| `stats <store>` | | counters |
| `backup <store> <dest>` | | consistent copy |
| `restore <backup> <dest>` | `--until <rfc3339>` | rebuild, optionally at an instant |
| `export <store> <collection>` | `--out` | JSON Lines |
| `import <store> <collection> <file>` | | JSON Lines or array |
| `sync <store>` | `--remote`, `--collections`, `--loop`, `--token`, `--batch` | two-way sync of mergeable collections |
| `maintenance <store>` | | TTL, retention, trimming now |

A store is opened exclusively; `store is locked by another process` means another process holds it.
