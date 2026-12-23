---
title: Backup, restore and point-in-time recovery
section: operations
order: 4
summary: Consistent online backups, restores, and rebuilding a store as of any instant inside the history window.
---

## Backup

```sh
mmdb backup ./data ./backups/2026-12-22
```

Works while the server runs. Segments and blobs are hard-linked (or copied across file systems), the manifest and write-ahead log are copied. The result is a complete, openable store.

## Restore

```sh
mmdb restore ./backups/2026-12-22 ./data-restored
mmdb serve ./data-restored
```

## Point-in-time restore

```sh
mmdb restore ./backups/2026-12-22 ./data-as-of --until 2026-12-22T09:30:00Z
```

Builds a new store holding exactly the state visible at that instant: every key's newest version at or before `--until`. The instant must lie inside the collections' history windows at the time the backup was taken. The restored store starts with a clean single-version history.

## Export and import

```sh
mmdb export ./data users --out users.jsonl
mmdb import ./other users users.jsonl
```

JSON Lines in extended JSON, so every type round-trips.

## Verification

```sh
mmdb verify ./backups/2026-12-22
```

Checks every segment block, section and blob checksum. Run it on backups before trusting them.

## Strategy

- Nightly `backup` to a directory on another disk, then copy it off the machine.
- Keep `history` windows as long as your recovery objective for `--until`.
- For a replicated group, back up from a follower to keep the leader's disk quiet.
- Test restores: `mmdb restore` into a scratch directory and run a count.
