//! Cluster status and AI provider administration through the in-process router.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use mmdb_core::{Engine, EngineOptions};
use mmdb_server::{router, ServerOptions};
use serde_json::{json, Value};
use tower::ServiceExt;

fn engine(name: &str) -> Arc<Engine> {
    let dir = std::env::temp_dir().join(format!("mmdb-aic-test-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    Arc::new(Engine::open(&dir, EngineOptions::default()).unwrap())
}

async fn call(app: &axum::Router, method: Method, path: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(path).header("content-type", "application/json");
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    let req = b.body(body.map(|v| Body::from(v.to_string())).unwrap_or(Body::empty())).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, v)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cluster_status_and_ai_providers() {
    // Keep this test's provider file out of the real config directory.
    let cfg = std::env::temp_dir().join(format!("mmdb-aic-test-ai-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&cfg);
    std::env::set_var("MMDB_AI_CONFIG", &cfg);
    let e = engine("aic");
    mmdb_ai::install_with(
        &e,
        &mmdb_ai::Config {
            ask_providers: vec![],
            ask_default: None,
            ask_effort: "medium".into(),
            ask_stream: false,
            ask_enabled: true,
            embed: mmdb_ai::EmbedChoice::Local,
        },
    );
    let raft =
        json!({"node": 1, "role": "leader", "term": 3, "leader": 1, "commitIndex": 10, "appliedIndex": 10, "peers": [{"id": 2, "addr": "127.0.0.1:7902"}]});
    let r2 = raft.clone();
    let app = router(
        e.clone(),
        ServerOptions {
            leader_hint: Some(Arc::new(|| Some("1@127.0.0.1:7901".to_string()))),
            cluster_status: Some(Arc::new(move || r2.clone())),
            ..Default::default()
        },
    );
    // admin via setup
    let (s, v) = call(&app, Method::POST, "/v1/auth/setup", None, Some(json!({"user": "root", "password": "root-pass-123"}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let tok = v["token"].as_str().unwrap().to_string();
    let (_, v) = call(&app, Method::POST, "/v1/auth/users", Some(&tok), Some(json!({"user": "bob", "password": "bob-pass-1234", "roles": ["reader"]}))).await;
    assert_eq!(v["user"]["name"], "bob");
    let (_, v) = call(&app, Method::POST, "/v1/auth/login", None, Some(json!({"user": "bob", "password": "bob-pass-1234"}))).await;
    let bob = v["token"].as_str().unwrap().to_string();

    // cluster status: any authenticated user; carries the raft document and the leader
    let (s, v) = call(&app, Method::GET, "/v1/cluster/status", Some(&bob), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["mode"], "raft");
    assert_eq!(v["leader"]["id"], 1);
    assert_eq!(v["leader"]["addr"], "127.0.0.1:7901");
    assert_eq!(v["raft"]["peers"][0]["addr"], "127.0.0.1:7902");
    assert_eq!(v["readOnly"], false);
    let (s, _) = call(&app, Method::GET, "/v1/cluster/status", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // providers: admin only
    let (s, _) = call(&app, Method::GET, "/v1/ai/providers", Some(&bob), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, v) = call(&app, Method::GET, "/v1/ai/providers", Some(&tok), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(v["presets"].as_array().unwrap().iter().any(|p| p["id"] == "deepseek"));
    assert_eq!(v["configPath"], cfg.display().to_string());
    assert_eq!(v["stored"].as_array().unwrap().len(), 0);

    // validation
    let (s, v) = call(&app, Method::PUT, "/v1/ai/providers/bad%20id", Some(&tok), Some(json!({"kind": "openai"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let (s, v) = call(&app, Method::PUT, "/v1/ai/providers/x", Some(&tok), Some(json!({"kind": "openai", "model": "m"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"]["message"].as_str().unwrap().contains("url"));

    // add an unreachable provider without the live test, then with it
    let (s, v) = call(
        &app,
        Method::PUT,
        "/v1/ai/providers/localllm",
        Some(&tok),
        Some(json!({"kind": "openai", "url": "http://127.0.0.1:9/v1", "model": "m", "apiKey": "k", "default": true, "test": false})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["summary"]["ask"], "localllm:m");
    assert!(v.get("test").is_none());
    let (_, v) = call(&app, Method::POST, "/v1/db", Some(&bob), Some(json!({"stats": true}))).await;
    assert_eq!(v["ai"]["askAvailable"], true);
    let mine = v["ai"]["askProviders"].as_array().unwrap().iter().find(|p| p["id"] == "localllm").cloned().unwrap_or(Value::Null);
    assert_eq!(mine["default"], true, "{v}");
    let (s, v) =
        call(&app, Method::PUT, "/v1/ai/providers/localllm", Some(&tok), Some(json!({"kind": "openai", "url": "http://127.0.0.1:9/v1", "model": "m2"}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["test"]["ok"], false, "{v}");
    assert!(v["test"]["error"].as_str().unwrap().starts_with("localllm:"));
    // the stored key survived the update that left it out; keys are never returned
    let (_, v) = call(&app, Method::GET, "/v1/ai/providers", Some(&tok), None).await;
    assert_eq!(v["stored"][0]["hasKey"], true);
    assert_eq!(v["stored"][0]["model"], "m2");
    assert!(!v.to_string().contains("\"k\""));
    let file = std::fs::read_to_string(&cfg).unwrap();
    assert!(file.contains("\"apiKey\": \"k\""));

    // ask through it: the provider's connection error, as a plain error
    let (s, v) = call(&app, Method::POST, "/v1/db", Some(&bob), Some(json!({"ask": "hi", "provider": "localllm"}))).await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
    assert!(v["error"]["message"].as_str().unwrap().starts_with("localllm:"));
    let (s, v) = call(&app, Method::POST, "/v1/db", Some(&bob), Some(json!({"ask": "hi", "provider": "nope"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");

    // default selection and removal
    let (s, v) = call(
        &app,
        Method::PUT,
        "/v1/ai/providers/other",
        Some(&tok),
        Some(json!({"kind": "openai", "url": "http://127.0.0.1:9/v1", "model": "m", "test": false})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, v) = call(&app, Method::POST, "/v1/ai/providers/default", Some(&tok), Some(json!({"id": "other"}))).await;
    assert_eq!(v["summary"]["ask"], "other:m");
    let (_, v) = call(&app, Method::DELETE, "/v1/ai/providers/other", Some(&tok), None).await;
    assert_eq!(v["removed"], true);
    assert_ne!(v["summary"]["ask"], "other:m");
    assert!(v["summary"]["providers"].as_array().unwrap().iter().any(|p| p == "localllm:m2"), "{v}");
    let (_, v) = call(&app, Method::DELETE, "/v1/ai/providers/localllm", Some(&tok), None).await;
    assert_eq!(v["removed"], true);
    let (_, v) = call(&app, Method::POST, "/v1/db", Some(&bob), Some(json!({"stats": true}))).await;
    assert_eq!(
        v["ai"]["askAvailable"],
        Value::Bool(
            std::env::var("OPENROUTER_API_KEY").is_ok()
                || std::env::var("DEEPSEEK_API_KEY").is_ok()
                || std::env::var("OPENAI_API_KEY").is_ok()
                || mmdb_ai::credentials_present()
        )
    );

    // disabled: no routes
    let app2 = router(engine("aic2"), ServerOptions { ai_admin: Some(false), ..Default::default() });
    let (s, _) = call(&app2, Method::GET, "/v1/ai/providers", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, v) = call(&app2, Method::GET, "/v1/cluster/status", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["mode"], "standalone");
    let _ = std::fs::remove_file(&cfg);
}
