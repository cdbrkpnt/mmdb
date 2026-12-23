//! `ask` through an OpenAI-compatible endpoint served by a tiny in-process
//! HTTP server: checks the tool loop, the readonly guard and usage totals.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

use mmdb_ai::{LocalEmbedder, OpenAiCompatAsk, Provider};
use mmdb_core::request::execute;
use mmdb_core::{Engine, EngineOptions};
use mmdb_types::json;
use serde_json::{json as j, Value as J};

fn read_request(stream: &mut std::net::TcpStream) -> (String, J) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = stream.read(&mut tmp).unwrap();
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let len: usize = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
            while buf.len() < pos + 4 + len {
                let n = stream.read(&mut tmp).unwrap();
                buf.extend_from_slice(&tmp[..n]);
            }
            let body: J = serde_json::from_slice(&buf[pos + 4..pos + 4 + len]).unwrap();
            return (head, body);
        }
    }
}

fn reply(stream: &mut std::net::TcpStream, body: J) {
    let text = body.to_string();
    write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", text.len(), text).unwrap();
}

fn completion(message: J, finish: &str) -> J {
    j!({"id": "c1", "object": "chat.completion", "model": "deepseek-chat", "choices": [{"index": 0, "message": message, "finish_reason": finish}], "usage": {"prompt_tokens": 100, "completion_tokens": 20}})
}

#[test]
fn openai_compatible_tool_loop() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let mut seen: Vec<(String, J)> = Vec::new();
        // turn 1: aggregate; turn 2: a delete (refused); turn 3: final answer
        let turns = vec![
            completion(
                j!({"role": "assistant", "content": null, "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "run_request", "arguments": "{\"request\": {\"aggregate\": \"orders\", \"pipeline\": [{\"$group\": {\"_id\": null, \"total\": {\"$sum\": \"$total\"}}}]}}"}}]}),
                "tool_calls",
            ),
            completion(
                j!({"role": "assistant", "content": "", "tool_calls": [{"id": "call_2", "type": "function", "function": {"name": "run_request", "arguments": "{\"request\": {\"delete\": \"orders\", \"filter\": {}}}"}}]}),
                "tool_calls",
            ),
            completion(j!({"role": "assistant", "content": "The two orders total 42."}), "stop"),
        ];
        for t in turns {
            let (mut s, _) = listener.accept().unwrap();
            let (head, body) = read_request(&mut s);
            seen.push((head, body));
            reply(&mut s, t);
        }
        seen
    });
    let dir = std::env::temp_dir().join(format!("mmdb-ai-oai-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let e = Engine::open(&dir, EngineOptions::default()).unwrap();
    execute(&e, &json::from_json(&j!({"db": "shop", "insert": "orders", "docs": [{"_id": 1, "total": 10}, {"_id": 2, "total": 32}]})).unwrap()).unwrap();
    let ask = OpenAiCompatAsk::new("deepseek", format!("http://127.0.0.1:{port}/v1"), Some("sk-test".into()), "deepseek-chat");
    e.set_ai(Some(Arc::new(Provider::with_backends(Arc::new(LocalEmbedder::new()), vec![Arc::new(ask)], None))));

    let out = execute(&e, &json::from_json(&j!({"ask": "What do the orders total?", "db": "shop", "provider": "deepseek"})).unwrap()).unwrap();
    let out = json::to_json(&out);
    assert_eq!(out["answer"], "The two orders total 42.", "{out}");
    let steps = out["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2, "{out}");
    assert_eq!(steps[0]["result"]["sample"][0]["total"], 42.0);
    assert!(steps[1]["result"].as_str().unwrap().contains("refused"), "{out}");
    assert_eq!(out["usage"]["inputTokens"], 300);
    assert_eq!(out["model"], "deepseek-chat");
    let c = execute(&e, &json::from_json(&j!({"count": "orders", "db": "shop"})).unwrap()).unwrap();
    assert_eq!(json::to_json(&c)["count"], 2);

    let seen = server.join().unwrap();
    assert!(seen[0].0.contains("POST /v1/chat/completions"), "{}", seen[0].0);
    assert!(seen[0].0.to_ascii_lowercase().contains("authorization: bearer sk-test"));
    assert_eq!(seen[0].1["model"], "deepseek-chat");
    assert_eq!(seen[0].1["tools"].as_array().unwrap().len(), 3);
    // the second request carries the assistant tool call and the tool result
    let msgs = seen[1].1["messages"].as_array().unwrap();
    assert_eq!(msgs[msgs.len() - 1]["role"], "tool");
    assert_eq!(msgs[msgs.len() - 1]["tool_call_id"], "call_1");
    assert_eq!(msgs[msgs.len() - 2]["role"], "assistant");

    // unknown provider is a clear error; stats list the providers
    let err = execute(&e, &json::from_json(&j!({"ask": "x", "db": "shop", "provider": "nope"})).unwrap()).unwrap_err();
    assert!(err.to_string().contains("unknown ask provider"), "{err}");
    let stats = json::to_json(&e.stats());
    assert_eq!(stats["ai"]["askProviders"][0]["id"], "deepseek");
    assert_eq!(stats["ai"]["askProviders"][0]["default"], true);
    let _ = std::fs::remove_dir_all(&dir);
}
