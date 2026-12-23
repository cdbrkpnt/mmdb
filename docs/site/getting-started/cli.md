---
title: The mmdb command line
section: getting-started
order: 4
summary: Serve, query, inspect, back up, sync and restore stores from the terminal.
---

The `mmdb` binary works on a store directory directly (embedded, no server needed) or against a running server's URL.

## Run requests

```sh
mmdb exec ./data '{"count": "users"}'
mmdb exec http://127.0.0.1:7777 '{"find": "users", "limit": 2}' --token secret
```

## Interactive shell

```sh
mmdb shell ./data
> {"insert": "notes", "docs": [{"title": "hello"}]}
> {"find": "notes"}
> .help
> .quit
```

Each line is a request document; results print as pretty extended JSON.

## Maintenance commands

| Command | Purpose |
|---------|---------|
| `mmdb verify ./data` | check every segment block and blob checksum |
| `mmdb stats ./data` | storage counters |
| `mmdb maintenance ./data` | run the TTL sweep, retention and log trimming now |
| `mmdb backup ./data ./backup-1` | consistent copy (segments hard-linked, manifest and WAL copied) |
| `mmdb restore ./backup-1 ./data-restored --until 2026-12-22T10:00:00Z` | rebuild a store as of an instant |
| `mmdb export ./data users --out users.jsonl` | JSON Lines export, paged by `_id` |
| `mmdb import ./data users users.jsonl` | import JSON Lines or a JSON array |

## Sync a local store with a server

```sh
mmdb exec ./laptop '{"createCollection": "todos", "options": {"mergeable": true}}'
mmdb exec ./laptop '{"insert": "todos", "docs": [{"title": "written offline"}]}'
mmdb sync ./laptop --remote http://server:7777 --collections todos --loop 30
```

`sync` pushes local operations the server lacks, pulls the server's, and repeats every 30 seconds. See [Offline-first sync](@/guides/offline-sync.html).

## Global options

`--memtable-mb` and `--cache-mb` size the write buffer and block cache for any command that opens a store. The full flag list is in the [CLI reference](@/reference/cli.html).
