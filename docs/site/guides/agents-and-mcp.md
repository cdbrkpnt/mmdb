---
title: Agents and MCP
section: guides
order: 18
summary: Connect Claude Code, Claude Desktop or any Model Context Protocol client to mmdb and let agents discover, query, search and remember through typed tools.
---

mmdb exposes a **Model Context Protocol** (MCP) server. An agent connected to it does not get raw access to a wire protocol; it gets a small set of tools with JSON schemas and descriptions written for a model: list databases and collections, describe a collection from its inferred shapes, run bounded finds and pipelines, search by meaning, write when allowed, read history, and keep memories across sessions.

> **Note:** MCP is part of the v0.3 agentic work. The endpoint is `/mcp` on every server that includes the MCP crate, and `mmdb mcp` runs the same tools over stdio against a local store.

## Connect an agent

:::tabs
```curl
# Streamable HTTP: one JSON-RPC request per POST
curl -s -XPOST http://localhost:7777/mcp -H 'content-type: application/json' \
  -H 'authorization: Bearer <token>' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
```
```cli
# Claude Code
claude mcp add --transport http mmdb http://localhost:7777/mcp --header "Authorization: Bearer <token>"

# stdio against a local store (no server), or proxied to a server
mmdb mcp ./data --readonly
mmdb mcp http://localhost:7777
```
```js
import { Mmdb } from "@mmdb/client";
const db = new Mmdb({ url: "http://localhost:7777", token });
console.log(db.mcpUrl());                       // http://localhost:7777/mcp
const { tools } = await db.mcp("tools/list");   // the tool catalogue
```
:::

Claude Desktop configuration (`claude_desktop_config.json`):

```json
{ "mcpServers": { "mmdb": { "url": "http://localhost:7777/mcp", "headers": { "Authorization": "Bearer <token>" } } } }
```

The console's **Agents and MCP** page prints these snippets with the right address, lists the tools the server exposes, and manages the language-model providers used by `ask` (add a preset such as DeepSeek or Ollama, enter a key, test it, pick the default) without restarting the server; see [Ask and memory](../guides/ask-and-memory.html#providers).

## Tools

| Tool | Purpose |
|------|---------|
| `list_databases`, `list_collections {db}` | discover what exists |
| `describe_collection {db, collection}` | inferred shapes (paths and types), indexes and the document count |
| `find`, `count`, `aggregate`, `explain` | bounded reads (`limit` defaults to 50, at most 500); `asOf` for time travel |
| `search {text?, vector?, path?, k?, filter?}` | hybrid `$search` or `$knn` |
| `insert`, `update`, `delete` | writes; hidden in read-only mode and for the `reader` role |
| `history {id}` | the versions of one document |
| `kv_get`, `kv_put`, `kv_scan` | key-value access |
| `remember {text, metadata?}`, `recall {query, k?}` | agent memory in the database |
| `run_request {request}` | any request document; admin only |
| `stats` | engine statistics |

Every collection is also an MCP **resource** (`mmdb://<db>/<collection>`) whose content is the shapes summary, so an agent can read the schema without calling a tool.

## Access control

The MCP endpoint sits behind the same authentication as the HTTP API: a session token from `/v1/auth/login`, an auth-file token or the shared `--token`. Roles apply tool by tool: `reader` sees only read tools, `writer` adds the mutating ones, `admin` adds `run_request`. `mmdb mcp --readonly` hides mutating tools regardless of role.

## Webhook triggers

Agents that should react to data changes do not need to poll. A trigger can name a webhook instead of a WASM function:

```json
{ "createTrigger": "notify-agent", "collection": "orders", "on": ["insert", "update"], "webhook": "https://agent.example.com/hooks/mmdb" }
```

The server POSTs `{trigger, collection, id, op, doc, ts}` as JSON with a 5 second timeout and one retry. Combine with [change streams](live-and-changes.html) for resumable consumption, or with [live pipelines](live-and-changes.html) when the agent needs a maintained result rather than raw events.
