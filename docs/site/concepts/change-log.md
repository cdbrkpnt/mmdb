---
title: Change log and reactivity
section: concepts
order: 7
summary: Every commit is recorded in a durable change log that feeds change streams, live pipelines and triggers.
---

Each committed write appends one entry per document to the change log: `{ts, time, collection, id, op, doc?}` where `op` is `insert`, `update` or `delete`. The log is retained for 24 hours by default and trimmed by maintenance.

Three consumers read it:

1. **Change streams.** `{"changes": true, "since": ts}` or `GET /v1/changes` over Server-Sent Events. `since` is a resume token (an HLC timestamp) or a time; clients continue from the last `ts` they saw.
2. **Live pipelines.** A named `find` or `aggregate` that the engine re-evaluates after commits, reporting deltas `add`, `change`, `remove` keyed by `_id`. Delivered over SSE at `POST /v1/live/{name}` or polled with `{"live": "poll"}`. With `persist: true` the current result is also written to a collection.
3. **Triggers.** The trigger runner follows the log and calls WASM functions bound to collections and operations.

The console's Changes and Live views are built on the first two. See [Live pipelines and change streams](@/guides/live-and-changes.html) for examples.

## Semantics

- Entries are ordered by commit timestamp; all entries of one commit share it.
- A live pipeline's result always equals a fresh evaluation of its request; the engine computes deltas by diffing against the previous result.
- The log records committed state only; aborted transactions leave nothing.
- The log is itself versioned data: a replicated follower has the same log as its leader.
