---
title: WASM functions and triggers
section: guides
order: 15
summary: Run your own code next to the data in a sandbox: as a callable function, as a pipeline stage, and on every change.
---

Functions are WebAssembly modules executed by an interpreter inside the engine. Each call gets a fresh instance, a fuel budget (default 50 million units) and a memory cap (64 MiB). A module that loops or allocates too much fails its own call and nothing else. Modules have no imports: they are pure transforms of a JSON input to a JSON output.

## ABI

| Export | Signature | Meaning |
|--------|-----------|---------|
| `memory` | linear memory | shared with the host |
| `alloc` | `(len: i32) -> i32` | return a pointer to `len` writable bytes |
| `run` | `(ptr: i32, len: i32) -> i64` | input is UTF-8 extended JSON; return `(out_ptr << 32) \| out_len` of UTF-8 JSON output; empty output means `null` |

A Rust module:

```rust
#![no_std]
use core::alloc::{GlobalAlloc, Layout};
static mut HEAP: [u8; 1 << 20] = [0; 1 << 20];
static mut TOP: usize = 0;
#[no_mangle] pub extern "C" fn alloc(len: i32) -> i32 { unsafe { let p = TOP; TOP += len as usize; p as i32 } }
#[no_mangle] pub extern "C" fn run(ptr: i32, len: i32) -> i64 {
    // read input at ptr..ptr+len, write output somewhere in HEAP, return (out_ptr << 32) | out_len
    ((ptr as i64) << 32) | len as i64           // echo
}
```

Build with `cargo build --target wasm32-unknown-unknown --release`.

## Register and call

:::tabs
```curl
WASM=$(base64 -w0 target/wasm32-unknown-unknown/release/score.wasm)
curl -s -XPOST localhost:7777/v1/db -d "{\"createFunction\": \"score\", \"wasm\": {\"\$bytes\": \"$WASM\"}, \"fuel\": 100000000}"
curl -s -XPOST localhost:7777/v1/db -d '{"callFunction": "score", "input": {"price": 10, "qty": 3}}'
```
```cli
mmdb exec ./data '{"listFunctions": true}'
mmdb exec ./data '{"callFunction": "score", "input": {"price": 10, "qty": 3}}'
```
```js
const bytes = await (await fetch("/score.wasm")).arrayBuffer();
await db.execute({ createFunction: "score", wasm: { $bytes: btoa(String.fromCharCode(...new Uint8Array(bytes))) } });
const { output } = await db.execute({ callFunction: "score", input: { price: 10, qty: 3 } });
```
:::

## As a pipeline stage

```json
{"aggregate": "orders", "pipeline": [{"$fn": {"name": "score", "input": {"price": "$price", "qty": "$qty"}, "as": "score"}}]}
```

With `as`, the output lands in that field. Without it the output document replaces the document, and a `null` output drops it (a filter written in WASM).

## Triggers

```json
{"createTrigger": "audit-orders", "collection": "orders", "function": "audit", "on": ["insert", "update"]}
```

The server's trigger runner follows the change log and calls the function with `{"trigger", "collection", "id", "op", "doc"}`. If the output is `{"requests": [...]}`, each element is executed as a request document, which is how a trigger writes to other collections. `{"runTriggers": true, "since": ts}` runs them on demand. A trigger must not write back to its own collection without a stopping condition.

The console's Functions view can register a module from a file and ships a hand-assembled echo module for trying the flow.
