---
title: Ask and memory
section: guides
order: 19
summary: Natural-language questions answered from your data with every query shown, and remember/recall primitives for agent memory with hybrid retrieval and recency.
---

## Ask

`ask` turns a question into request documents, runs them, and answers. The model sees the shapes of the collections in the database (not the documents), prefers indexed fields and bounded `limit`s, and may run up to `maxSteps` requests (default 6). Every request it ran comes back in `steps` with a result summary and timing, so the answer can be audited and each query re-run in the console.

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"db": "shop", "ask": "Which customers spent the most in the last 30 days, and what did they buy?"}'
```
```cli
mmdb exec ./data '{"db": "shop", "ask": "How many orders are pending per customer?", "collections": ["orders"]}'
```
```js
const r = await db.ask("Which customers spent the most in the last 30 days?", { collections: ["orders", "customers"] });
console.log(r.answer);
for (const s of r.steps) console.log(s.request, s.result_summary, `${s.elapsed_ms} ms`);
```
:::

Response:

```json
{ "answer": "Acme spent 4,210 across 17 orders ...", "steps": [{ "request": { "aggregate": "orders", "pipeline": [ ... ] }, "result_summary": { "docs": 5 }, "elapsed_ms": 12 }], "model": "claude-opus-5-6", "usage": { "input_tokens": 2310, "output_tokens": 412 } }
```

| Option | Meaning |
|--------|---------|
| `collections` | restrict the model to these collections |
| `maxSteps` | maximum request documents it may run (default 6) |
| `readonly` | default `true`; set `false` to let it insert, update or delete |
| `asOf` | answer from the data as it was at that instant (time travel) |
| `provider` | which configured provider answers: `anthropic`, `deepseek`, `openai`, `ollama`, ... (default: the server's default) |
| `model` | override that provider's model for this question |

## Providers

`ask` can use several language models side by side. Two kinds exist:

- **`anthropic`**: Claude through the official Rust SDK (default model `claude-opus-5-6`, adaptive thinking, server-side refusal fallbacks). Credentials come from `ant auth login` or `ANTHROPIC_API_KEY`.
- **`openai`**: any OpenAI-compatible `/chat/completions` API with function calling. Presets exist for DeepSeek, OpenAI, Groq, OpenRouter, Mistral, Gemini and Ollama; any other endpoint (vLLM, LM Studio, a proxy) works with its base URL.

Three ways to configure them, later ones overriding earlier ones by id:

:::tabs
```bash
# 1. environment variables, read at start-up
export DEEPSEEK_API_KEY=sk-...            # adds provider "deepseek" (deepseek-chat)
export OPENAI_API_KEY=sk-...              # adds "openai" (gpt-4.1)
export OLLAMA_MODEL=llama3.1              # adds "ollama" at http://127.0.0.1:11434
export MMDB_ASK_PROVIDER=deepseek         # default provider
mmdb serve ./data
```
```json
// 2. the config file: $XDG_CONFIG_HOME/mmdb/ai.json (or MMDB_AI_CONFIG), mode 0600
{
  "default": "deepseek",
  "providers": [
    { "id": "deepseek", "kind": "openai", "url": "https://api.deepseek.com/v1", "apiKey": "env:DEEPSEEK_API_KEY", "model": "deepseek-chat" },
    { "id": "local", "kind": "openai", "url": "http://127.0.0.1:11434/v1", "model": "qwen2.5:14b" },
    { "id": "anthropic", "kind": "anthropic", "model": "claude-opus-5-6" }
  ]
}
```
```curl
# 3. the admin API (what the console's Agents and MCP page uses); applied live, no restart
curl -s -XPUT localhost:7777/v1/ai/providers/deepseek -H "Authorization: Bearer $TOKEN" \
  -d '{"kind": "openai", "url": "https://api.deepseek.com/v1", "apiKey": "sk-...", "model": "deepseek-chat", "default": true}'
curl -s localhost:7777/v1/ai/providers -H "Authorization: Bearer $TOKEN"      # keys are never returned
curl -s -XPOST localhost:7777/v1/ai/providers/default -H "Authorization: Bearer $TOKEN" -d '{"id": "anthropic"}'
curl -s -XDELETE localhost:7777/v1/ai/providers/deepseek -H "Authorization: Bearer $TOKEN"
```
:::

`PUT` answers with a `test` result: it asks the new provider one tiny question so a wrong key or unreachable host shows up immediately. `{"stats": true}` lists the active providers under `ai.askProviders`, and the console's Ask view offers them in a picker.

> **Note:** Without any provider the request fails with `unsupported` and says how to add one. A provider's own failure (invalid key, unreachable host, quota) is returned as the request's error message with the provider id in front.

## Memory

Agents need to keep what they learn. `remember` stores a text with optional metadata in the `memories` collection of the database, embedding it when an embedding provider exists. `recall` ranks memories by meaning (vector similarity when embeddings exist, BM25 text relevance otherwise) fused with a recency decay, and `forget` removes them.

:::tabs
```curl
curl -s -XPOST localhost:7777/v1/db -d '{"db": "agent", "remember": {"text": "The customer prefers email and wants PDF invoices.", "metadata": {"customer": "acme", "tags": ["preference"]}}}'
curl -s -XPOST localhost:7777/v1/db -d '{"db": "agent", "recall": {"query": "how should I send invoices to acme?", "k": 5, "recency": "30d"}}'
curl -s -XPOST localhost:7777/v1/db -d '{"db": "agent", "forget": {"filter": {"metadata.customer": "acme"}}}'
```
```cli
mmdb exec ./data '{"db": "agent", "remember": {"text": "Weekly report goes out on Mondays."}}'
mmdb exec ./data '{"db": "agent", "recall": {"query": "when is the report due", "k": 3}}'
```
```js
const id = await db.memory.remember("The customer prefers email and wants PDF invoices.", { customer: "acme" });
const hits = await db.memory.recall("how should I send invoices to acme?", { k: 5, recency: "30d" });
await db.memory.forget(id);                      // or db.memory.forget({ filter: { "metadata.customer": "acme" } })
```
:::

`recall` returns `{memories: [{_id, text, metadata, createdAt, score}]}`. Memories are ordinary documents: they keep history, appear in change streams, can be synced to devices in a mergeable collection, and can be queried with `find` and pipelines like anything else.

### Retrieval

The score is a reciprocal-rank fusion of up to three rankings: vector k-NN over `embedding` (when present), `$text` relevance over `text`, and recency with the given half-life (default 30 days). A `filter` narrows candidates before ranking, for example to one customer or one tag.
