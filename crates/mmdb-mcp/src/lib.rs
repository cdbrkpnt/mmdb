//! Model Context Protocol (spec 2025-06-18) server for mmdb.
//!
//! Hand-written JSON-RPC 2.0 over two transports: stdio (newline-delimited
//! or `Content-Length` framed) and Streamable HTTP (`POST /mcp`). Every tool
//! lowers to an mmdb request document and runs through
//! [`mmdb_core::request::execute`], so an agent sees exactly what the HTTP
//! API offers: databases, collections, shapes, find, aggregate, hybrid
//! search, writes, history, key-value, memory and raw requests.

mod tools;

use std::io::{BufRead, Write};
use std::sync::Arc;
use std::time::Instant;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use mmdb_core::request::{error_value, execute};
use mmdb_core::{Engine, EngineError};
use mmdb_types::json;
use serde_json::{json as j, Value as J};

pub use tools::{tool_definitions, ToolDef};

pub const PROTOCOL_VERSION: &str = "2025-06-18";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Tool results longer than this are truncated with a note.
pub const MAX_RESULT_BYTES: usize = 60 * 1024;

#[derive(Clone, Debug, Default)]
pub struct McpOptions {
    /// Hide every mutating tool (`insert`, `update`, `delete`, `kv_put`, `remember`, `run_request`).
    pub readonly: bool,
    /// When set, `POST /mcp` requires `Authorization: Bearer <token>`.
    pub token: Option<String>,
}

/// The protocol handler. Transport-agnostic: feed it JSON-RPC values.
#[derive(Clone)]
pub struct McpServer {
    engine: Arc<Engine>,
    readonly: bool,
}

impl McpServer {
    pub fn new(engine: Arc<Engine>, readonly: bool) -> McpServer {
        McpServer { engine, readonly }
    }

    pub fn readonly(&self) -> bool {
        self.readonly
    }

    /// Handle one JSON-RPC message or a batch. Returns `None` when nothing
    /// must be sent back (notifications only).
    pub fn handle_message(&self, msg: &J) -> Option<J> {
        match msg {
            J::Array(items) => {
                if items.is_empty() {
                    return Some(error_response(J::Null, -32600, "empty batch"));
                }
                let out: Vec<J> = items.iter().filter_map(|m| self.handle_one(m)).collect();
                if out.is_empty() {
                    None
                } else {
                    Some(J::Array(out))
                }
            }
            other => self.handle_one(other),
        }
    }

    fn handle_one(&self, msg: &J) -> Option<J> {
        let Some(obj) = msg.as_object() else {
            return Some(error_response(J::Null, -32600, "request must be a JSON object"));
        };
        let id = obj.get("id").cloned();
        let method = match obj.get("method").and_then(|m| m.as_str()) {
            Some(m) => m.to_string(),
            None => return Some(error_response(id.unwrap_or(J::Null), -32600, "missing method")),
        };
        let params = obj.get("params").cloned().unwrap_or(J::Object(Default::default()));
        let is_notification = id.is_none();
        let result = self.dispatch(&method, &params);
        if is_notification {
            return None;
        }
        let id = id.unwrap();
        Some(match result {
            Ok(v) => j!({"jsonrpc": "2.0", "id": id, "result": v}),
            Err((code, message)) => error_response(id, code, &message),
        })
    }

    fn dispatch(&self, method: &str, params: &J) -> Result<J, (i64, String)> {
        match method {
            "initialize" => Ok(j!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {"listChanged": false}, "resources": {"subscribe": false, "listChanged": false}},
                "serverInfo": {"name": "mmdb", "version": SERVER_VERSION},
                "instructions": "mmdb is a multi-model NoSQL database. Start with list_databases and describe_collection to learn the data, then use find, aggregate or search. Collections are addressed by database and name; request documents follow the mmdb JSON request language (filters like {\"age\": {\"$gte\": 18}}, pipelines of stages like $match, $group, $sort)."
            })),
            "notifications/initialized" | "notifications/cancelled" | "notifications/roots/list_changed" => Ok(J::Null),
            "ping" => Ok(j!({})),
            "tools/list" => Ok(j!({"tools": tool_definitions(self.readonly).iter().map(ToolDef::to_json).collect::<Vec<_>>()})),
            "tools/call" => {
                let name = params.get("name").and_then(|n| n.as_str()).ok_or((-32602, "tools/call needs params.name".to_string()))?;
                let args = params.get("arguments").cloned().unwrap_or(J::Object(Default::default()));
                Ok(self.call_tool(name, &args))
            }
            "resources/list" => Ok(j!({"resources": self.list_resources()})),
            "resources/read" => {
                let uri = params.get("uri").and_then(|u| u.as_str()).ok_or((-32602, "resources/read needs params.uri".to_string()))?;
                self.read_resource(uri).map_err(|m| (-32002, m))
            }
            "resources/templates/list" => Ok(
                j!({"resourceTemplates": [{"uriTemplate": "mmdb://{database}/{collection}", "name": "collection", "description": "Shape summary, indexes and document count of one collection", "mimeType": "application/json"}]}),
            ),
            "prompts/list" => Ok(j!({"prompts": []})),
            "logging/setLevel" => Ok(j!({})),
            "completion/complete" => Ok(j!({"completion": {"values": [], "hasMore": false}})),
            other => Err((-32601, format!("method not found: {other}"))),
        }
    }

    /// Run a tool and wrap the outcome in an MCP tool result.
    pub fn call_tool(&self, name: &str, args: &J) -> J {
        let started = Instant::now();
        let outcome = self.call_tool_inner(name, args);
        if std::env::var("MMDB_LOG").map(|v| v == "1" || v == "debug").unwrap_or(false) {
            eprintln!("mcp tool {name} {:?} {}", started.elapsed(), if outcome.is_ok() { "ok" } else { "error" });
        }
        match outcome {
            Ok(v) => tool_result(&v, false),
            Err(e) => tool_result(&json::to_json(&error_value(&e)), true),
        }
    }

    fn call_tool_inner(&self, name: &str, args: &J) -> Result<J, EngineError> {
        if self.readonly && tools::is_mutating(name) {
            return Err(EngineError::bad(format!("tool {name} is not available: this MCP server is read-only")));
        }
        if !tools::tool_definitions(false).iter().any(|t| t.name == name) {
            return Err(EngineError::bad(format!("unknown tool {name}")));
        }
        tools::run(self, name, args)
    }

    fn run(&self, request: &J) -> Result<J, EngineError> {
        let req = json::from_json(request)?;
        let out = execute(&self.engine, &req)?;
        Ok(json::to_json(&out))
    }

    fn list_resources(&self) -> Vec<J> {
        let mut out = Vec::new();
        let Ok(dbs) = self.run(&j!({"listDatabases": true})) else { return out };
        for db in dbs.get("databases").and_then(|d| d.as_array()).cloned().unwrap_or_default() {
            let Some(name) = db.get("name").and_then(|n| n.as_str()) else { continue };
            let Ok(cols) = self.run(&j!({"listCollections": true, "db": name})) else { continue };
            for c in cols.get("collections").and_then(|c| c.as_array()).cloned().unwrap_or_default() {
                let short = c.get("collection").and_then(|s| s.as_str()).or_else(|| c.get("name").and_then(|s| s.as_str())).unwrap_or("?");
                out.push(j!({
                    "uri": format!("mmdb://{name}/{short}"),
                    "name": format!("{name}.{short}"),
                    "description": "Collection shape summary, indexes and document count",
                    "mimeType": "application/json"
                }));
            }
        }
        out
    }

    fn read_resource(&self, uri: &str) -> Result<J, String> {
        let rest = uri.strip_prefix("mmdb://").ok_or_else(|| format!("unknown resource {uri}"))?;
        let (db, coll) = rest.split_once('/').ok_or_else(|| format!("resource uri must be mmdb://<db>/<collection>, got {uri}"))?;
        let described = tools::describe(self, db, coll).map_err(|e| e.to_string())?;
        Ok(j!({"contents": [{"uri": uri, "mimeType": "application/json", "text": serde_json::to_string_pretty(&described).unwrap_or_default()}]}))
    }

    /// Used by the tool module for multi-request tools.
    pub(crate) fn run_request(&self, request: &J) -> Result<J, EngineError> {
        self.run(request)
    }
}

fn error_response(id: J, code: i64, message: &str) -> J {
    j!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn tool_result(v: &J, is_error: bool) -> J {
    let mut text = serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string());
    if text.len() > MAX_RESULT_BYTES {
        let mut cut = MAX_RESULT_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n... [truncated: result exceeded 60 KB; narrow the query with a filter, projection or limit]");
    }
    let mut out = j!({"content": [{"type": "text", "text": text}]});
    if is_error {
        out["isError"] = J::Bool(true);
    } else {
        out["structuredContent"] = v.clone();
    }
    out
}

// ------------------------------------------------------------------ stdio

/// Serve MCP over stdin/stdout. Accepts newline-delimited JSON-RPC, or
/// `Content-Length` framing when the first byte read is `C`.
pub fn run_stdio(engine: Arc<Engine>, readonly: bool) -> anyhow::Result<()> {
    let server = McpServer::new(engine, readonly);
    let stdin = std::io::stdin();
    let mut reader = std::io::BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let framed = match reader.fill_buf() {
        Ok(buf) if !buf.is_empty() => buf[0] == b'C',
        _ => return Ok(()),
    };
    loop {
        let msg: Option<J> = if framed { read_framed(&mut reader)? } else { read_line_json(&mut reader)? };
        let Some(msg) = msg else { break };
        if let Some(resp) = server.handle_message(&msg) {
            let text = serde_json::to_string(&resp)?;
            if framed {
                write!(out, "Content-Length: {}\r\n\r\n{}", text.len(), text)?;
            } else {
                writeln!(out, "{text}")?;
            }
            out.flush()?;
        }
    }
    Ok(())
}

fn read_line_json<R: BufRead>(r: &mut R) -> anyhow::Result<Option<J>> {
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        return match serde_json::from_str::<J>(t) {
            Ok(v) => Ok(Some(v)),
            Err(e) => Ok(Some(j!({"jsonrpc": "2.0", "method": "__parse_error__", "params": {"message": e.to_string()}}))),
        };
    }
}

fn read_framed<R: BufRead>(r: &mut R) -> anyhow::Result<Option<J>> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let t = line.trim_end();
        if t.is_empty() {
            break;
        }
        if let Some(v) = t.strip_prefix("Content-Length:") {
            len = v.trim().parse().ok();
        }
    }
    let Some(len) = len else { return Ok(None) };
    let mut buf = vec![0u8; len];
    std::io::Read::read_exact(r, &mut buf)?;
    Ok(Some(serde_json::from_slice(&buf)?))
}

// ------------------------------------------------------------------- HTTP

#[derive(Clone)]
struct HttpState {
    server: McpServer,
    token: Option<String>,
}

/// Streamable HTTP transport: `POST /mcp` takes one JSON-RPC message or a
/// batch and answers with JSON; `GET /mcp` answers 405 so probing clients
/// fall back to POST. Mount under the path you want (the paths here are
/// `/mcp` relative to the mount).
pub fn router(engine: Arc<Engine>, opts: McpOptions) -> Router {
    let state = HttpState { server: McpServer::new(engine, opts.readonly), token: opts.token };
    Router::new().route("/mcp", get(mcp_get).post(mcp_post)).with_state(state)
}

async fn mcp_get() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")], "mmdb MCP endpoint: send JSON-RPC with POST").into_response()
}

async fn mcp_post(State(st): State<HttpState>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(expected) = &st.token {
        let ok = headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.strip_prefix("Bearer "))
            .map(|t| t.trim() == expected)
            .unwrap_or(false);
        if !ok {
            return (
                StatusCode::UNAUTHORIZED,
                axum::Json(j!({"jsonrpc": "2.0", "id": null, "error": {"code": -32001, "message": "unauthorized: bearer token required"}})),
            )
                .into_response();
        }
    }
    let msg: J = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, axum::Json(error_response(J::Null, -32700, &format!("parse error: {e}")))).into_response(),
    };
    let server = st.server.clone();
    let resp = tokio::task::spawn_blocking(move || server.handle_message(&msg)).await.ok().flatten();
    match resp {
        Some(v) => (StatusCode::OK, [(header::CONTENT_TYPE, "application/json")], v.to_string()).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}
