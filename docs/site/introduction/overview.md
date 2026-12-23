---
title: What is mmdb
section: introduction
order: 1
summary: One engine for every data shape, built to be robust, lightweight and efficient, with features other databases bolt on later.
---

mmdb is a NoSQL database written in Rust. The unit of storage is the document; every other model is a document with a particular shape and a particular kind of index:

- A **key-value** entry is a document keyed by bytes with an optional expiry.
- A **time-series** point is a document whose `_id` sorts by time.
- A **graph edge** is any `$ref` value inside a document; the reverse edge is indexed automatically.
- A **vector**, a **text field** or a **geometry** is a value with a matching index.
- A **blob** is a value that points at content-addressed bytes outside the document.

Because there is one kernel and one transaction manager, you can insert a document, update a counter in a key-value entry and attach a blob in the same transaction, read the whole thing as it was an hour ago, and subscribe to a pipeline that re-evaluates when any of it changes.

## Design principles

1. **Robust.** Snapshot isolation by default, serializable on request, checksums on the write-ahead log, every block and every section of every segment, torn-write recovery, crash-consistency tests, and point-in-time restore.
2. **Lightweight.** One static binary of about 8 MB. The same engine is a library, a server and a sync peer. No runtime, no external services.
3. **Efficient.** A log-structured kernel for writes, a block cache and binary-searchable segment blocks for reads, projection pushdown that decodes only the fields a query needs, HNSW for vectors, BM25 postings that carry document lengths.
4. **Universal.** One value system, one JSON request language, one pipeline algebra. Adding a data model means adding a type, an encoding, an index kind and a few stages, never another engine.

## Where it fits

Pick mmdb when you want an embedded or small-server database with document flexibility and features that are usually several products: history, reactivity, search, vectors, graph traversal and offline sync. Pick something else when you need a mature relational engine, columnar analytics over billions of rows, or a managed multi-region service. The [comparison](comparison.html) page is candid about both.

## How to read these docs

- [Getting started](@/getting-started/install.html) takes you from a build to a running server with data in it.
- [Concepts](@/concepts/documents-and-extended-json.html) explain the model so the guides make sense.
- [Guides](@/guides/crud.html) are task pages; every example is given as curl, CLI and JavaScript.
- [Reference](@/reference/request-ops.html) lists everything exhaustively.
