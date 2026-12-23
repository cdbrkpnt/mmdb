# v0.3 contract: agentic capabilities

Three parallel work streams. Code to this; report gaps.

## A. MCP server — crate `crates/mmdb-mcp` (owner: MCP agent)

Model Context Protocol (spec 2025-06-18) implemented by hand with serde_json (no new deps beyond workspace tokio/axum/serde_json/anyhow/mmdb-core/mmdb-types):
- JSON-RPC 2.0 methods: `initialize` (protocolVersion "2025-06-18", capabilities {tools:{}, resources:{}}, serverInfo {name:"mmdb", version}), `notifications/initialized`, `ping`, `tools/list`, `tools/call`, `resources/list` (one resource per collection: `mmdb://<db>/<collection>` with the shapes summary as text), `resources/read`.
- Tools (each with a JSON Schema `inputSchema` and a one-paragraph description written for an LLM reader): `list_databases`, `list_collections {db}`, `describe_collection {db, collection}` (shapes + indexes + count), `find {db, collection, filter?, sort?, projection?, limit?(default 50, max 500), skip?, asOf?}`, `aggregate {db, collection, pipeline, limit?}`, `count`, `search {db, collection, text?, vector?, path?, k?, filter?}` (hybrid `$search` or `$knn`), `insert {db, collection, docs}`, `update {db, collection, filter, patch, upsert?, multi?}`, `delete {db, collection, filter, multi?}`, `history {db, collection, id, limit?}`, `kv_get/kv_put/kv_scan`, `explain`, `recall {db, query, k?}` and `remember {db, text, metadata?}` (forwarded to the engine ops of stream B; return a clear error if they are unavailable), `run_request {request}` (raw request document, admin only), `stats`.
- Results: `content: [{type:"text", text: <pretty JSON, truncated to 60 KB with a note>}]`, `isError: true` on engine errors with the engine's message.
- Transports: (1) stdio: `pub fn run_stdio(engine: Arc<Engine>, readonly: bool) -> anyhow::Result<()>` reading newline-delimited JSON-RPC from stdin (also accept Content-Length framing if the first byte is 'C'); (2) Streamable HTTP: `pub fn routes() -> axum::Router<AppState-free state>`: expose `pub fn router(engine: Arc<Engine>, opts: McpOptions{readonly: bool, token: Option<String>}) -> axum::Router` that serves `POST /mcp` (JSON-RPC request → JSON response; batch arrays supported) and `GET /mcp` (405 or an SSE keep-alive stream with no events, so clients that probe GET don't fail); the lead mounts it in mmdb-server under `/mcp` and protects it with the server's bearer/session auth (sessions carry roles; readonly tools only for `reader`).
- `readonly` hides mutating tools. Every tool call is logged at debug level with its name and duration.
- CLI (the lead wires it): `mmdb mcp <store|url> [--readonly]` runs stdio against a local store, or proxies to a server's `/mcp` when given a URL (then the CLI just forwards JSON-RPC lines over HTTP with the bearer token).
- Tests: a unit test driving `initialize`, `tools/list`, `tools/call find` and an error case through the JSON-RPC handler on a temp engine; an HTTP test through the axum router.

## B. In-database AI — crate `crates/mmdb-ai` + hooks in `crates/mmdb-core` (owner: AI agent)

Core gets a provider trait so it never depends on an SDK:
```rust
// crates/mmdb-core/src/ai.rs
pub trait AiProvider: Send + Sync {
    fn name(&self) -> String;
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;           // batch; dims fixed per provider
    fn embed_dims(&self) -> usize;
    fn ask(&self, engine: &Engine, db: &str, question: &str, opts: &AskOptions) -> Result<AskResult>;
}
pub struct AskOptions { pub max_steps: usize /*default 6*/, pub readonly: bool /*default true*/, pub collections: Option<Vec<String>>, pub as_of: Option<i64> }
pub struct AskResult { pub answer: String, pub steps: Vec<AskStep{ request: Value, result_summary: Value, elapsed_ms: u64 }>, pub model: String, pub usage: Value }
impl Engine { pub fn set_ai(&self, p: Option<Arc<dyn AiProvider>>); pub fn ai(&self) -> Option<Arc<dyn AiProvider>>; }
```
Request ops (request.rs, all honouring `db`): `{"ask": "question", "db", "collections"?, "maxSteps"?, "readonly"? (default true), "asOf"?}` → `{answer, steps, model, usage}`; `{"embed": ["text", ...]}` → `{vectors, dims, provider}`; `{"remember": {"text", "metadata"?, "id"?}, "db"}` → stores into collection `<db>.memories` ({_id, text, metadata, embedding (if a provider exists), createdAt}) and returns the id; `{"recall": {"query", "k"? (10), "filter"?, "recency"? ("30d" half-life)}, "db"}` → hybrid: vector k-NN on `embedding` when a provider exists, text search otherwise, fused with recency; returns `{memories:[{_id,text,metadata,createdAt,score}]}`; `{"forget": {"id"|"filter"}, "db"}`.
Collection option `embed: {paths: ["title","body"], into: "embedding", provider?: "default"}` (CollectionMeta field, serde default): a background **embedding runner** in core (`ai::start_embedding_runner(engine)` like the trigger runner) follows the change log and, for insert/update events on such collections where the source text changed, computes the embedding through the provider and writes it into `into` with a `$set` that does not retrigger itself (skip events whose only change is `into`; keep a `_embedHash` of the source text in the document to detect staleness). A `createIndex kind vector path <into>` is created automatically when the option is set and no vector index exists on `into`.
Webhook triggers: `createTrigger` gains `webhook: "https://..."` as an alternative to `function`; the trigger runner POSTs `{trigger, collection, id, op, doc, ts}` JSON with a 5 s timeout via ureq (add it to core deps; already cached), retries once, logs failures.
Providers in `crates/mmdb-ai`:
- `LocalEmbedder` (no network): feature-hashing of unigram+bigram tokens into 256 dims with L2 normalisation; `name()="local-hash-256"`. Always available; used when no API provider is configured.
- `VoyageEmbedder` (`VOYAGE_API_KEY`, model `voyage-3-large` or `MMDB_EMBED_MODEL`), `OpenAiCompatEmbedder` (`MMDB_EMBED_URL` + `MMDB_EMBED_API_KEY` + model), both via ureq.
- `AnthropicAsk`: uses the official `anthropic` Rust SDK (cargo add anthropic; `Client::from_env()`), model `claude-opus-5-6` (override `MMDB_ASK_MODEL`), adaptive thinking (omit the thinking field), `output_config.effort` medium by default, beta `server-side-fallback-2026-07-01` with `fallbacks: default`, streaming via the SDK with the final message assembled, and a manual tool loop (the Rust SDK has no tool runner; read `rust/claude-api/tool-use.md` in the claude-api skill base directory /tmp/claude-1000/bundled-skills/2.1.355/6a4532f1daa60826d957925d10d85c88/claude-api for the exact API) with tools: `list_collections`, `describe_collection`, `run_request` (strict JSON schema: {request: object}; readonly mode rejects mutating ops), `final_answer` not needed: the loop ends on end_turn and the last text is the answer. System prompt includes the mmdb request-language cheat sheet (ops, filter operators, stages) and the shapes of the relevant collections, and tells the model to prefer indexed fields and `limit`. Handle `stop_reason == "refusal"` and `max_tokens`. Token usage returned in `AskResult.usage`.
- `ai::Config::from_env()` chooses providers; `mmdb_ai::install(engine: &Engine)` sets the provider; the lead wires it into the CLI (`serve --ai` default on; `--embed-provider local|voyage|openai`).
- Tests: local embedder determinism and dims; remember/recall round trip with the local embedder on a temp engine; webhook trigger test with a tiny axum receiver; an `ask` test that uses the SDK mock (`cargo add --dev anthropic --features test-util`, `MockHttpClient`, queue a message with a tool_use then a text reply) so no network is needed.
- Docs: `docs/API.md` sections for the new ops, collection `embed` option, env vars, auth note: credentials via `ant auth login   # or set ANTHROPIC_API_KEY, ant CLI: https://platform.claude.com/docs/en/cli-sdks-libraries/cli/quickstart`.

## C. Console, client and docs (owner: UI agent)

- JS client: `db.ask(question, opts)`, `db.embed(texts)`, `db.memory.remember/recall/forget`, `db.mcpUrl()`.
- Console views: **Ask** (chat-like: question box, streaming-less answer card, expandable "queries the model ran" with each request and result summary, readonly toggle, collection scope picker, history of questions in localStorage); **Memory** (remember form, recall search with scores, list/forget); **Agents** page (MCP: connection snippets for Claude Code `claude mcp add`, Claude Desktop config JSON, generic HTTP; tool list fetched from `POST /mcp tools/list`; status of AI providers from `{"stats":true}` which gains an `ai` field {askProvider, embedProvider, dims}); triggers form gains a webhook URL option; collection creation gains the `embed` option.
- Docs site pages (docs/site): `guides/agents-and-mcp.md`, `guides/ask-and-memory.md`, `guides/embeddings.md`, reference rows for the new ops; rebuild `web/docs` with `node scripts/build-docs.mjs`.
