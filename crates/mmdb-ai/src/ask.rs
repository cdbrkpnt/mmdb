//! Natural-language questions over the data, answered by Claude through a
//! manual tool loop: the model inspects collections and runs mmdb request
//! documents, and every request it ran is returned with the answer.

use std::time::Instant;

use anthropic::types::beta::messages::{
    BetaEffortLevel, BetaFallbacksParam, BetaMessage, BetaMessageParam, BetaOutputConfig, BetaStopReason, BetaTool, BetaToolInputSchema,
    BetaToolResultBlockParam, MessageCreateParams,
};
use anthropic::Client;
use mmdb_core::ai::{AskOptions, AskResult, AskStep};
use mmdb_core::{Engine, EngineError, Result};
use mmdb_types::{json, time, Document, Value};
use serde_json::{json as j, Value as J};

pub const DEFAULT_MODEL: &str = "claude-opus-5-6";
const MAX_TOOL_TEXT: usize = 12 * 1024;

/// Request ops that change data; refused in readonly mode.
pub const MUTATING_OPS: &[&str] = &[
    "insert",
    "update",
    "updateOne",
    "replace",
    "delete",
    "deleteOne",
    "put",
    "del",
    "createCollection",
    "dropCollection",
    "createDatabase",
    "dropDatabase",
    "createIndex",
    "dropIndex",
    "createFunction",
    "dropFunction",
    "createTrigger",
    "dropTrigger",
    "runTriggers",
    "runEmbeddings",
    "remember",
    "forget",
    "transaction",
    "sync",
    "live",
    "maintenance",
    "callFunction",
];

const OPTION_KEYS: &[&str] = &["db", "asOf", "isolation", "explain"];

pub struct AnthropicAsk {
    client: Client,
    model: String,
    stream: bool,
    effort: BetaEffortLevel,
    runtime: tokio::runtime::Runtime,
}

impl AnthropicAsk {
    /// Credentials come from the environment or the `ant` sign-in.
    pub fn from_env(model: Option<String>, stream: bool, effort: &str) -> anyhow::Result<AnthropicAsk> {
        let client = Client::from_env()?;
        Self::with_client(client, model, stream, effort)
    }

    pub fn with_client(client: Client, model: Option<String>, stream: bool, effort: &str) -> anyhow::Result<AnthropicAsk> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let effort = match effort {
            "low" => BetaEffortLevel::Low,
            "high" => BetaEffortLevel::High,
            "xhigh" => BetaEffortLevel::XHigh,
            "max" => BetaEffortLevel::Max,
            _ => BetaEffortLevel::Medium,
        };
        Ok(AnthropicAsk { client, model: model.unwrap_or_else(|| DEFAULT_MODEL.to_string()), stream, effort, runtime })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn ask(&self, engine: &Engine, db: &str, question: &str, opts: &AskOptions) -> Result<AskResult> {
        let fut = self.run(engine, db, question, opts);
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(|| self.runtime.block_on(fut))
        } else {
            self.runtime.block_on(fut)
        }
    }

    async fn run(&self, engine: &Engine, db: &str, question: &str, opts: &AskOptions) -> Result<AskResult> {
        let context = schema_context(engine, db, opts.collections.as_deref());
        let system = system_prompt(db, &context, opts);
        let mut params = MessageCreateParams::new(self.model.clone(), [BetaMessageParam::user(question)], 16000)
            .system(system)
            .output_config(BetaOutputConfig::new().effort(self.effort.clone()))
            .add_beta("server-side-fallback-2026-07-01")
            .fallbacks(BetaFallbacksParam::Default);
        for t in tools() {
            params = params.add_tool(t);
        }
        let mut steps: Vec<AskStep> = Vec::new();
        let mut input_tokens = 0i64;
        let mut output_tokens = 0i64;
        let mut model_used;
        let max_turns = opts.max_steps + 1;
        for turn in 0..=max_turns {
            let mut reply: BetaMessage = if self.stream {
                let stream = self.client.beta().messages().create_stream(params.clone()).accumulate().await.map_err(api_err)?;
                stream.final_message().await.map_err(api_err)?
            } else {
                self.client.beta().messages().create(&params).await.map_err(api_err)?
            };
            input_tokens += reply.usage.input_tokens;
            output_tokens += reply.usage.output_tokens;
            model_used = reply.model.to_string();
            // Content before the last fallback block came from a model that refused.
            if let Some(pos) = reply.content.iter().rposition(|b| b.kind() == "fallback") {
                reply.content.drain(..pos);
            }
            reply.content.retain(|b| match b {
                anthropic::types::beta::messages::BetaContentBlock::Text(t) => !t.text.is_empty(),
                _ => true,
            });
            match reply.stop_reason.clone() {
                Some(BetaStopReason::ToolUse) => {
                    if turn >= max_turns {
                        let answer = non_empty(reply.text(), "I ran out of steps before reaching an answer; raise maxSteps or narrow the question.");
                        return Ok(AskResult { answer, steps, model: model_used, usage: usage_value(input_tokens, output_tokens) });
                    }
                    let mut results: Vec<BetaToolResultBlockParam> = Vec::new();
                    for call in reply.tool_uses() {
                        let started = Instant::now();
                        let (text, is_error, step) = run_tool(engine, db, opts, &call.name, &call.input);
                        if let Some(mut s) = step {
                            s.elapsed_ms = started.elapsed().as_millis() as u64;
                            steps.push(s);
                        }
                        results.push(if is_error { call.error_result(text) } else { call.result(text) });
                    }
                    params = params.add_message(reply).add_message(BetaMessageParam::user(results));
                }
                Some(BetaStopReason::PauseTurn) => params = params.add_message(reply),
                Some(BetaStopReason::EndTurn) | Some(BetaStopReason::StopSequence) => {
                    let answer = non_empty(reply.text(), "The model returned no text.");
                    return Ok(AskResult { answer, steps, model: model_used, usage: usage_value(input_tokens, output_tokens) });
                }
                Some(BetaStopReason::MaxTokens) => {
                    let answer = format!("{}\n\n[answer cut off at the output token limit]", reply.text());
                    return Ok(AskResult { answer, steps, model: model_used, usage: usage_value(input_tokens, output_tokens) });
                }
                Some(BetaStopReason::Refusal) => {
                    let detail = reply.stop_details.as_ref().map(|d| format!("{d:?}")).unwrap_or_default();
                    return Err(EngineError::Other(format!("the model declined to answer this question ({detail})")));
                }
                other => return Err(EngineError::Other(format!("unexpected stop reason {other:?}"))),
            }
        }
        Err(EngineError::Other("ask loop ended without an answer".into()))
    }
}

fn api_err(e: impl std::fmt::Display) -> EngineError {
    EngineError::Other(format!("anthropic: {e}"))
}

fn non_empty(s: String, fallback: &str) -> String {
    if s.trim().is_empty() {
        fallback.to_string()
    } else {
        s
    }
}

fn usage_value(input: i64, output: i64) -> Value {
    let mut m = Document::new();
    m.insert("inputTokens".into(), Value::Int(input));
    m.insert("outputTokens".into(), Value::Int(output));
    Value::Map(m)
}

fn tools() -> Vec<BetaTool> {
    let schema = |v: J| BetaToolInputSchema::try_from(v).expect("static tool schema");
    vec![
        BetaTool::new("list_collections", schema(j!({"type": "object", "properties": {}})))
            .description("List the collections of the current database with their document counts and index definitions."),
        BetaTool::new("describe_collection", schema(j!({"type": "object", "properties": {"collection": {"type": "string", "description": "Collection name"}}, "required": ["collection"]})))
            .description("Inferred shape of a collection: every field path with its types and how many documents carry it, plus indexes and a few sample documents."),
        BetaTool::new(
            "run_request",
            schema(j!({"type": "object", "properties": {"request": {"type": "object", "description": "An mmdb request document, e.g. {\"find\": \"orders\", \"filter\": {...}, \"limit\": 20} or {\"aggregate\": \"orders\", \"pipeline\": [...]}"}}, "required": ["request"]})),
        )
        .description("Run one mmdb request document against the current database and return its result as JSON. Prefer indexed fields in filters, always set a limit on find, and use aggregate with $group for totals. Mutating operations are refused in readonly mode."),
    ]
}

/// Execute a tool call. Returns (text for the model, is_error, step record).
fn run_tool(engine: &Engine, db: &str, opts: &AskOptions, name: &str, input: &J) -> (String, bool, Option<AskStep>) {
    match name {
        "list_collections" => {
            let v = list_collections_value(engine, db, opts.collections.as_deref());
            (clip(&v.to_string()), false, None)
        }
        "describe_collection" => {
            let coll = input.get("collection").and_then(|c| c.as_str()).unwrap_or("");
            match describe_collection(engine, db, coll) {
                Ok(v) => (clip(&v.to_string()), false, None),
                Err(e) => (e.to_string(), true, None),
            }
        }
        "run_request" => {
            let Some(req) = input.get("request").filter(|r| r.is_object()) else {
                return ("run_request needs {\"request\": {...}}".into(), true, None);
            };
            let mut req = req.clone();
            let op = op_name(&req).map(|s| s.to_string());
            if opts.readonly && op.as_deref().map(|o| MUTATING_OPS.contains(&o)).unwrap_or(false) {
                let msg = format!("refused: '{}' modifies data and this question is answered in readonly mode", op.as_deref().unwrap_or("?"));
                return (msg.clone(), true, Some(AskStep { request: json_to_value(&req), result_summary: Value::Text(msg), elapsed_ms: 0 }));
            }
            if let Some(o) = req.as_object_mut() {
                o.insert("db".into(), J::String(db.to_string()));
                if let Some(ns) = opts.as_of {
                    o.entry("asOf").or_insert(J::String(time::format_rfc3339(ns)));
                }
                if op.as_deref() == Some("find") && !o.contains_key("limit") {
                    o.insert("limit".into(), J::from(50));
                }
            }
            let request_value = json_to_value(&req);
            match mmdb_core::request::execute(engine, &request_value) {
                Ok(out) => {
                    let out_json = json::to_json(&out);
                    let summary = summarize(&out_json);
                    (
                        clip(&serde_json::to_string_pretty(&out_json).unwrap_or_default()),
                        false,
                        Some(AskStep { request: request_value, result_summary: json_to_value(&summary), elapsed_ms: 0 }),
                    )
                }
                Err(e) => {
                    (format!("error: {e}"), true, Some(AskStep { request: request_value, result_summary: Value::Text(format!("error: {e}")), elapsed_ms: 0 }))
                }
            }
        }
        other => (format!("unknown tool {other}"), true, None),
    }
}

fn op_name(req: &J) -> Option<&str> {
    req.as_object()?.keys().find(|k| !OPTION_KEYS.contains(&k.as_str())).map(|s| s.as_str())
}

fn json_to_value(v: &J) -> Value {
    json::from_json(v).unwrap_or(Value::Null)
}

fn clip(s: &str) -> String {
    if s.len() <= MAX_TOOL_TEXT {
        return s.to_string();
    }
    let mut cut = MAX_TOOL_TEXT;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n... [truncated: {} more bytes]", &s[..cut], s.len() - cut)
}

/// A compact view of a result for the step log: counts plus a few documents.
fn summarize(out: &J) -> J {
    if let Some(docs) = out.get("docs").and_then(|d| d.as_array()) {
        return j!({ "count": docs.len(), "sample": docs.iter().take(5).cloned().collect::<Vec<_>>() });
    }
    let s = out.to_string();
    if s.len() > 2000 {
        J::String(format!("{}...", &s[..2000]))
    } else {
        out.clone()
    }
}

fn collections_in(engine: &Engine, db: &str, only: Option<&[String]>) -> Vec<mmdb_core::catalog::CollectionMeta> {
    engine
        .list_collections()
        .into_iter()
        .filter(|c| c.database() == db)
        .filter(|c| match only {
            Some(list) => list.iter().any(|n| n == c.short_name() || *n == c.name),
            None => true,
        })
        .collect()
}

fn list_collections_value(engine: &Engine, db: &str, only: Option<&[String]>) -> J {
    let mut out = Vec::new();
    for c in collections_in(engine, db, only) {
        let count = mmdb_core::request::execute(engine, &json_to_value(&j!({"count": c.name})))
            .ok()
            .and_then(|v| json::to_json(&v).get("count").cloned())
            .unwrap_or(J::Null);
        let indexes: Vec<J> = engine.list_indexes(&c.name).unwrap_or_default().iter().map(|i| serde_json::to_value(i).unwrap_or(J::Null)).collect();
        out.push(j!({"collection": c.short_name(), "documents": count, "indexes": indexes, "mergeable": c.mergeable, "timeseries": c.timeseries.is_some()}));
    }
    j!({"database": db, "collections": out})
}

fn describe_collection(engine: &Engine, db: &str, coll: &str) -> Result<J> {
    let full = mmdb_core::Engine::qualify(Some(db), coll)?;
    let shapes = json::to_json(&engine.shapes(&full)?);
    let sample = mmdb_core::request::execute(engine, &json_to_value(&j!({"find": full, "limit": 3})))?;
    let indexes: Vec<J> = engine.list_indexes(&full)?.iter().map(|i| serde_json::to_value(i).unwrap_or(J::Null)).collect();
    Ok(
        j!({"collection": coll, "paths": shapes.get("paths").cloned().unwrap_or(J::Null), "documents": shapes.get("documents").cloned().unwrap_or(J::Null), "indexes": indexes, "sample": json::to_json(&sample).get("docs").cloned().unwrap_or(J::Null)}),
    )
}

/// Shapes of the relevant collections, kept small enough for a prompt.
fn schema_context(engine: &Engine, db: &str, only: Option<&[String]>) -> String {
    let mut out = String::new();
    for c in collections_in(engine, db, only) {
        let Ok(shapes) = engine.shapes(&c.name) else { continue };
        let sj = json::to_json(&shapes);
        let docs = sj.get("documents").and_then(|d| d.as_i64()).unwrap_or(0);
        let mut fields: Vec<String> = Vec::new();
        if let Some(paths) = sj.get("paths").and_then(|p| p.as_object()) {
            for (path, types) in paths.iter().take(60) {
                let ty = types.as_object().map(|t| t.keys().cloned().collect::<Vec<_>>().join("|")).unwrap_or_default();
                fields.push(format!("{path}:{ty}"));
            }
        }
        let indexes: Vec<String> = engine.list_indexes(&c.name).unwrap_or_default().iter().map(|i| i.paths().join(",")).collect();
        out.push_str(&format!(
            "- {} ({docs} docs; indexes: {}): {}\n",
            c.short_name(),
            if indexes.is_empty() { "none".into() } else { indexes.join("; ") },
            fields.join(", ")
        ));
        if out.len() > 24_000 {
            out.push_str("- ... (more collections omitted; use list_collections)\n");
            break;
        }
    }
    if out.is_empty() {
        out.push_str("(no collections yet)\n");
    }
    out
}

fn system_prompt(db: &str, context: &str, opts: &AskOptions) -> String {
    let mode = if opts.readonly {
        "Readonly: never attempt to modify data."
    } else {
        "Writes are allowed when the user clearly asks for them; confirm what you changed."
    };
    let as_of = opts.as_of.map(|ns| format!("All reads are pinned to {} (time travel).", time::format_rfc3339(ns))).unwrap_or_default();
    format!(
        "You answer questions about data stored in mmdb, a multi-model NoSQL database, by running its JSON request documents with the run_request tool. Database: `{db}`. {mode} {as_of}

Request language cheat sheet (always include a limit on find; never guess field names, use describe_collection when unsure):
- Find: {{\"find\": \"coll\", \"filter\": {{...}}, \"sort\": {{\"field\": -1}}, \"project\": {{\"field\": 1}}, \"limit\": 20, \"skip\": 0}}
- Count: {{\"count\": \"coll\", \"filter\": {{...}}}}
- Aggregate: {{\"aggregate\": \"coll\", \"pipeline\": [ {{\"$match\": {{...}}}}, {{\"$group\": {{\"_id\": \"$field\", \"total\": {{\"$sum\": \"$amount\"}}, \"n\": {{\"$count\": {{}}}}}}}}, {{\"$sort\": {{\"total\": -1}}}}, {{\"$limit\": 10}} ]}}
- Filter operators: $eq $ne $gt $gte $lt $lte $in $nin $exists $regex $all $elemMatch $size $and $or $not $text $near $geoWithin $within (time window, e.g. {{\"ts\": {{\"$within\": \"7d\"}}}})
- Stages: $match $project $addFields $unset $unwind $group $sort $limit $skip $count $lookup (from/localField/foreignField/as) $traverse (graph over $ref fields) $search (text+vector hybrid) $knn $facet $bucket $window.$timeBucket (path,size,output) $downsample
- Accumulators: $sum $avg $min $max $first $last $push $addToSet $count $stdDevPop $median
- Expressions: \"$field\", $add $subtract $multiply $divide $concat $cond $ifNull $dateTrunc $year $month $toLower $size
- Extended JSON: dates look like {{\"$date\": \"2026-12-22T10:00:00Z\"}}, references like {{\"$ref\": {{\"coll\": \"users\", \"id\": \"u1\"}}}}
- Time travel: add \"asOf\": \"<RFC 3339>\" to a request. History: {{\"history\": \"coll\", \"id\": ...}}

Collections in this database (field:type):
{context}
Work in as few requests as possible, then answer in plain language with the key numbers. If the data cannot answer the question, say so and say what is missing. Do not invent values."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn op_detection_and_readonly_set() {
        assert_eq!(op_name(&j!({"db": "x", "find": "a"})), Some("find"));
        assert!(MUTATING_OPS.contains(&"insert"));
        assert!(!MUTATING_OPS.contains(&"aggregate"));
        assert!(clip(&"x".repeat(20_000)).contains("truncated"));
    }
}
