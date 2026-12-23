---
title: Start a server
section: getting-started
order: 2
summary: Serve a store over HTTP, open the console, and understand the files mmdb creates.
---

```sh
mmdb serve ./data --listen 127.0.0.1:7777
```

The server prints the HTTP address and the console URL. Open `http://127.0.0.1:7777/ui/` in a browser; `/` redirects there.

## What was created

```text
data/
├── MANIFEST          segment list, catalog pointer, engine metadata
├── CURRENT
├── wal/00000001.wal  write-ahead log, recycled after each flush
├── seg/              immutable segment files (appear after the first flush)
├── blob/             content-addressed blobs
└── LOCK
```

Everything is in that directory. Back it up with `mmdb backup`, never by copying files while the server runs.

## Useful flags

| Flag | Effect |
|------|--------|
| `--listen host:port` | HTTP address (default `127.0.0.1:7777`) |
| `--token T` | require `Authorization: Bearer T` on API calls |
| `--auth-file auth.json` | role-based access control and document policies |
| `--no-ui` | do not serve the console |
| `--mongo-listen 127.0.0.1:27017 --mongo-users app:secret` | also speak the MongoDB wire protocol |
| `--raft-id 1 --raft-listen host:port --raft-peers 2=host:port,3=host:port` | join a replication group |
| `--memtable-mb 64 --cache-mb 128` | memory for the write buffer and the block cache |

## Health, stats and metrics

```sh
curl -s localhost:7777/healthz
curl -s localhost:7777/v1/stats
curl -s localhost:7777/metrics | head
```

## Stopping

Send `Ctrl-C` or `SIGTERM`. The server flushes the write-ahead log and releases the lock. A crash is also safe: on the next start the log is replayed and any torn tail is truncated.

## Development mode

Without `--token` or an auth file, and before any user exists (v0.2), the API is open and the console shows a setup screen that creates the first administrator. Put a token or users in place before exposing a port beyond localhost.
