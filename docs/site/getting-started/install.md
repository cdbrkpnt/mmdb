---
title: Install and build
section: getting-started
order: 1
summary: Build the single mmdb binary from source, or use a prebuilt one, in a few minutes.
---

mmdb is one static binary. The repository builds it with Cargo; nothing else has to be installed on the machine that runs it.

## Requirements

- Rust 1.80 or newer (the repository is tested with 1.98).
- Linux, macOS or Windows. The kernel uses positional file reads and file locks; both are available on all three.
- About 1 GB of free disk for a debug build, 500 MB for a release build.

## Build

```sh
git clone <your-fork-or-copy> mmdb
cd mmdb
cargo build --release -p mmdb-cli
./target/release/mmdb --version
```

Install it on your path:

```sh
cp target/release/mmdb ~/.cargo/bin/mmdb      # or /usr/local/bin
mmdb --help
```

The release binary is about 8 MB and contains the HTTP server, the web console, the MongoDB wire listener, Raft, the sharding router and the WebAssembly runtime.

## Verify the build

```sh
cargo test --workspace          # unit and integration tests, under a minute
./scripts/e2e.sh                # starts servers and runs every feature end to end
```

The end-to-end script builds, runs the tests, starts a server, exercises the HTTP API, syncs two stores through the server, runs the JavaScript offline client, creates a WASM function and a trigger, checks metrics and RBAC, restores a backup at a point in time, forms a three-node Raft cluster and a two-shard router, and verifies checksums. It ends with `ALL E2E CHECKS PASSED`.

## Embedding in a Rust program

Add the engine crate as a path dependency and open a store directory:

```rust
use mmdb_core::{Engine, EngineOptions};
use mmdb_core::request::execute;
use mmdb_types::json;

let engine = Engine::open(std::path::Path::new("./data"), EngineOptions::default())?;
let req = json::parse(r#"{"insert": "users", "docs": [{"_id": "u1", "name": "Ada"}]}"#)?;
let out = execute(&engine, &req)?;
println!("{}", json::to_string(&out));
```

Everything the HTTP API can do is available through `execute`, because the server is the same engine with listeners in front of it.

> **Note:** A store directory is opened exclusively. A second process opening the same directory gets `store is locked by another process`.
