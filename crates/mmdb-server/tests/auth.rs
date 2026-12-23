//! Users, sessions and login end to end through the in-process router.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use mmdb_core::{Engine, EngineOptions};
use mmdb_server::{router, ServerOptions};
use serde_json::{json, Value};
use tower::ServiceExt;

fn engine(name: &str) -> Arc<Engine> {
    let dir = std::env::temp_dir().join(format!("mmdb-auth-test-{}-{}", name, std::process::id()));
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

#[tokio::test]
async fn setup_login_roles_and_logout() {
    let app = router(engine("flow"), ServerOptions::default());
    // development mode: nothing configured, no users
    let (s, v) = call(&app, Method::GET, "/v1/auth/status", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["setupRequired"], true);
    assert_eq!(v["authRequired"], false);
    let (s, _) = call(&app, Method::POST, "/v1/db", None, Some(json!({"ping": true}))).await;
    assert_eq!(s, StatusCode::OK, "dev mode allows anonymous access");

    // first-run setup creates the admin and returns a session
    let (s, v) = call(&app, Method::POST, "/v1/auth/setup", None, Some(json!({"user": "root", "password": "hunter22"}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let admin_token = v["token"].as_str().unwrap().to_string();
    assert!(admin_token.starts_with("mms_"));
    assert_eq!(v["user"]["roles"], json!(["admin"]));
    let (s, _) = call(&app, Method::POST, "/v1/auth/setup", None, Some(json!({"user": "again", "password": "hunter22"}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "second setup refused");

    // auth is now required
    let (s, v) = call(&app, Method::GET, "/v1/auth/status", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["authRequired"], true);
    assert_eq!(v["setupRequired"], false);
    let (s, _) = call(&app, Method::POST, "/v1/db", None, Some(json!({"ping": true}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = call(&app, Method::POST, "/v1/db", Some(&admin_token), Some(json!({"insert": "users", "docs": [{"_id": "u1", "name": "Ada"}]}))).await;
    assert_eq!(s, StatusCode::OK);

    // login
    let (s, v) = call(&app, Method::POST, "/v1/auth/login", None, Some(json!({"user": "root", "password": "wrong"}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(v["error"]["code"], "invalid_credentials");
    let (s, v) = call(&app, Method::POST, "/v1/auth/login", None, Some(json!({"user": "root", "password": "hunter22"}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let token2 = v["token"].as_str().unwrap().to_string();
    let (s, v) = call(&app, Method::GET, "/v1/auth/me", Some(&token2), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["user"]["name"], "root");

    // a reader: can read, cannot write, cannot touch _system
    let (s, v) =
        call(&app, Method::POST, "/v1/auth/users", Some(&admin_token), Some(json!({"user": "bob", "password": "readonly", "roles": ["reader"]}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = call(&app, Method::POST, "/v1/auth/login", None, Some(json!({"user": "bob", "password": "readonly"}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let bob = v["token"].as_str().unwrap().to_string();
    let (s, v) = call(&app, Method::POST, "/v1/db", Some(&bob), Some(json!({"find": "users"}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["docs"][0]["name"], "Ada");
    let (s, _) = call(&app, Method::POST, "/v1/db", Some(&bob), Some(json!({"insert": "users", "docs": [{"_id": "u2"}]}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = call(&app, Method::POST, "/v1/db", Some(&bob), Some(json!({"find": "_system.users"}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "reader must not read _system");
    let (s, _) = call(&app, Method::GET, "/v1/auth/users", Some(&bob), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // bob may change his own password but not his roles
    let (s, _) = call(&app, Method::PUT, "/v1/auth/users/bob", Some(&bob), Some(json!({"password": "readonly2"}))).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = call(&app, Method::PUT, "/v1/auth/users/bob", Some(&bob), Some(json!({"roles": ["admin"]}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // admin sees _system
    let (s, v) = call(&app, Method::POST, "/v1/db", Some(&admin_token), Some(json!({"count": "_system.users"}))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["count"], 2);
    let (s, v) = call(&app, Method::GET, "/v1/auth/users", Some(&admin_token), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["users"].as_array().unwrap().len(), 2);

    // deleting: the reader goes, the last admin stays
    let (s, _) = call(&app, Method::DELETE, "/v1/auth/users/bob", Some(&admin_token), None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = call(&app, Method::POST, "/v1/db", Some(&bob), Some(json!({"find": "users"}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "deleted user's session is revoked");
    let (s, v) = call(&app, Method::DELETE, "/v1/auth/users/root", Some(&admin_token), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");

    // logout invalidates the session
    let (s, _) = call(&app, Method::POST, "/v1/auth/logout", Some(&token2), None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = call(&app, Method::GET, "/v1/auth/me", Some(&token2), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = call(&app, Method::GET, "/v1/auth/me", Some(&admin_token), None).await;
    assert_eq!(s, StatusCode::OK, "other sessions stay valid");
}

#[tokio::test]
async fn shared_token_and_sessions_coexist() {
    let app = router(engine("shared"), ServerOptions { token: Some("secret".into()), ..Default::default() });
    let (s, v) = call(&app, Method::GET, "/v1/auth/status", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["authRequired"], true);
    assert_eq!(v["setupRequired"], true, "no users yet even though a token exists");
    let (s, _) = call(&app, Method::POST, "/v1/db", None, Some(json!({"ping": true}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = call(&app, Method::POST, "/v1/db", Some("secret"), Some(json!({"ping": true}))).await;
    assert_eq!(s, StatusCode::OK);
    let (s, v) = call(&app, Method::POST, "/v1/auth/setup", None, Some(json!({"user": "root", "password": "hunter22"}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, _) = call(&app, Method::POST, "/v1/db", Some("secret"), Some(json!({"ping": true}))).await;
    assert_eq!(s, StatusCode::OK, "shared token still works");
}
