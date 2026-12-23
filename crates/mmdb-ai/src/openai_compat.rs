//! `ask` through any OpenAI-compatible `/chat/completions` endpoint with
//! function calling: DeepSeek, OpenAI, Groq, OpenRouter, Mistral, Gemini's
//! compatibility API, Ollama, vLLM, LM Studio and others. Blocking HTTP via
//! ureq; no SDK.

use std::time::{Duration, Instant};

use mmdb_core::ai::{AskOptions, AskResult, AskStep};
use mmdb_core::{Engine, EngineError, Result};
use serde_json::{json as j, Value as J};

use crate::ask::{non_empty, run_tool, schema_context, system_prompt, tool_specs, usage_value, AskBackend};

pub struct OpenAiCompatAsk {
    id: String,
    url: String,
    api_key: Option<String>,
    model: String,
    agent: ureq::Agent,
}

impl OpenAiCompatAsk {
    /// `url` is the API base, e.g. `https://api.deepseek.com/v1`; the path
    /// `/chat/completions` is appended unless `url` already ends with it.
    pub fn new(id: impl Into<String>, url: impl Into<String>, api_key: Option<String>, model: impl Into<String>) -> OpenAiCompatAsk {
        let mut url: String = url.into();
        while url.ends_with('/') {
            url.pop();
        }
        if !url.ends_with("/chat/completions") {
            url.push_str("/chat/completions");
        }
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(180)).build();
        OpenAiCompatAsk { id: id.into(), url, api_key: api_key.filter(|k| !k.trim().is_empty()), model: model.into(), agent }
    }

    fn post(&self, body: &J) -> Result<J> {
        let mut req = self.agent.post(&self.url).set("content-type", "application/json");
        if let Some(k) = &self.api_key {
            req = req.set("authorization", &format!("Bearer {k}"));
        }
        match req.send_json(body) {
            Ok(resp) => resp.into_json::<J>().map_err(|e| EngineError::Other(format!("{}: bad JSON from {}: {e}", self.id, self.url))),
            Err(ureq::Error::Status(code, resp)) => {
                let text = resp.into_string().unwrap_or_default();
                let msg = serde_json::from_str::<J>(&text)
                    .ok()
                    .and_then(|v| v.pointer("/error/message").and_then(|m| m.as_str()).map(|s| s.to_string()))
                    .unwrap_or_else(|| text.chars().take(300).collect());
                Err(EngineError::Other(format!("{}: HTTP {code}: {msg}", self.id)))
            }
            Err(e) => Err(EngineError::Other(format!("{}: {e}", self.id))),
        }
    }
}

fn tools_json() -> Vec<J> {
    tool_specs().into_iter().map(|t| j!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.schema}})).collect()
}

impl AskBackend for OpenAiCompatAsk {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> &str {
        "openai"
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn url(&self) -> Option<&str> {
        Some(&self.url)
    }
    fn ask(&self, engine: &Engine, db: &str, question: &str, opts: &AskOptions) -> Result<AskResult> {
        let model = opts.model.clone().unwrap_or_else(|| self.model.clone());
        let context = schema_context(engine, db, opts.collections.as_deref());
        let mut messages = vec![j!({"role": "system", "content": system_prompt(db, &context, opts)}), j!({"role": "user", "content": question})];
        let tools = tools_json();
        let mut steps: Vec<AskStep> = Vec::new();
        let (mut input_tokens, mut output_tokens) = (0i64, 0i64);
        let mut model_used = model.clone();
        let max_turns = opts.max_steps + 1;
        for turn in 0..=max_turns {
            let body = j!({"model": model, "messages": messages, "tools": tools, "tool_choice": "auto", "max_tokens": 8192});
            let reply = self.post(&body)?;
            if let Some(u) = reply.get("usage") {
                input_tokens += u.get("prompt_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
                output_tokens += u.get("completion_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
            }
            if let Some(m) = reply.get("model").and_then(|m| m.as_str()) {
                model_used = m.to_string();
            }
            let choice = reply.pointer("/choices/0").cloned().ok_or_else(|| EngineError::Other(format!("{}: response has no choices", self.id)))?;
            let message = choice.get("message").cloned().unwrap_or(J::Null);
            let finish = choice.get("finish_reason").and_then(|f| f.as_str()).unwrap_or("stop").to_string();
            let text = match message.get("content") {
                Some(J::String(s)) => s.clone(),
                Some(J::Array(parts)) => parts.iter().filter_map(|p| p.get("text").and_then(|t| t.as_str())).collect::<Vec<_>>().join(""),
                _ => String::new(),
            };
            let calls: Vec<J> = message.get("tool_calls").and_then(|c| c.as_array()).cloned().unwrap_or_default();
            if calls.is_empty() {
                let answer = if finish == "length" {
                    format!("{text}\n\n[answer cut off at the output token limit]")
                } else {
                    non_empty(text, "The model returned no text.")
                };
                return Ok(AskResult { answer, steps, model: model_used, usage: usage_value(input_tokens, output_tokens) });
            }
            if turn >= max_turns {
                let answer = non_empty(text, "I ran out of steps before reaching an answer; raise maxSteps or narrow the question.");
                return Ok(AskResult { answer, steps, model: model_used, usage: usage_value(input_tokens, output_tokens) });
            }
            // Echo the assistant turn without provider-specific extras (reasoning fields etc.).
            let mut assistant = j!({"role": "assistant", "tool_calls": calls});
            if !text.is_empty() {
                assistant["content"] = J::String(text);
            } else {
                assistant["content"] = J::Null;
            }
            messages.push(assistant);
            for call in &calls {
                let id = call.get("id").and_then(|i| i.as_str()).unwrap_or("call").to_string();
                let name = call.pointer("/function/name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                let args_raw = call.pointer("/function/arguments").cloned().unwrap_or(J::Null);
                let input = match args_raw {
                    J::String(s) => serde_json::from_str::<J>(&s).unwrap_or_else(|_| j!({})),
                    J::Null => j!({}),
                    other => other,
                };
                let started = Instant::now();
                let (out, _is_error, step) = run_tool(engine, db, opts, &name, &input);
                if let Some(mut s) = step {
                    s.elapsed_ms = started.elapsed().as_millis() as u64;
                    steps.push(s);
                }
                messages.push(j!({"role": "tool", "tool_call_id": id, "content": out}));
            }
        }
        Err(EngineError::Other("ask loop ended without an answer".into()))
    }
}
