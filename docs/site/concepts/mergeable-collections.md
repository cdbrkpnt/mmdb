---
title: Mergeable collections and CRDTs
section: concepts
order: 8
summary: How offline edits on several replicas converge without application merge code.
---

A collection created with `mergeable: true` stores each document as a set of conflict-free replicated data types. Writes are recorded as operations stamped with a hybrid logical clock value and the replica's actor id; replicas exchange operations and apply them in any order to reach the same state.

## Merge rules

| Operation | Produced by | Rule |
|-----------|-------------|------|
| `set` / `unset` / `insert` | `$set`, `$unset`, `replace`, insert, and any operator without a CRDT equivalent | Last writer wins per path, ordered by (hlc, actor). A newer write to a parent path overrides older child writes. |
| `inc` | `$inc` | PN-counter: each actor's contributions are summed on top of a base. A `set` newer than every `inc` resets the counter; an older `set` only redefines the base. |
| `add` / `rem` | `$addToSet`, `$pull value`, `$pullAll` | Add-wins set keyed by element: present when its latest add is newer than its latest remove. A `set` of the whole array redefines membership at its time. |
| `delete` | delete | Tombstone; a write with a newer stamp resurrects the document, dropping fields older than the delete. |

Two phones that edit the same todo offline, one toggling `done` and the other adding a tag, both keep their change. Two phones that both set `title` keep the later one. Two phones that both `$inc` a counter by 1 end at plus two.

## Properties

- **Convergence.** The same set of operations yields the same document on every replica; the test suite applies shuffled and reversed operation orders and checks equality.
- **No server conflicts.** Concurrent transactions on the same mergeable document both commit.
- **Idempotent, resumable exchange.** Each replica keeps a vector clock (actor to highest applied hlc). A push or pull that repeats is ignored.
- **Relay.** A server forwards operations it received from one replica to others under the original stamps, so star, chain and mesh topologies all converge.
- **Scoping.** A pull may be limited to collections and to documents matching a filter, so a device syncs its own slice.

## Costs and limits

- Each mergeable document carries merge metadata (field stamps, counter contributions, set entries) stored beside it.
- Operation logs are kept for 30 days by default; a replica offline longer must pull from an empty clock.
- A collection cannot be both `mergeable` and `timeseries`.
- Arrays updated with `$push` are set as whole values (last writer wins), not merged element-wise; use `$addToSet` for mergeable membership.

The protocol, wire format and client APIs are in [Offline-first sync](@/guides/offline-sync.html).
