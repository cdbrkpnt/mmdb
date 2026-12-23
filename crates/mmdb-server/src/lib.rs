//! mmdb-server: HTTP/JSON + SSE front door over an `Engine`.
//!
//! Every data route builds a request document and calls
//! `mmdb_core::request::execute`, so the HTTP surface and the embedded
//! API behave identically. Engine calls are blocking and run on the
//! blocking pool.

pub mod auth;
pub(crate) mod docs_site;
pub mod metrics;
pub mod sessions;
pub mod ui;
pub mod users;

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Extension, MatchedPath, Path, Query, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::Stream;
use mmdb_core::{Engine, EngineError};
use mmdb_types::{json, Document, Value};
use serde_json::{json as j, Value as J};
use tokio_stream::wrappers::ReceiverStream;

pub use auth::{AuthConfig, Principal};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Tells read-only followers' clients where the leader is.
pub type LeaderHint = Arc<dyn Fn() -> Option<String> + Send + Sync>;
/// Returns the replication status document (Raft) when this node is a cluster member.
pub type ClusterStatus = Arc<dyn Fn() -> J + Send + Sync>;

/// Server configuration.
#[derive(Clone, Default)]
pub struct ServerOptions {
    /// Single shared bearer token (full access). Checked when `auth` is not set
    /// or when the token does not resolve to a principal.
    pub token: Option<String>,
    /// Role-based access control with document policies.
    pub auth: Option<AuthConfig>,
    /// Returns the leader's URL when this node is a read-only follower.
    pub leader_hint: Option<LeaderHint>,
    /// Raft status for `GET /v1/cluster/status`; `None` means standalone.
    pub cluster_status: Option<ClusterStatus>,
    /// Expose `GET /metrics` (default true).
    pub metrics: Option<bool>,
    /// Serve the Model Context Protocol endpoint at `/mcp` (default true). Readers get read-only tools.
    pub mcp: Option<bool>,
    /// Serve the embedded web UI under `/ui/` and redirect `/` to it (default true).
    pub ui: Option<bool>,
    /// Let administrators manage language-model providers at `/v1/ai/providers`
    /// (persisted to the AI config file and applied live). Default true.
    pub ai_admin: Option<bool>,
}

#[derive(Clone)]
struct AppState {
    engine: Arc<Engine>,
    token: Option<Arc<String>>,
    auth: Option<Arc<AuthConfig>>,
    leader_hint: Option<LeaderHint>,
    cluster_status: Option<ClusterStatus>,
    metrics: Arc<metrics::Metrics>,
    sessions: Arc<sessions::Sessions>,
    /// Cached: does `_system.users` hold at least one user?
    users_exist: Arc<std::sync::atomic::AtomicBool>,
}

impl AppState {
    /// Auth is required once a shared token, auth-file tokens or any user exists.
    fn auth_required(&self) -> bool {
        self.token.is_some() || self.auth.as_ref().map(|a| !a.tokens.is_empty()).unwrap_or(false) || self.users_exist.load(std::sync::atomic::Ordering::Acquire)
    }
    fn refresh_users_flag(&self) {
        let n = users::count(&self.engine).unwrap_or(0);
        self.users_exist.store(n > 0, std::sync::atomic::Ordering::Release);
    }
}

/// Caller identity attached to each request by the auth middleware.
#[derive(Clone)]
pub struct Caller(pub Option<Arc<Principal>>);

/// JSON API error with optional extra headers.
struct ApiError(StatusCode, J, Vec<(&'static str, String)>);

impl ApiError {
    fn bad(msg: String) -> ApiError {
        ApiError(StatusCode::BAD_REQUEST, serde_json::json!({"error": {"code": "bad_request", "message": msg, "status": 400}}), Vec::new())
    }
    fn internal(msg: String) -> ApiError {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, serde_json::json!({"error": {"code": "internal", "message": msg, "status": 500}}), Vec::new())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut resp = (self.0, Json(self.1)).into_response();
        for (k, v) in self.2 {
            if let Ok(hv) = HeaderValue::from_str(&v) {
                resp.headers_mut().insert(k, hv);
            }
        }
        resp
    }
}

impl From<EngineError> for ApiError {
    fn from(e: EngineError) -> Self {
        let status = StatusCode::from_u16(e.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        ApiError(status, json::to_json(&mmdb_core::request::error_value(&e)), Vec::new())
    }
}

impl From<tokio::task::JoinError> for ApiError {
    fn from(e: tokio::task::JoinError) -> Self {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, j!({"error": {"code": "internal", "message": e.to_string()}}), Vec::new())
    }
}

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, j!({"error": {"code": "bad_request", "message": msg.into()}}), Vec::new())
}

fn forbidden(msg: String) -> ApiError {
    ApiError(StatusCode::FORBIDDEN, j!({"error": {"code": "forbidden", "message": msg, "status": 403}}), Vec::new())
}

type ApiResult = Result<Json<J>, ApiError>;

/// A JSON body extractor that does not insist on a `Content-Type` header:
/// `curl -d '{...}'` sends form encoding by default and should just work.
pub(crate) struct LenientJson<T>(pub T);

#[axum::async_trait]
impl<S: Send + Sync> axum::extract::FromRequest<S> for LenientJson<J> {
    type Rejection = ApiError;
    async fn from_request(req: axum::extract::Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = axum::body::Bytes::from_request(req, state).await.map_err(|e| ApiError::bad(format!("body: {e}")))?;
        if bytes.is_empty() {
            return Ok(LenientJson(J::Null));
        }
        serde_json::from_slice::<J>(&bytes).map(LenientJson).map_err(|e| ApiError::bad(format!("invalid JSON body: {e}")))
    }
}

/// Authorise (rewriting with document policies) and run a request document
/// through the engine on the blocking pool.
async fn run(st: &AppState, caller: &Caller, req: Value) -> ApiResult {
    let req = match &caller.0 {
        Some(p) => auth::authorize(p, &req).map_err(forbidden)?,
        None => req,
    };
    let engine = st.engine.clone();
    match tokio::task::spawn_blocking(move || mmdb_core::request::execute(&engine, &req)).await? {
        Ok(out) => Ok(Json(json::to_json(&out))),
        Err(EngineError::ReadOnly) => {
            let leader = st.leader_hint.as_ref().and_then(|h| h());
            let mut body = json::to_json(&mmdb_core::request::error_value(&EngineError::ReadOnly));
            if let Some(obj) = body.as_object_mut() {
                obj.insert("leader".into(), leader.clone().map(J::String).unwrap_or(J::Null));
            }
            let mut headers = Vec::new();
            if let Some(l) = leader {
                headers.push(("x-mmdb-leader", l));
            }
            Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, body, headers))
        }
        Err(e) => Err(e.into()),
    }
}

/// Authorisation for routes that bypass `run` (SSE).
fn check(caller: &Caller, req: &Value) -> Result<Value, ApiError> {
    match &caller.0 {
        Some(p) => auth::authorize(p, req).map_err(forbidden),
        None => Ok(req.clone()),
    }
}

fn doc(pairs: Vec<(&str, Value)>) -> Value {
    let mut d = Document::new();
    for (k, v) in pairs {
        d.insert(k.to_string(), v);
    }
    Value::Map(d)
}

fn value_of(j: &J) -> Result<Value, ApiError> {
    json::from_json(j).map_err(|e| bad(e.to_string()))
}

/// Document ids in paths: JSON if it parses, else plain text.
fn id_value(s: &str) -> Value {
    match json::parse(s) {
        Ok(v @ (Value::Int(_) | Value::Map(_) | Value::Array(_) | Value::Bool(_))) => v,
        _ => Value::Text(s.to_string()),
    }
}

// ----------------------------------------------------------------- middleware

fn log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MMDB_LOG").map(|v| v == "1" || v == "true").unwrap_or(false))
}

async fn auth_and_cors(State(st): State<AppState>, mut req: axum::extract::Request, next: Next) -> Response {
    if req.method() == Method::OPTIONS {
        return with_cors((StatusCode::NO_CONTENT, "").into_response());
    }
    let started = std::time::Instant::now();
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let route = req.extensions().get::<MatchedPath>().map(|m| m.as_str().to_string()).unwrap_or_else(|| path.clone());
    let bearer = req.headers().get(header::AUTHORIZATION).and_then(|h| h.to_str().ok()).and_then(|h| h.strip_prefix("Bearer ")).map(|s| s.to_string());
    let public = path == "/healthz"
        || ui::is_ui_path(&path)
        || path == "/docs"
        || path.starts_with("/docs/")
        || matches!(path.as_str(), "/v1/auth/status" | "/v1/auth/setup" | "/v1/auth/login");
    let mut caller = Caller(None);
    // A session token always identifies its user, even in development mode.
    let mut ok = false;
    if let Some(t) = bearer.as_deref().filter(|t| t.starts_with("mms_")) {
        if let Some(sess) = st.sessions.resolve(t) {
            caller = Caller(Some(Arc::new(users::principal_for(st.auth.as_ref(), &sess.user, &sess.roles))));
            ok = true;
        }
    }
    let needs_auth = st.auth_required();
    if needs_auth && !public && !ok {
        if let (Some(cfg), Some(t)) = (&st.auth, &bearer) {
            if let Some(p) = cfg.resolve(t) {
                caller = Caller(Some(Arc::new(p)));
                ok = true;
            }
        }
        if !ok {
            if let (Some(tok), Some(t)) = (&st.token, &bearer) {
                ok = t == tok.as_str();
            }
        }
        if !ok {
            let resp = with_cors(
                (StatusCode::UNAUTHORIZED, Json(j!({"error": {"code": "unauthorized", "message": "missing or invalid bearer token", "status": 401}})))
                    .into_response(),
            );
            st.metrics.observe(&route, 401, started.elapsed().as_secs_f64());
            return resp;
        }
    }
    req.extensions_mut().insert(caller);
    let resp = with_cors(next.run(req).await);
    let status = resp.status().as_u16();
    let secs = started.elapsed().as_secs_f64();
    st.metrics.observe(&route, status, secs);
    if log_enabled() {
        eprintln!("{} {} {} {:.3}ms", method, path, status, secs * 1000.0);
    }
    resp
}

fn with_cors(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert("access-control-allow-origin", HeaderValue::from_static("*"));
    h.insert("access-control-allow-methods", HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"));
    h.insert("access-control-allow-headers", HeaderValue::from_static("authorization, content-type"));
    h.insert("access-control-max-age", HeaderValue::from_static("86400"));
    resp
}

// --------------------------------------------------------------------- routes

/// MCP over HTTP: JSON-RPC bodies in, JSON-RPC out. Authentication is the
/// server's own middleware; non-admin principals get the read-only tool set.
async fn mcp_endpoint(State(st): State<AppState>, Extension(c): Extension<Caller>, LenientJson(body): LenientJson<J>) -> Response {
    let readonly = match &c.0 {
        Some(p) => !p.is_admin() && !p.roles.iter().any(|r| r == "writer"),
        None => false, // anonymous admin in development mode, or shared token
    };
    let engine = st.engine.clone();
    let out = tokio::task::spawn_blocking(move || mmdb_mcp::McpServer::new(engine, readonly).handle_message(&body)).await;
    match out {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => StatusCode::ACCEPTED.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": {"code": "internal", "message": e.to_string(), "status": 500}})))
            .into_response(),
    }
}

async fn mcp_get() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")], "mmdb MCP endpoint: send JSON-RPC 2.0 requests with POST").into_response()
}

async fn healthz() -> Json<J> {
    Json(j!({"ok": true, "version": VERSION}))
}

async fn stats(State(st): State<AppState>, Extension(c): Extension<Caller>) -> ApiResult {
    run(&st, &c, doc(vec![("stats", Value::Bool(true))])).await
}

/// `GET /v1/cluster/status`: standalone or Raft member, with the leader and the log state.
async fn cluster_status(State(st): State<AppState>, Extension(_c): Extension<Caller>) -> ApiResult {
    let raft = st.cluster_status.as_ref().map(|f| f());
    let leader = st.leader_hint.as_ref().and_then(|h| h()).map(|l| match l.split_once('@') {
        Some((id, addr)) => j!({"id": id.parse::<u64>().ok(), "addr": addr}),
        None => j!({"id": null, "addr": l}),
    });
    let read_only = st.engine.is_read_only();
    Ok(Json(j!({"mode": if raft.is_some() { "raft" } else { "standalone" }, "readOnly": read_only, "leader": leader, "raft": raft})))
}

/// `GET /metrics`: OpenMetrics text.
async fn metrics_route(State(st): State<AppState>) -> Response {
    let engine = st.engine.clone();
    let stats = tokio::task::spawn_blocking(move || json::to_json(&engine.stats())).await.unwrap_or(J::Null);
    let body = st.metrics.render(&stats);
    let mut resp = Response::new(Body::from(body));
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/openmetrics-text; version=1.0.0; charset=utf-8"));
    resp
}

async fn db(State(st): State<AppState>, Extension(c): Extension<Caller>, LenientJson(body): LenientJson<J>) -> ApiResult {
    run(&st, &c, value_of(&body)?).await
}

// KV
async fn kv_get(State(st): State<AppState>, Extension(c): Extension<Caller>, Path((coll, key)): Path<(String, String)>) -> ApiResult {
    run(&st, &c, doc(vec![("get", Value::Text(coll)), ("key", Value::Text(key))])).await
}

async fn kv_put(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path((coll, key)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    LenientJson(body): LenientJson<J>,
) -> ApiResult {
    let mut pairs = vec![("put", Value::Text(coll)), ("key", Value::Text(key)), ("value", value_of(&body)?)];
    if let Some(ttl) = q.get("ttl") {
        pairs.push(("ttl", Value::Text(ttl.clone())));
    }
    run(&st, &c, doc(pairs)).await
}

async fn kv_del(State(st): State<AppState>, Extension(c): Extension<Caller>, Path((coll, key)): Path<(String, String)>) -> ApiResult {
    run(&st, &c, doc(vec![("del", Value::Text(coll)), ("key", Value::Text(key))])).await
}

async fn kv_scan(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(coll): Path<String>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    let mut pairs = vec![("scan", Value::Text(coll))];
    if let Some(f) = q.get("from") {
        pairs.push(("from", Value::Text(f.clone())));
    }
    if let Some(t) = q.get("to") {
        pairs.push(("to", Value::Text(t.clone())));
    }
    if let Some(l) = q.get("limit").and_then(|l| l.parse::<i64>().ok()) {
        pairs.push(("limit", Value::Int(l)));
    }
    if q.get("reverse").map(|r| r == "true" || r == "1").unwrap_or(false) {
        pairs.push(("reverse", Value::Bool(true)));
    }
    run(&st, &c, doc(pairs)).await
}

// Collections / documents
async fn collections(State(st): State<AppState>, Extension(c): Extension<Caller>, Query(q): Query<HashMap<String, String>>) -> ApiResult {
    // `?db=name` scopes to a database, `?all=1` lists every database's collections.
    let mut pairs = vec![("listCollections", Value::Bool(true))];
    if let Some(db) = q.get("db") {
        pairs.push(("db", Value::Text(db.clone())));
    }
    if q.get("all").map(|v| v == "1" || v == "true").unwrap_or(false) {
        pairs.push(("all", Value::Bool(true)));
    }
    run(&st, &c, doc(pairs)).await
}

async fn docs_insert(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(coll): Path<String>, LenientJson(body): LenientJson<J>) -> ApiResult {
    let v = value_of(&body)?;
    let key = if matches!(v, Value::Array(_)) { "docs" } else { "doc" };
    run(&st, &c, doc(vec![("insert", Value::Text(coll)), (key, v)])).await
}

async fn docs_find(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(coll): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let mut pairs = vec![("find", Value::Text(coll))];
    for (name, key) in [("filter", "filter"), ("sort", "sort"), ("project", "project"), ("projection", "project")] {
        if let Some(s) = q.get(name) {
            pairs.push((key, json::parse(s).map_err(|e| bad(format!("{name}: {e}")))?));
        }
    }
    if let Some(l) = q.get("limit").and_then(|l| l.parse::<i64>().ok()) {
        pairs.push(("limit", Value::Int(l)));
    }
    if let Some(s) = q.get("skip").and_then(|l| l.parse::<i64>().ok()) {
        pairs.push(("skip", Value::Int(s)));
    }
    if let Some(a) = q.get("asOf") {
        pairs.push(("asOf", Value::Text(a.clone())));
    }
    run(&st, &c, doc(pairs)).await
}

fn id_filter(id: &str) -> Value {
    doc(vec![("_id", id_value(id))])
}

async fn doc_get(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path((coll, id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let mut pairs = vec![("findOne", Value::Text(coll)), ("filter", id_filter(&id))];
    if let Some(a) = q.get("asOf") {
        pairs.push(("asOf", Value::Text(a.clone())));
    }
    run(&st, &c, doc(pairs)).await
}

async fn doc_put(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path((coll, id)): Path<(String, String)>,
    LenientJson(body): LenientJson<J>,
) -> ApiResult {
    run(&st, &c, doc(vec![("replace", Value::Text(coll)), ("id", id_value(&id)), ("doc", value_of(&body)?)])).await
}

async fn doc_patch(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path((coll, id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    LenientJson(body): LenientJson<J>,
) -> ApiResult {
    let mut pairs = vec![("updateOne", Value::Text(coll)), ("filter", id_filter(&id)), ("patch", value_of(&body)?), ("returnDocs", Value::Bool(true))];
    if q.get("upsert").map(|u| u == "true" || u == "1").unwrap_or(false) {
        pairs.push(("upsert", Value::Bool(true)));
    }
    run(&st, &c, doc(pairs)).await
}

async fn doc_delete(State(st): State<AppState>, Extension(c): Extension<Caller>, Path((coll, id)): Path<(String, String)>) -> ApiResult {
    run(&st, &c, doc(vec![("deleteOne", Value::Text(coll)), ("filter", id_filter(&id))])).await
}

// Blobs
async fn blob_put(State(st): State<AppState>, Extension(c): Extension<Caller>, body: axum::body::Bytes) -> ApiResult {
    if let Some(p) = &c.0 {
        p.decide("insert", None).or_else(|_| p.decide("blobs", None)).map_err(forbidden)?;
    }
    let engine = st.engine.clone();
    let v = tokio::task::spawn_blocking(move || engine.put_blob(&body)).await??;
    Ok(Json(json::to_json(&v)))
}

async fn blob_get(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(hash): Path<String>) -> Result<Response, ApiError> {
    let hash = hash.strip_suffix(".blob").unwrap_or(&hash).to_string();
    let bytes = hex::decode(&hash).map_err(|_| bad("hash must be hex"))?;
    let hash: [u8; 32] = bytes.try_into().map_err(|_| bad("hash must be 32 bytes"))?;
    if let Some(p) = &c.0 {
        p.decide("find", None).or_else(|_| p.decide("blobs", None)).map_err(forbidden)?;
    }
    let engine = st.engine.clone();
    let file = tokio::task::spawn_blocking(move || engine.open_blob(&hash)).await??;
    let len = file.metadata().ok().map(|m| m.len());
    let stream = tokio_util::io::ReaderStream::new(tokio::fs::File::from_std(file));
    let mut resp = Response::new(Body::from_stream(stream));
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    if let Some(l) = len {
        if let Ok(v) = HeaderValue::from_str(&l.to_string()) {
            resp.headers_mut().insert(header::CONTENT_LENGTH, v);
        }
    }
    Ok(resp)
}

// Sync
async fn sync_clock(State(st): State<AppState>, Extension(c): Extension<Caller>) -> ApiResult {
    run(&st, &c, doc(vec![("sync", Value::Text("clock".into()))])).await
}

async fn sync_pull(State(st): State<AppState>, Extension(c): Extension<Caller>, LenientJson(body): LenientJson<J>) -> ApiResult {
    let mut pairs = vec![("sync", Value::Text("pull".into()))];
    if let Some(o) = body.as_object() {
        for k in ["since", "collections", "filter", "limit"] {
            if let Some(v) = o.get(k) {
                pairs.push((k, value_of(v)?));
            }
        }
    }
    run(&st, &c, doc(pairs)).await
}

async fn sync_push(State(st): State<AppState>, Extension(c): Extension<Caller>, LenientJson(body): LenientJson<J>) -> ApiResult {
    let ops = body.get("ops").cloned().unwrap_or(J::Array(vec![]));
    run(&st, &c, doc(vec![("sync", Value::Text("push".into())), ("ops", value_of(&ops)?)])).await
}

// ------------------------------------------------------------------------ SSE

type SseStream = Sse<std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>>;

fn sse_from(rx: tokio::sync::mpsc::Receiver<Event>) -> SseStream {
    use futures_util::StreamExt;
    let stream: std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>> = Box::pin(ReceiverStream::new(rx).map(Ok::<_, Infallible>));
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping"))
}

fn parse_since(s: &str) -> Option<u64> {
    if let Ok(n) = s.parse::<u64>() {
        return Some(n);
    }
    mmdb_types::time::parse_rfc3339(s).ok().map(mmdb_types::hlc::from_nanos)
}

/// `GET /v1/changes?since=&collection=&limit=`: a stream of committed changes.
async fn changes(State(st): State<AppState>, Extension(c): Extension<Caller>, Query(q): Query<HashMap<String, String>>) -> Result<SseStream, ApiError> {
    let mut since = q
        .get("since")
        .map(|s| parse_since(s).ok_or_else(|| bad("since must be an HLC timestamp or RFC 3339 time")))
        .transpose()?
        .unwrap_or_else(|| st.engine.now_ts());
    let coll = q.get("collection").cloned();
    {
        let mut pairs = vec![("changes", Value::Bool(true))];
        if let Some(cn) = &coll {
            pairs.push(("collection", Value::Text(cn.clone())));
        }
        check(&c, &doc(pairs))?;
    }
    let batch = q.get("limit").and_then(|l| l.parse::<usize>().ok()).unwrap_or(500);
    let (tx, rx) = tokio::sync::mpsc::channel::<Event>(64);
    let engine = st.engine.clone();
    tokio::task::spawn_blocking(move || {
        let mut gen = engine.notifier.generation();
        loop {
            let changes = match engine.changes_since(since, coll.as_deref(), batch) {
                Ok(c) => c,
                Err(e) => {
                    let _ = tx.blocking_send(Event::default().event("error").data(json::to_json(&mmdb_core::request::error_value(&e)).to_string()));
                    return;
                }
            };
            let full = changes.len() >= batch;
            for c in changes {
                since = since.max(c.ts);
                let ev = Event::default().event("change").id(c.ts.to_string()).data(json::to_json(&c.to_value()).to_string());
                if tx.blocking_send(ev).is_err() {
                    return; // client went away
                }
            }
            if full {
                continue;
            }
            if tx.is_closed() {
                return;
            }
            gen = engine.notifier.wait_past(gen, Duration::from_secs(15));
        }
    });
    Ok(sse_from(rx))
}

/// `POST /v1/live/{name}`: register (if missing) and stream snapshot + deltas.
async fn live(
    State(st): State<AppState>,
    Extension(c): Extension<Caller>,
    Path(name): Path<String>,
    body: Option<LenientJson<J>>,
) -> Result<SseStream, ApiError> {
    let request = match body {
        Some(LenientJson(J::Null)) | None => None,
        Some(LenientJson(b)) => Some(value_of(&b)?),
    };
    let already = st.engine.live_list().iter().any(|v| v.as_map().and_then(|m| m.get("name")).and_then(|n| n.as_str()) == Some(name.as_str()));
    if already {
        check(&c, &doc(vec![("live", Value::Text("poll".into())), ("name", Value::Text(name.clone()))]))?;
    } else {
        let inner = match &request {
            Some(Value::Map(m)) if m.contains_key("request") => m.get("request").cloned().unwrap_or(Value::Null),
            Some(other) => other.clone(),
            None => Value::Null,
        };
        check(&c, &doc(vec![("live", Value::Text("create".into())), ("name", Value::Text(name.clone())), ("request", inner)]))?;
    }
    let (tx, rx) = tokio::sync::mpsc::channel::<Event>(64);
    let engine = st.engine.clone();
    tokio::task::spawn_blocking(move || {
        let send_err = |e: EngineError| {
            let _ = tx.blocking_send(Event::default().event("error").data(json::to_json(&mmdb_core::request::error_value(&e)).to_string()));
        };
        // register if needed
        let known = engine.live_list().iter().any(|v| v.as_map().and_then(|m| m.get("name")).and_then(|n| n.as_str()) == Some(name.as_str()));
        if !known {
            match request {
                Some(req) => {
                    let (req, persist) = match &req {
                        Value::Map(m) if m.contains_key("request") => {
                            (m.get("request").cloned().unwrap_or(Value::Null), m.get("persist").and_then(|p| p.as_bool()).unwrap_or(false))
                        }
                        other => (other.clone(), false),
                    };
                    if let Err(e) = engine.live_register(&name, req, persist) {
                        send_err(e);
                        return;
                    }
                }
                None => {
                    send_err(EngineError::NotFound);
                    return;
                }
            }
        }
        let (mut generation, _) = match engine.live_poll(&name) {
            Ok(r) => r,
            Err(e) => {
                send_err(e);
                return;
            }
        };
        let snapshot = match engine.live_snapshot(&name) {
            Ok(s) => s,
            Err(e) => {
                send_err(e);
                return;
            }
        };
        let snap = Value::Array(snapshot.into_iter().map(Value::Map).collect());
        let snap_ev = Event::default()
            .event("snapshot")
            .id(generation.to_string())
            .data(json::to_json(&doc(vec![("name", Value::Text(name.clone())), ("docs", snap)])).to_string());
        if tx.blocking_send(snap_ev).is_err() {
            return;
        }
        let mut gen = engine.notifier.generation();
        loop {
            gen = engine.notifier.wait_past(gen, Duration::from_secs(15));
            if tx.is_closed() {
                return;
            }
            match engine.live_poll(&name) {
                Ok((g, deltas)) => {
                    generation = g;
                    for d in deltas {
                        let ev = Event::default().event("delta").id(generation.to_string()).data(json::to_json(&d.to_value()).to_string());
                        if tx.blocking_send(ev).is_err() {
                            return;
                        }
                    }
                }
                Err(e) => {
                    send_err(e);
                    return;
                }
            }
        }
    });
    Ok(sse_from(rx))
}

// -------------------------------------------------------------------- auth api

fn unauthorized(code: &str, msg: &str) -> ApiError {
    ApiError(StatusCode::UNAUTHORIZED, j!({"error": {"code": code, "message": msg, "status": 401}}), Vec::new())
}

/// Admin = a logged-in or auth-file principal with the admin role, or an
/// anonymous caller (shared token, or development mode with no users).
fn caller_is_admin(c: &Caller) -> bool {
    c.0.as_ref().map(|p| p.is_admin()).unwrap_or(true)
}

fn user_json(u: &users::UserInfo) -> J {
    j!({"name": u.name, "roles": u.roles, "createdAt": u.created_at})
}

async fn auth_status(State(st): State<AppState>, Extension(c): Extension<Caller>) -> ApiResult {
    let engine = st.engine.clone();
    let n = tokio::task::spawn_blocking(move || users::count(&engine)).await??;
    st.users_exist.store(n > 0, std::sync::atomic::Ordering::Release);
    let file_tokens = st.auth.as_ref().map(|a| !a.tokens.is_empty()).unwrap_or(false);
    let user = c.0.as_ref().and_then(|p| p.user.as_ref().map(|u| j!({"name": u, "roles": p.roles})));
    Ok(Json(j!({
        "setupRequired": n == 0 && !file_tokens,
        "authRequired": st.auth_required(),
        "user": user,
        "version": VERSION,
    })))
}

fn creds(body: &J) -> Result<(String, String), ApiError> {
    let user = body.get("user").and_then(|u| u.as_str()).ok_or_else(|| bad("'user' is required"))?.to_string();
    let password = body.get("password").and_then(|u| u.as_str()).ok_or_else(|| bad("'password' is required"))?.to_string();
    Ok((user, password))
}

fn roles_of(body: &J) -> Option<Vec<String>> {
    body.get("roles").and_then(|r| r.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
}

async fn auth_setup(State(st): State<AppState>, LenientJson(body): LenientJson<J>) -> ApiResult {
    let (user, password) = creds(&body)?;
    let engine = st.engine.clone();
    let n = tokio::task::spawn_blocking(move || users::count(&engine)).await??;
    if n > 0 {
        return Err(forbidden("setup already done: an administrator exists, log in instead".into()));
    }
    let engine = st.engine.clone();
    let u2 = user.clone();
    let info = tokio::task::spawn_blocking(move || users::create(&engine, &u2, &password, &["admin".to_string()])).await??;
    st.refresh_users_flag();
    let (token, expires) = st.sessions.create(&info.name, info.roles.clone());
    Ok(Json(j!({"token": token, "user": user_json(&info), "expires": expires})))
}

async fn auth_login(State(st): State<AppState>, LenientJson(body): LenientJson<J>) -> ApiResult {
    let (user, password) = creds(&body)?;
    let engine = st.engine.clone();
    let found = tokio::task::spawn_blocking(move || users::verify(&engine, &user, &password)).await??;
    match found {
        Some(info) => {
            let (token, expires) = st.sessions.create(&info.name, info.roles.clone());
            Ok(Json(j!({"token": token, "user": user_json(&info), "expires": expires})))
        }
        None => Err(unauthorized("invalid_credentials", "unknown user or wrong password")),
    }
}

async fn auth_logout(State(st): State<AppState>, headers: axum::http::HeaderMap) -> ApiResult {
    let bearer = headers.get(header::AUTHORIZATION).and_then(|h| h.to_str().ok()).and_then(|h| h.strip_prefix("Bearer "));
    let revoked = bearer.map(|t| st.sessions.revoke(t)).unwrap_or(false);
    Ok(Json(j!({"ok": true, "revoked": revoked})))
}

async fn auth_me(Extension(c): Extension<Caller>) -> ApiResult {
    match c.0.as_ref().and_then(|p| p.user.as_ref().map(|u| (u.clone(), p.roles.clone()))) {
        Some((name, roles)) => Ok(Json(j!({"user": {"name": name, "roles": roles}}))),
        None => Ok(Json(j!({"user": {"name": null, "roles": if caller_is_admin(&c) { vec!["admin"] } else { vec![] }, "anonymous": true}}))),
    }
}

async fn users_list(State(st): State<AppState>, Extension(c): Extension<Caller>) -> ApiResult {
    if !caller_is_admin(&c) {
        return Err(forbidden("listing users requires the admin role".into()));
    }
    let engine = st.engine.clone();
    let list = tokio::task::spawn_blocking(move || users::list(&engine)).await??;
    Ok(Json(j!({"users": list.iter().map(user_json).collect::<Vec<_>>()})))
}

async fn users_create(State(st): State<AppState>, Extension(c): Extension<Caller>, LenientJson(body): LenientJson<J>) -> ApiResult {
    if !caller_is_admin(&c) {
        return Err(forbidden("creating users requires the admin role".into()));
    }
    let (user, password) = creds(&body)?;
    let roles = roles_of(&body).unwrap_or_else(|| vec!["reader".to_string()]);
    let engine = st.engine.clone();
    let info = tokio::task::spawn_blocking(move || users::create(&engine, &user, &password, &roles)).await??;
    st.refresh_users_flag();
    Ok(Json(j!({"user": user_json(&info)})))
}

async fn users_update(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(name): Path<String>, LenientJson(body): LenientJson<J>) -> ApiResult {
    let is_admin = caller_is_admin(&c);
    let is_self = c.0.as_ref().and_then(|p| p.user.as_deref()) == Some(name.as_str());
    let password = body.get("password").and_then(|p| p.as_str()).map(|s| s.to_string());
    let roles = roles_of(&body);
    if !is_admin {
        if !is_self {
            return Err(forbidden("only administrators may change other users".into()));
        }
        if roles.is_some() {
            return Err(forbidden("only administrators may change roles".into()));
        }
    }
    let engine = st.engine.clone();
    let n2 = name.clone();
    let info = tokio::task::spawn_blocking(move || users::update(&engine, &n2, password.as_deref(), roles.as_deref())).await??;
    if body.get("roles").is_some() {
        st.sessions.revoke_user(&name);
    }
    Ok(Json(j!({"user": user_json(&info)})))
}

async fn users_delete(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(name): Path<String>) -> ApiResult {
    if !caller_is_admin(&c) {
        return Err(forbidden("deleting users requires the admin role".into()));
    }
    let engine = st.engine.clone();
    let n2 = name.clone();
    tokio::task::spawn_blocking(move || users::delete(&engine, &n2)).await??;
    st.sessions.revoke_user(&name);
    st.refresh_users_flag();
    Ok(Json(j!({"ok": true})))
}

// ------------------------------------------------------------------------- ai providers

/// `GET /v1/ai/providers`: configured providers (no keys), presets and the config path.
async fn ai_providers_list(State(st): State<AppState>, Extension(c): Extension<Caller>) -> ApiResult {
    if !caller_is_admin(&c) {
        return Err(forbidden("managing AI providers requires the admin role".into()));
    }
    let engine = st.engine.clone();
    let out = tokio::task::spawn_blocking(move || {
        let file = mmdb_ai::AiFile::load();
        let active: Vec<J> = engine.ai().map(|p| p.ask_providers().iter().map(mmdb_types::json::to_json).collect()).unwrap_or_default();
        let active_default = active.iter().find(|p| p["default"].as_bool().unwrap_or(false)).and_then(|p| p["id"].as_str().map(|s| s.to_string()));
        let stored: Vec<J> = file.providers.iter().map(|p| mmdb_types::json::to_json(&p.public(file.default.as_deref() == Some(p.id.as_str())))).collect();
        let presets: Vec<J> = mmdb_ai::presets().iter().map(mmdb_types::json::to_json).collect();
        j!({"active": active, "default": active_default, "stored": stored, "presets": presets, "configPath": mmdb_ai::AiFile::path().display().to_string(), "anthropicSignedIn": mmdb_ai::credentials_present()})
    })
    .await?;
    Ok(Json(out))
}

fn reinstall_ai(engine: &Engine) -> J {
    let summary = mmdb_ai::install(engine);
    j!({"ask": summary.ask, "askError": summary.ask_error, "providers": summary.ask_providers, "embed": summary.embed, "dims": summary.dims})
}

/// `PUT /v1/ai/providers/:id`: add or update a provider and apply it without a restart.
/// Body: `{kind: "openai"|"anthropic", url?, apiKey?, model?, default?: bool, test?: bool}`.
async fn ai_providers_put(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(id): Path<String>, LenientJson(body): LenientJson<J>) -> ApiResult {
    if !caller_is_admin(&c) {
        return Err(forbidden("managing AI providers requires the admin role".into()));
    }
    if id.is_empty() || !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') || id.len() > 40 {
        return Err(ApiError::bad("provider id must be 1-40 characters: letters, digits, '-' or '_'".into()));
    }
    let str_field = |k: &str| body.get(k).and_then(|v| v.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let kind = str_field("kind").unwrap_or_else(|| if id == "anthropic" { "anthropic".into() } else { "openai".into() });
    if kind != "openai" && kind != "anthropic" {
        return Err(ApiError::bad("kind must be 'openai' (any OpenAI-compatible chat API) or 'anthropic'".into()));
    }
    let cfg = mmdb_ai::AskProviderConfig { id: id.clone(), kind: kind.clone(), url: str_field("url"), api_key: str_field("apiKey"), model: str_field("model") };
    if kind == "openai" && cfg.url.is_none() {
        return Err(ApiError::bad("url is required for an OpenAI-compatible provider, e.g. https://api.deepseek.com/v1".into()));
    }
    if kind == "openai" && cfg.model.is_none() {
        return Err(ApiError::bad("model is required, e.g. deepseek-chat".into()));
    }
    let make_default = body.get("default").and_then(|v| v.as_bool()).unwrap_or(false);
    let test = body.get("test").and_then(|v| v.as_bool()).unwrap_or(true);
    let engine = st.engine.clone();
    let out = tokio::task::spawn_blocking(move || -> std::result::Result<J, ApiError> {
        let mut file = mmdb_ai::AiFile::load();
        file.upsert(cfg, make_default);
        file.save().map_err(|e| ApiError::internal(format!("could not write {}: {e}", mmdb_ai::AiFile::path().display())))?;
        let summary = reinstall_ai(&engine);
        let mut out = j!({"ok": true, "id": id, "summary": summary});
        if test {
            let opts = mmdb_core::ai::AskOptions { max_steps: 1, provider: Some(id.clone()), ..Default::default() };
            let probe = engine.ai().ok_or_else(|| ApiError::internal("AI not installed".into()))?.ask(
                &engine,
                mmdb_core::catalog::DEFAULT_DB,
                "Reply with the single word OK and do not call any tool.",
                &opts,
            );
            match probe {
                Ok(r) => {
                    out["test"] = j!({"ok": true, "model": r.model, "answer": r.answer.chars().take(200).collect::<String>()});
                }
                Err(e) => {
                    out["test"] = j!({"ok": false, "error": e.to_string()});
                }
            }
        }
        Ok(out)
    })
    .await??;
    Ok(Json(out))
}

/// `DELETE /v1/ai/providers/:id`: forget a stored provider and apply.
async fn ai_providers_delete(State(st): State<AppState>, Extension(c): Extension<Caller>, Path(id): Path<String>) -> ApiResult {
    if !caller_is_admin(&c) {
        return Err(forbidden("managing AI providers requires the admin role".into()));
    }
    let engine = st.engine.clone();
    let out = tokio::task::spawn_blocking(move || -> std::result::Result<J, ApiError> {
        let mut file = mmdb_ai::AiFile::load();
        let removed = file.remove(&id);
        file.save().map_err(|e| ApiError::internal(format!("could not write {}: {e}", mmdb_ai::AiFile::path().display())))?;
        Ok(j!({"ok": true, "removed": removed, "summary": reinstall_ai(&engine)}))
    })
    .await??;
    Ok(Json(out))
}

/// `POST /v1/ai/providers/default`: `{id}` selects the default provider.
async fn ai_providers_default(State(st): State<AppState>, Extension(c): Extension<Caller>, LenientJson(body): LenientJson<J>) -> ApiResult {
    if !caller_is_admin(&c) {
        return Err(forbidden("managing AI providers requires the admin role".into()));
    }
    let id = body.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()).ok_or_else(|| ApiError::bad("id is required".into()))?;
    let engine = st.engine.clone();
    let out = tokio::task::spawn_blocking(move || -> std::result::Result<J, ApiError> {
        let mut file = mmdb_ai::AiFile::load();
        file.default = Some(id);
        file.save().map_err(|e| ApiError::internal(format!("could not write {}: {e}", mmdb_ai::AiFile::path().display())))?;
        Ok(j!({"ok": true, "summary": reinstall_ai(&engine)}))
    })
    .await??;
    Ok(Json(out))
}

// ------------------------------------------------------------------------- app

pub fn router(engine: Arc<Engine>, opts: ServerOptions) -> Router {
    let users_exist = users::count(&engine).unwrap_or(0) > 0;
    let state = AppState {
        engine,
        token: opts.token.map(Arc::new),
        auth: opts.auth.map(Arc::new),
        leader_hint: opts.leader_hint,
        cluster_status: opts.cluster_status,
        metrics: Arc::new(metrics::Metrics::new()),
        sessions: Arc::new(sessions::Sessions::new()),
        users_exist: Arc::new(std::sync::atomic::AtomicBool::new(users_exist)),
    };
    let mut r = Router::new().route("/healthz", get(healthz));
    if opts.metrics.unwrap_or(true) {
        r = r.route("/metrics", get(metrics_route));
    }
    if opts.ui.unwrap_or(true) {
        r = r.merge(ui::routes());
        r = r.merge(docs_site::routes());
    }
    if opts.mcp.unwrap_or(true) {
        r = r.route("/mcp", post(mcp_endpoint).get(mcp_get));
    }
    if opts.ai_admin.unwrap_or(true) {
        r = r
            .route("/v1/ai/providers", get(ai_providers_list))
            .route("/v1/ai/providers/default", post(ai_providers_default))
            .route("/v1/ai/providers/:id", axum::routing::put(ai_providers_put).delete(ai_providers_delete));
    }
    r.route("/v1/stats", get(stats))
        .route("/v1/cluster/status", get(cluster_status))
        .route("/v1/auth/status", get(auth_status))
        .route("/v1/auth/setup", post(auth_setup))
        .route("/v1/auth/login", post(auth_login))
        .route("/v1/auth/logout", post(auth_logout))
        .route("/v1/auth/me", get(auth_me))
        .route("/v1/auth/users", get(users_list).post(users_create))
        .route("/v1/auth/users/:name", axum::routing::put(users_update).delete(users_delete))
        .route("/v1/db", post(db))
        .route("/v1/kv/:coll", get(kv_scan))
        .route("/v1/kv/:coll/:key", get(kv_get).put(kv_put).delete(kv_del))
        .route("/v1/collections", get(collections))
        .route("/v1/collections/:coll/docs", get(docs_find).post(docs_insert))
        .route("/v1/collections/:coll/docs/:id", get(doc_get).put(doc_put).patch(doc_patch).delete(doc_delete))
        .route("/v1/blobs", post(blob_put))
        .route("/v1/blobs/:hash", get(blob_get))
        .route("/v1/changes", get(changes))
        .route("/v1/live/:name", post(live))
        .route("/v1/sync/clock", get(sync_clock))
        .route("/v1/sync/pull", post(sync_pull))
        .route("/v1/sync/push", post(sync_push))
        .layer(DefaultBodyLimit::max(64 << 20))
        .layer(middleware::from_fn_with_state(state.clone(), auth_and_cors))
        .with_state(state)
}

/// Backwards-compatible entry point: a single shared bearer token.
pub async fn serve_with_token(engine: Arc<Engine>, addr: SocketAddr, token: Option<String>) -> anyhow::Result<()> {
    serve(engine, addr, ServerOptions { token, ..Default::default() }).await
}

/// Serve the engine over HTTP until the task is cancelled or Ctrl-C.
pub async fn serve(engine: Arc<Engine>, addr: SocketAddr, opts: ServerOptions) -> anyhow::Result<()> {
    let app = router(engine.clone(), opts);
    // background maintenance
    let maint = engine.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.tick().await;
        loop {
            tick.tick().await;
            let e = maint.clone();
            if let Ok(Err(err)) = tokio::task::spawn_blocking(move || e.maintenance()).await {
                eprintln!("mmdb: maintenance failed: {err}");
            }
        }
    });
    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!("mmdb {VERSION} listening on http://{addr}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
