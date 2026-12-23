---
title: The web console
section: getting-started
order: 6
summary: A browser console served by every mmdb server for exploring data and operating the engine.
---

Open `http://host:7777/ui/`. The console is embedded in the binary and served without authentication; every call it makes carries your credentials.

## Views

| View | What you can do |
|------|-----------------|
| Dashboard (v0.2) | database and collection counts, document totals, engine stats, recent changes |
| Collections | list with counts, create with validation, history window, TTL, mergeable and time-series options, drop, inspect shapes |
| Documents | filter, sort, project, page, read as of an instant, insert, replace, patch, delete, explain |
| Query | request editor with templates and snippets for every pipeline stage; results as table or JSON |
| Indexes | create path, unique, text, vector and geo indexes; drop |
| History | version timeline and diff between two instants |
| Changes | live tail of the change stream over Server-Sent Events |
| Live | subscribe to a live pipeline: snapshot, then deltas |
| Key-value | get, put with TTL, delete, range scan |
| Blobs | upload, download, attach to a document |
| Offline sync | an offline replica in the browser with local queries and sync |
| Functions | register WASM modules, call them, manage triggers |
| Cluster | stats, metrics, write availability and leader, router topology |
| Users (v0.2) | manage accounts and roles |
| Admin | verify, maintenance, ping, request log |

## Settings

The connection settings hold the base URL (same origin by default) and the bearer token. v0.2 replaces the token field with a login screen backed by user accounts, a database selector in the top bar, and a theme panel with light, dark and system modes, several accent palettes, density and font size.

## Security notes

- The console files are static; access control is enforced by the API.
- Disable the console with `serve --no-ui` on servers that should expose only the API.
- A strict Content Security Policy is sent with the console pages; fonts load from Google Fonts, everything else is same-origin.
