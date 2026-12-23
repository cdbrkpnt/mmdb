---
title: Transactions and isolation
section: concepts
order: 5
summary: Multi-document ACID with snapshot isolation by default, serializable on request, and merge instead of conflict for mergeable collections.
---

Every request runs in a transaction. A `transaction` request groups several data operations into one atomic commit.

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"transaction": [
  {"update": "accounts", "filter": {"_id": "a"}, "patch": {"$inc": {"balance": -100}}},
  {"update": "accounts", "filter": {"_id": "b"}, "patch": {"$inc": {"balance": 100}}},
  {"insert": "ledger", "docs": [{"from": "a", "to": "b", "amount": 100}]}
], "isolation": "serializable"}'
```
```cli
mmdb exec ./data '{"transaction": [{"update": "accounts", "filter": {"_id": "a"}, "patch": {"$inc": {"balance": -100}}}, {"update": "accounts", "filter": {"_id": "b"}, "patch": {"$inc": {"balance": 100}}}]}'
```
```js
const { results, ts } = await db.execute({
  transaction: [
    { update: "accounts", filter: { _id: "a" }, patch: { $inc: { balance: -100 } } },
    { update: "accounts", filter: { _id: "b" }, patch: { $inc: { balance: 100 } } },
  ],
});
```
:::

## Isolation levels

- **Snapshot isolation** (default). A transaction reads a consistent snapshot taken at its start. At commit, a write to a document that another transaction changed after that snapshot fails with `409 conflict`. Single-statement requests are retried up to three times automatically.
- **Serializable.** In addition, the key ranges a transaction read are validated at commit; if a later commit wrote into them the transaction aborts. This prevents write skew.

Mergeable collections never conflict: concurrent updates to the same document are merged by the CRDT rules, and both transactions commit.

## Durability

A write is acknowledged after its batch is in the write-ahead log and fsynced. The log is checksummed per record; after a crash, replay stops at the first damaged record, so a half-written transaction is never visible. Segment files carry checksums on every block and every section and are verified by `mmdb verify`.

## Timestamps

Commit timestamps come from a hybrid logical clock: 52 bits of microseconds plus 12 bits of counter. They order commits, drive time travel and stamp CRDT operations, so a reader can point `asOf` at any instant and get the state committed at or before it.

## Limits

- A single transaction's write set is held in memory; keep bulk loads in batches of a few thousand documents (the `insert` of an array is one transaction).
- A transaction cannot span shards through the router unless every operation addresses one shard by `_id`.
