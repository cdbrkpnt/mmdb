//! The embedded web UI is served without authentication; the API is not.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use mmdb_core::{Engine, EngineOptions};
use mmdb_server::{router, ServerOptions};
use tower::ServiceExt;

fn engine(name: &str) -> Arc<Engine> {
    let dir = std::env::temp_dir().join(format!("mmdb-ui-test-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    Arc::new(Engine::open(&dir, EngineOptions::default()).unwrap())
}

async fn get(app: &axum::Router, path: &str) -> (StatusCode, String, String) {
    let resp = app.clone().oneshot(Request::builder().uri(path).body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    let ct = resp.headers().get("content-type").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
    let loc = resp.headers().get("location").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, if ct.is_empty() { loc } else { ct }, String::from_utf8_lossy(&body).to_string())
}

#[tokio::test]
async fn ui_is_served_and_root_redirects() {
    let app = router(engine("open"), ServerOptions::default());
    let (status, ct, body) = get(&app, "/ui/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.starts_with("text/html"), "{ct}");
    assert!(body.contains("<html"), "index should be html");
    let (status, ct, _) = get(&app, "/ui/index.html").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.starts_with("text/html"));
    let (status, loc, _) = get(&app, "/").await;
    assert!(status.is_redirection(), "{status}");
    assert_eq!(loc, "/ui/");
    let (status, ct, _) = get(&app, "/ui/vendor/mmdb-client.js").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.starts_with("application/javascript"), "{ct}");
    let (status, ct, _) = get(&app, "/ui/styles.css").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.starts_with("text/css"), "{ct}");
    // hash-routed pages reload to the index
    let (status, ct, _) = get(&app, "/ui/collections/users").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.starts_with("text/html"));
    // csp header on html
    let resp = app.clone().oneshot(Request::builder().uri("/ui/").body(Body::empty()).unwrap()).await.unwrap();
    assert!(resp.headers().get("content-security-policy").is_some());
}

#[tokio::test]
async fn ui_stays_public_when_api_needs_a_token() {
    let app = router(engine("token"), ServerOptions { token: Some("secret".into()), ..Default::default() });
    let (status, _, _) = get(&app, "/ui/").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = get(&app, "/v1/stats").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn ui_can_be_disabled() {
    let app = router(engine("off"), ServerOptions { ui: Some(false), ..Default::default() });
    let (status, _, _) = get(&app, "/ui/").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
