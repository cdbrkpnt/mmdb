---
title: When to use mmdb
section: introduction
order: 2
summary: The workloads mmdb is built for, and the ones where another system is the better choice today.
---

## Good fits

- **Applications with mixed data.** Products with descriptions to search, embeddings to match, locations to filter and a supplier graph to traverse, all in one query.
- **Offline-first and local-first apps.** A phone or a laptop keeps a replica, works without a network and converges on reconnect without application merge code.
- **Audit and undo.** Every collection keeps a history window; "what did this record look like yesterday" is a read, not a migration.
- **Reactive back ends.** Dashboards, alerts and denormalised views built on live pipelines rather than on polling.
- **Edge and embedded deployments.** A single binary or an in-process library with a small memory floor.
- **Event and time-series data at moderate scale.** Time-ordered collections, bucketed aggregation, downsampling and retention.

## Not the right tool (yet)

- Large analytical scans. The engine decodes documents during aggregation; a group-by over 100k documents takes about 280 ms where a columnar engine takes 10 ms. The columnar layout is on the roadmap.
- Very high single-writer insert rates. Batched inserts run at roughly 100k documents per second through one write-ahead log lock.
- Workloads that need SQL, stored procedures in a relational dialect or a large ecosystem of BI tools.
- Cross-shard transactions and dynamic cluster membership.

## Deployment shapes

| Shape | How |
|-------|-----|
| Embedded | Link `mmdb-core` into a Rust program; the engine runs in-process with no server. |
| Single server | `mmdb serve ./data`: HTTP API, web console, optional MongoDB wire listener. |
| Replicated | Three or five servers with `--raft-id` flags form a Raft group; followers are read-only and point writers at the leader. |
| Sharded | `mmdb router` places documents by `_id` over several servers or Raft groups. |
| Device plus server | The JavaScript `OfflineStore` on the device syncs with any server over `/v1/sync`. |
