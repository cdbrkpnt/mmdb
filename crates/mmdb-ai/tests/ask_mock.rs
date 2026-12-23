//! `ask` through the SDK's mock transport: no network, no credentials.

use std::sync::Arc;

use anthropic::transport::mock::MockHttpClient;
use mmdb_ai::{AnthropicAsk, LocalEmbedder, Provider};
use mmdb_core::ai::AskOptions;
use mmdb_core::request::execute;
use mmdb_core::{Engine, EngineOptions};
use mmdb_types::json;
use serde_json::json as j;

fn engine(name: &str) -> (Engine, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("mmdb-ai-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let e = Engine::open(&dir, EngineOptions::default()).unwrap();
    (e, dir)
}

fn message(content: serde_json::Value, stop: &str) -> serde_json::Value {
    j!({
        "id": "msg_test", "type": "message", "role": "assistant", "model": "claude-opus-5-6",
        "content": content, "stop_reason": stop, "stop_sequence": null, "stop_details": null,
        "usage": {"input_tokens": 120, "output_tokens": 30, "cache_creation_input_tokens": null, "cache_read_input_tokens": null,
                  "cache_creation": null, "server_tool_use": null, "service_tier": null, "inference_geo": null, "speed": null, "fallback_credit_outcome": null}
    })
}

#[test]
fn ask_runs_tools_and_refuses_writes_in_readonly_mode() {
    let (e, dir) = engine("ask");
    execute(&e, &json::from_json(&j!({"db": "shop", "insert": "orders", "docs": [{"_id": 1, "total": 10}, {"_id": 2, "total": 32}]})).unwrap()).unwrap();
    let mock = MockHttpClient::new();
    // turn 1: the model counts the orders; turn 2: it tries a write (refused); turn 3: it answers
    mock.push_json(200, message(j!([{"type": "tool_use", "id": "tu_1", "name": "run_request", "input": {"request": {"aggregate": "orders", "pipeline": [{"$group": {"_id": null, "total": {"$sum": "$total"}}}]}}}]), "tool_use").to_string());
    mock.push_json(
        200,
        message(j!([{"type": "tool_use", "id": "tu_2", "name": "run_request", "input": {"request": {"delete": "orders", "filter": {}}}}]), "tool_use")
            .to_string(),
    );
    mock.push_json(200, message(j!([{"type": "text", "text": "The two orders total 42."}]), "end_turn").to_string());
    let client = anthropic::Client::builder().api_key("test-key").http_client(mock.clone()).build().unwrap();
    let ask = AnthropicAsk::with_client(client, None, false, "medium").unwrap();
    e.set_ai(Some(Arc::new(Provider::new(Arc::new(LocalEmbedder::new()), Some(ask)))));

    let out = execute(&e, &json::from_json(&j!({"ask": "What do the orders total?", "db": "shop"})).unwrap()).unwrap();
    let out = json::to_json(&out);
    assert_eq!(out["answer"], "The two orders total 42.");
    let steps = out["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2, "{out}");
    assert_eq!(steps[0]["request"]["db"], "shop");
    assert_eq!(steps[0]["result"]["sample"][0]["total"], 42.0);
    assert!(steps[1]["result"].as_str().unwrap().contains("refused"), "{out}");
    assert_eq!(out["usage"]["inputTokens"], 360);
    assert_eq!(out["model"], "claude-opus-5-6");
    // the refused delete never ran
    let c = execute(&e, &json::from_json(&j!({"count": "orders", "db": "shop"})).unwrap()).unwrap();
    assert_eq!(json::to_json(&c)["count"], 2);
    // the requests carried the beta header and the fallback setting
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 3);
    let body: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(body["fallbacks"], "default");
    assert_eq!(body["output_config"]["effort"], "medium");
    assert_eq!(body["tools"].as_array().unwrap().len(), 3);
    assert!(reqs[0].headers.get("anthropic-beta").map(|h| h.to_str().unwrap().contains("server-side-fallback")).unwrap_or(false));
    // stats reports the provider
    let st = json::to_json(&e.stats());
    assert_eq!(st["ai"]["askAvailable"], true);
    assert_eq!(st["ai"]["embedProvider"], "local-hash-256");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ask_without_provider_is_a_clear_error() {
    let (e, dir) = engine("noask");
    let err = execute(&e, &json::from_json(&j!({"ask": "anything"})).unwrap()).unwrap_err();
    assert!(err.to_string().contains("no AI provider"), "{err}");
    e.set_ai(Some(Arc::new(Provider::new(Arc::new(LocalEmbedder::new()), None))));
    let err = execute(&e, &json::from_json(&j!({"ask": "anything"})).unwrap()).unwrap_err();
    assert!(err.to_string().contains("ANTHROPIC_API_KEY"), "{err}");
    let _ = AskOptions::default();
    let _ = std::fs::remove_dir_all(&dir);
}
