//! `ask` through Anthropic's official Rust SDK: Claude with server-side
//! fallbacks, adaptive thinking at the configured effort, streaming by
//! default.

use std::time::Instant;

use anthropic::types::beta::messages::{
    BetaEffortLevel, BetaFallbacksParam, BetaMessage, BetaMessageParam, BetaOutputConfig, BetaStopReason, BetaTool, BetaToolInputSchema,
    BetaToolResultBlockParam, MessageCreateParams,
};
use anthropic::Client;
use mmdb_core::ai::{AskOptions, AskResult, AskStep};
use mmdb_core::{Engine, EngineError, Result};

use crate::ask::{non_empty, run_tool, schema_context, system_prompt, tool_specs, usage_value, AskBackend, DEFAULT_MODEL};

pub struct AnthropicAsk {
    id: String,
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
        Ok(AnthropicAsk { id: "anthropic".into(), client, model: model.unwrap_or_else(|| DEFAULT_MODEL.to_string()), stream, effort, runtime })
    }

    /// Register under another provider id (default `anthropic`).
    pub fn with_id(mut self, id: impl Into<String>) -> AnthropicAsk {
        self.id = id.into();
        self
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
        let model = opts.model.clone().unwrap_or_else(|| self.model.clone());
        let mut params = MessageCreateParams::new(model, [BetaMessageParam::user(question)], 16000)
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

impl AskBackend for AnthropicAsk {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> &str {
        "anthropic"
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn ask(&self, engine: &Engine, db: &str, question: &str, opts: &AskOptions) -> Result<AskResult> {
        AnthropicAsk::ask(self, engine, db, question, opts)
    }
}

fn api_err(e: impl std::fmt::Display) -> EngineError {
    EngineError::Other(format!("anthropic: {e}"))
}

fn tools() -> Vec<BetaTool> {
    tool_specs()
        .into_iter()
        .map(|t| BetaTool::new(t.name, BetaToolInputSchema::try_from(t.schema).expect("static tool schema")).description(t.description))
        .collect()
}
