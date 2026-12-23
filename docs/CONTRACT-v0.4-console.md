# Contract v0.4: console rebuild, cluster views, AI providers

Shared spec between the backend (server/CLI) and the web console (`web/`).
The backend implements these exactly; the console codes against them.

## Existing endpoints (unchanged)
- `POST /v1/db` request documents (see docs/API.md); `GET /v1/stats`; `/v1/auth/*`;
  `/v1/collections?db=&all=`; REST docs/kv/blobs; `/v1/changes`; `/v1/live/:name` (SSE);
  `/v1/sync/*`; `/metrics`; `/mcp` (JSON-RPC); `/docs/`.
- `stats.ai` now also carries `askProviders: [{id, kind, model, url|null, default: bool}]`.
- `ask` request accepts `provider` (id) and `model` (override) besides `readonly`, `maxSteps`,
  `collections`, `asOf`. Result: `{answer, steps:[{request, result, elapsedMs}], model, usage:{inputTokens, outputTokens}}`.

## AI providers (admin only; 404 when the server runs with --no-ai)
- `GET /v1/ai/providers` ->
  `{active: [{id, kind, model, url, default}], default: id|null,
    stored: [{id, kind, model, url, hasKey, default}], presets: [{id, kind, url, model, keyEnv}],
    configPath: string, anthropicSignedIn: bool}`
  `active` = what the engine uses now (env vars + file); `stored` = the config file only.
- `PUT /v1/ai/providers/:id` body `{kind: "openai"|"anthropic", url?, apiKey?, model?, default?: bool, test?: bool (default true)}`
  -> `{ok, id, summary:{ask, askError, providers:[...], embed, dims}, test?: {ok, model?, answer?, error?}}`.
  Omitting apiKey on an update keeps the stored key. `apiKey` may be `env:VAR`.
- `DELETE /v1/ai/providers/:id` -> `{ok, removed, summary}`.
- `POST /v1/ai/providers/default` body `{id}` -> `{ok, summary}`.
- Anthropic without a key uses the `ant auth login` profile; `anthropicSignedIn` reports it.

## Cluster
- `GET /v1/cluster/status` (any authenticated user) ->
  `{mode: "standalone"|"raft", readOnly: bool, leader: {id, addr}|null,
    raft: null | {node, role: "leader"|"follower"|"candidate", term, leader, lastIndex, commitIndex,
                  appliedIndex, matchIndex: {peerId: index}, pending, firstIndex, snapshotIndex,
                  snapshotTerm, durableAppliedIndex, logBytes, keepTail, listen, peers: [{id, addr}]}}`
- Writes on a follower return 503 `{error:{code:"read_only", ...}, leader: "id@host:port"}` with header `x-mmdb-leader`.
- Router (separate process, `mmdb router --shards URL,URL --listen ADDR [--token]`):
  `GET /v1/router/topology` -> `{shards: [{index, url, healthy, stats: {collections, segment_bytes, ...}|null}], placement}`;
  a plain server answers 404 here. Router also serves `/v1/db`, `/v1/collections`, REST docs and kv; `/v1/changes`, live, sync, blobs are 501.
  Router sends CORS headers like the server.

## Console requirements (web/)
- Keep: vanilla ES modules, no build step for the UI itself (vendor/ is the compiled client), themes (system/light/dark + accents + density), login/setup/logout, database selector, command palette, all current views.
- Rebuild for robustness: consistent layout, loading/empty/error states everywhere, keyboard shortcuts, responsive sidebar, accessible labels, no uncaught promise rejections, every destructive action confirmed.
- New/changed views: Replication (Raft status, peers table, leader, lag = commitIndex - appliedIndex and per-peer matchIndex lag, read-only banner, start-cluster commands), Sharding (router topology with per-shard health and stats, placement rule, "connect to a router" URL field, commands), Ask (provider + model picker from stats.ai.askProviders), Agents and MCP (AI providers manager: list, add from preset, key entry, test, set default, remove; shows ant sign-in state).
- Tests: extend web/test/check.mjs (node, against a live server) to cover every feature the console uses, and a browser pass (Chrome) over every view; report each result.
