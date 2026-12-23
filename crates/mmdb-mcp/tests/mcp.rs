use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use mmdb_core::{Engine, EngineOptions};
use mmdb_mcp::{router, McpOptions, McpServer};
use serde_json::{json as j, Value as J};
use tower::ServiceExt;

fn engine(name: &str) -> Arc<Engine> {
    let dir = std::env::temp_dir().join(format!("mmdb-mcp-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let e = Engine::open(&dir, EngineOptions::default()).unwrap();
    let req = mmdb_types::json::from_json(&j!({"db": "shop", "insert": "orders", "docs": [
        {"_id": 1, "customer": "acme", "total": 42.5},
        {"_id": 2, "customer": "globex", "total": 9.0},
        {"_id": 3, "customer": "acme", "total": 100.0}
    ]}))
    .unwrap();
    mmdb_core::request::execute(&e, &req).unwrap();
    Arc::new(e)
}

fn rpc(id: u64, method: &str, params: J) -> J {
    j!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

#[test]
fn jsonrpc_handler_end_to_end() {
    let s = McpServer::new(engine("rpc"), false);
    let init = s
        .handle_message(&rpc(1, "initialize", j!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}})))
        .unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "mmdb");
    assert!(s.handle_message(&j!({"jsonrpc": "2.0", "method": "notifications/initialized"})).is_none());

    let tools = s.handle_message(&rpc(2, "tools/list", j!({}))).unwrap();
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    for n in [
        "list_databases",
        "describe_collection",
        "find",
        "aggregate",
        "search",
        "insert",
        "update",
        "delete",
        "history",
        "kv_get",
        "kv_put",
        "kv_scan",
        "explain",
        "recall",
        "remember",
        "run_request",
        "stats",
    ] {
        assert!(names.contains(&n), "missing tool {n}");
    }
    assert!(tools["result"]["tools"][0]["inputSchema"]["type"] == "object");

    let found = s
        .handle_message(&rpc(
            3,
            "tools/call",
            j!({"name": "find", "arguments": {"db": "shop", "collection": "orders", "filter": {"customer": "acme"}, "sort": {"total": -1}, "limit": 10}}),
        ))
        .unwrap();
    assert_ne!(found["result"]["isError"], J::Bool(true), "{found}");
    let docs = &found["result"]["structuredContent"]["docs"];
    assert_eq!(docs.as_array().unwrap().len(), 2);
    assert_eq!(docs[0]["_id"], 3);
    assert!(found["result"]["content"][0]["text"].as_str().unwrap().contains("acme"));

    let agg = s.handle_message(&rpc(4, "tools/call", j!({"name": "aggregate", "arguments": {"db": "shop", "collection": "orders", "pipeline": [{"$group": {"_id": "$customer", "sum": {"$sum": "$total"}}}, {"$sort": {"sum": -1}}]}}))).unwrap();
    assert_eq!(agg["result"]["structuredContent"]["docs"][0]["sum"], 142.5);

    let desc = s.handle_message(&rpc(5, "tools/call", j!({"name": "describe_collection", "arguments": {"db": "shop", "collection": "orders"}}))).unwrap();
    assert_eq!(desc["result"]["structuredContent"]["documents"], 3);
    assert!(desc["result"]["structuredContent"]["paths"]["customer"].is_object());

    // engine error -> isError with the engine's message
    let bad = s
        .handle_message(&rpc(6, "tools/call", j!({"name": "aggregate", "arguments": {"db": "shop", "collection": "orders", "pipeline": [{"$nope": {}}]}})))
        .unwrap();
    assert_eq!(bad["result"]["isError"], J::Bool(true));
    assert!(bad["result"]["content"][0]["text"].as_str().unwrap().contains("$nope"));

    // unknown tool and unknown method
    let unk = s.handle_message(&rpc(7, "tools/call", j!({"name": "fly", "arguments": {}}))).unwrap();
    assert_eq!(unk["result"]["isError"], J::Bool(true));
    let nomethod = s.handle_message(&rpc(8, "foo/bar", j!({}))).unwrap();
    assert_eq!(nomethod["error"]["code"], -32601);

    // resources
    let res = s.handle_message(&rpc(9, "resources/list", j!({}))).unwrap();
    let uris: Vec<&str> = res["result"]["resources"].as_array().unwrap().iter().map(|r| r["uri"].as_str().unwrap()).collect();
    assert!(uris.contains(&"mmdb://shop/orders"), "{uris:?}");
    let read = s.handle_message(&rpc(10, "resources/read", j!({"uri": "mmdb://shop/orders"}))).unwrap();
    assert!(read["result"]["contents"][0]["text"].as_str().unwrap().contains("customer"));

    // batch: one request + one notification -> one response
    let batch = s.handle_message(&j!([rpc(11, "ping", j!({})), {"jsonrpc": "2.0", "method": "notifications/initialized"}])).unwrap();
    assert_eq!(batch.as_array().unwrap().len(), 1);

    // writes work when not read-only
    let ins = s
        .handle_message(&rpc(
            12,
            "tools/call",
            j!({"name": "insert", "arguments": {"db": "shop", "collection": "orders", "docs": [{"_id": 4, "customer": "hooli", "total": 1}]}}),
        ))
        .unwrap();
    assert_eq!(ins["result"]["structuredContent"]["inserted"], 1);
}

#[test]
fn readonly_hides_and_refuses_mutations() {
    let s = McpServer::new(engine("ro"), true);
    let tools = s.handle_message(&rpc(1, "tools/list", j!({}))).unwrap();
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(!names.contains(&"insert") && !names.contains(&"run_request") && names.contains(&"find"));
    let ins = s.handle_message(&rpc(2, "tools/call", j!({"name": "insert", "arguments": {"db": "shop", "collection": "orders", "docs": [{"x": 1}]}}))).unwrap();
    assert_eq!(ins["result"]["isError"], J::Bool(true));
    assert!(ins["result"]["content"][0]["text"].as_str().unwrap().contains("read-only"));
}

#[tokio::test]
async fn http_transport() {
    let app = router(engine("http"), McpOptions { readonly: false, token: Some("secret".into()) });
    // GET probes get 405, not an error page
    let r = app.clone().oneshot(Request::get("/mcp").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED);
    // missing token
    let r = app
        .clone()
        .oneshot(Request::post("/mcp").header("content-type", "application/json").body(Body::from(rpc(1, "ping", j!({})).to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    // tools/call find
    let body = rpc(2, "tools/call", j!({"name": "count", "arguments": {"db": "shop", "collection": "orders"}})).to_string();
    let r = app
        .clone()
        .oneshot(Request::post("/mcp").header("authorization", "Bearer secret").header("content-type", "application/json").body(Body::from(body)).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    let v: J = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["result"]["structuredContent"]["count"], 3, "{v}");
    // a notification alone -> 202 with no body
    let r = app
        .clone()
        .oneshot(
            Request::post("/mcp")
                .header("authorization", "Bearer secret")
                .body(Body::from(j!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    // parse error
    let r = app.oneshot(Request::post("/mcp").header("authorization", "Bearer secret").body(Body::from("{nope")).unwrap()).await.unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
}
