//! mmdb-router: a stateless sharding router.
//!
//! It speaks the same HTTP/JSON API as `mmdb-server` and spreads documents
//! over N backend mmdb servers by a hash of `_id`. Targeted operations go to
//! the owning shard; untargeted ones scatter to every shard and merge in the
//! router. Aggregations run their leading `$match` on the shards and the
//! remaining stages in the router process on the merged documents.
//!
//! v1 limitations (each returns 501 with a message): cross-shard
//! transactions, `changes`, `live`, `sync`, blobs, `shapes`, upserts without
//! an `_id` filter, and in-router pipeline stages that need a base
//! collection (`$lookup`, `$graphLookup`, `$traverse`, `$search`, `$knn`,
//! `$geoNear`, `$out`, `$merge`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::Router;
use mmdb_core::expr::Vars;
use mmdb_core::pipeline::{self, Source};
use mmdb_core::{Engine, EngineOptions};
use mmdb_types::{json, Document, Value};
use serde_json::{json as j, Value as J};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug)]
pub struct RouterConfig {
    /// Base URLs of the backend servers, e.g. `http://10.0.0.1:7777`.
    pub shards: Vec<String>,
    /// Bearer token sent to shards and required from clients when set.
    pub token: Option<String>,
    pub listen: SocketAddr,
}

/// Which shard owns a document id: FNV-1a 64 over the memcomparable
/// encoding of the id, modulo the shard count.
pub fn shard_for(id: &Value, n: usize) -> usize {
    let bytes = mmdb_types::key::encode(id);
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    (h % n.max(1) as u64) as usize
}

pub struct RouterState {
    shards: Vec<String>,
    token: Option<String>,
    agent: ureq::Agent,
    /// A scratch engine used to run pipeline stages on merged documents.
    engine: Engine,
    _scratch: std::path::PathBuf,
}

impl RouterState {
    pub fn new(shards: Vec<String>, token: Option<String>) -> anyhow::Result<RouterState> {
        if shards.is_empty() {
            anyhow::bail!("router needs at least one shard");
        }
        let scratch = std::env::temp_dir().join(format!("mmdb-router-{}-{}", std::process::id(), mmdb_types::time::now_nanos()));
        let mut opts = EngineOptions::default();
        opts.store.durability = mmdb_kernel::Durability::None;
        let engine = Engine::open(&scratch, opts)?;
        let agent = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(30)).build();
        Ok(RouterState { shards: shards.into_iter().map(|s| s.trim_end_matches('/').to_string()).collect(), token, agent, engine, _scratch: scratch })
    }
}

#[derive(Debug)]
pub struct RouterError {
    pub status: u16,
    pub body: J,
}

impl RouterError {
    fn new(status: u16, code: &str, msg: impl Into<String>) -> RouterError {
        let msg = msg.into();
        RouterError { status, body: j!({"error": {"code": code, "message": msg, "status": status}}) }
    }
    fn bad(msg: impl Into<String>) -> RouterError {
        RouterError::new(400, "bad_request", msg)
    }
    fn unsupported(msg: impl Into<String>) -> RouterError {
        RouterError::new(501, "unsupported", msg)
    }
}

impl From<mmdb_core::EngineError> for RouterError {
    fn from(e: mmdb_core::EngineError) -> Self {
        RouterError { status: e.status(), body: json::to_json(&mmdb_core::request::error_value(&e)) }
    }
}
impl From<mmdb_types::TypeError> for RouterError {
    fn from(e: mmdb_types::TypeError) -> Self {
        RouterError::bad(e.to_string())
    }
}

impl IntoResponse for RouterError {
    fn into_response(self) -> Response {
        (StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), axum::Json(self.body)).into_response()
    }
}

type RResult<T> = Result<T, RouterError>;

// ------------------------------------------------------------------ shard IO

fn call_shard(st: &RouterState, shard: usize, req: &J) -> RResult<J> {
    let url = format!("{}/v1/db", st.shards[shard]);
    let mut r = st.agent.post(&url).set("content-type", "application/json");
    if let Some(t) = &st.token {
        r = r.set("authorization", &format!("Bearer {t}"));
    }
    match r.send_json(req) {
        Ok(resp) => resp.into_json::<J>().map_err(|e| RouterError::new(502, "bad_gateway", format!("shard {shard}: invalid response: {e}"))),
        Err(ureq::Error::Status(code, resp)) => {
            let body: J = resp.into_json().unwrap_or(J::Null);
            Err(RouterError {
                status: code,
                body: if body.is_null() {
                    j!({"error": {"code": "shard_error", "message": format!("shard {shard} returned {code}"), "status": code}})
                } else {
                    body
                },
            })
        }
        Err(e) => Err(RouterError::new(502, "bad_gateway", format!("shard {shard} unreachable: {e}"))),
    }
}

fn scatter(st: &RouterState, req: &J) -> RResult<Vec<J>> {
    // Sequential fan-out keeps the client simple; shards are usually few.
    (0..st.shards.len()).map(|i| call_shard(st, i, req)).collect()
}

/// Forward an arbitrary REST call verbatim to one shard.
fn forward_raw(
    st: &RouterState,
    shard: usize,
    method: &Method,
    path_and_query: &str,
    body: &[u8],
    content_type: Option<&str>,
) -> (u16, Vec<u8>, Option<String>) {
    let url = format!("{}{}", st.shards[shard], path_and_query);
    let mut r = st.agent.request(method.as_str(), &url);
    if let Some(t) = &st.token {
        r = r.set("authorization", &format!("Bearer {t}"));
    }
    if let Some(ct) = content_type {
        r = r.set("content-type", ct);
    }
    let resp = if body.is_empty() && matches!(*method, Method::GET | Method::DELETE) { r.call() } else { r.send_bytes(body) };
    match resp {
        Ok(resp) | Err(ureq::Error::Status(_, resp)) => {
            let status = resp.status();
            let ct = resp.header("content-type").map(|s| s.to_string());
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut resp.into_reader(), &mut buf);
            (status, buf, ct)
        }
        Err(e) => {
            (502, j!({"error": {"code": "bad_gateway", "message": e.to_string(), "status": 502}}).to_string().into_bytes(), Some("application/json".into()))
        }
    }
}

// -------------------------------------------------------------- request routing

const TXN_OPS: &[&str] =
    &["insert", "find", "findOne", "update", "updateOne", "replace", "delete", "deleteOne", "count", "aggregate", "get", "put", "del", "scan"];
const ADMIN_FANOUT: &[&str] = &["createCollection", "dropCollection", "createIndex", "dropIndex"];
const UNSUPPORTED: &[&str] = &[
    "changes",
    "live",
    "sync",
    "shapes",
    "createFunction",
    "dropFunction",
    "callFunction",
    "listFunctions",
    "createTrigger",
    "dropTrigger",
    "listTriggers",
    "runTriggers",
    "maintenance",
    "verify",
];

fn op_of(m: &serde_json::Map<String, J>) -> RResult<&'static str> {
    const KNOWN: &[&str] = &[
        "transaction",
        "insert",
        "find",
        "findOne",
        "update",
        "updateOne",
        "replace",
        "delete",
        "deleteOne",
        "count",
        "aggregate",
        "get",
        "put",
        "del",
        "scan",
        "createCollection",
        "dropCollection",
        "listCollections",
        "createIndex",
        "dropIndex",
        "listIndexes",
        "shapes",
        "history",
        "diff",
        "changes",
        "live",
        "sync",
        "stats",
        "verify",
        "maintenance",
        "ping",
        "explain",
        "createFunction",
        "dropFunction",
        "listFunctions",
        "callFunction",
        "createTrigger",
        "dropTrigger",
        "listTriggers",
        "runTriggers",
    ];
    if m.get("explain").map(|v| v.as_bool().unwrap_or(false)).unwrap_or(false) {
        return Ok("explain");
    }
    for k in KNOWN {
        if m.contains_key(*k) {
            return Ok(k);
        }
    }
    Err(RouterError::bad(format!("unknown request: keys {:?}", m.keys().collect::<Vec<_>>())))
}

/// Shards addressed by an `_id` (or key) equality / `$in` in a request.
fn target_shards(st: &RouterState, m: &serde_json::Map<String, J>, op: &str) -> RResult<Option<BTreeSet<usize>>> {
    let n = st.shards.len();
    let one = |v: &J| -> RResult<usize> { Ok(shard_for(&json::from_json(v)?, n)) };
    match op {
        "get" | "put" | "del" => {
            let k = m.get("key").ok_or_else(|| RouterError::bad(format!("{op} needs 'key'")))?;
            return Ok(Some(BTreeSet::from([one(k)?])));
        }
        "replace" => {
            let k = m.get("id").ok_or_else(|| RouterError::bad("replace needs 'id'"))?;
            return Ok(Some(BTreeSet::from([one(k)?])));
        }
        "history" | "diff" => {
            let k = m.get("id").ok_or_else(|| RouterError::bad(format!("{op} needs 'id'")))?;
            return Ok(Some(BTreeSet::from([one(k)?])));
        }
        _ => {}
    }
    let Some(filter) = m.get("filter").and_then(|f| f.as_object()) else { return Ok(None) };
    let mut conj: Vec<&serde_json::Map<String, J>> = vec![filter];
    if let Some(J::Array(parts)) = filter.get("$and") {
        for p in parts {
            if let Some(pm) = p.as_object() {
                conj.push(pm);
            }
        }
    }
    for f in conj {
        if let Some(idv) = f.get("_id") {
            match idv {
                J::Object(o) if o.keys().all(|k| k.starts_with('$')) => {
                    if let Some(eq) = o.get("$eq") {
                        return Ok(Some(BTreeSet::from([one(eq)?])));
                    }
                    if let Some(J::Array(ins)) = o.get("$in") {
                        let mut set = BTreeSet::new();
                        for v in ins {
                            set.insert(one(v)?);
                        }
                        return Ok(Some(set));
                    }
                }
                J::Object(_) | J::Array(_) => {}
                scalar => return Ok(Some(BTreeSet::from([one(scalar)?]))),
            }
        }
    }
    Ok(None)
}

fn sum_field(results: &[J], field: &str) -> i64 {
    results.iter().map(|r| r.get(field).and_then(|v| v.as_i64()).unwrap_or(0)).sum()
}

fn docs_of(r: &J) -> Vec<J> {
    r.get("docs").and_then(|d| d.as_array()).cloned().unwrap_or_default()
}

fn to_docs(vals: Vec<J>) -> RResult<Vec<Document>> {
    vals.into_iter().map(|d| json::from_json(&d)?.as_map().cloned().ok_or_else(|| RouterError::bad("shard returned a non-document"))).collect()
}

fn from_docs(docs: Vec<Document>) -> J {
    J::Array(docs.into_iter().map(|d| json::to_json(&Value::Map(d))).collect())
}

pub fn route(st: &RouterState, req: &J) -> RResult<J> {
    let m = req.as_object().ok_or_else(|| RouterError::bad("request must be a JSON object"))?;
    let op = op_of(m)?;
    if UNSUPPORTED.contains(&op) {
        return Err(RouterError::unsupported(format!("'{op}' is not available through the router in this version; address a shard directly")));
    }
    if ADMIN_FANOUT.contains(&op) {
        let mut results = scatter(st, req)?;
        return Ok(results.remove(0));
    }
    match op {
        "ping" => Ok(j!({"ok": true, "version": VERSION, "router": true, "shards": st.shards.len()})),
        "stats" => Ok(j!({"router": true, "shards": scatter(st, req)?})),
        "explain" => Ok(j!({"router": true, "shards": scatter(st, req)?})),
        "listCollections" => {
            let mut seen: BTreeMap<String, J> = BTreeMap::new();
            for r in scatter(st, req)? {
                for c in r.get("collections").and_then(|c| c.as_array()).cloned().unwrap_or_default() {
                    if let Some(name) = c.get("name").and_then(|n| n.as_str()) {
                        seen.entry(name.to_string()).or_insert(c);
                    }
                }
            }
            Ok(j!({"collections": seen.into_values().collect::<Vec<_>>()}))
        }
        "listIndexes" => {
            let mut results = scatter(st, req)?;
            Ok(results.remove(0))
        }
        "transaction" => {
            let ops = m.get("transaction").and_then(|t| t.as_array()).ok_or_else(|| RouterError::bad("'transaction' must be an array"))?;
            let mut target: Option<usize> = None;
            for o in ops {
                let om = o.as_object().ok_or_else(|| RouterError::bad("transaction items must be objects"))?;
                let oop = op_of(om)?;
                let ts = if oop == "insert" {
                    insert_shards(st, om)?
                } else {
                    target_shards(st, om, oop)?.ok_or_else(|| RouterError::unsupported("transactions through the router must address documents by _id"))?
                };
                if ts.len() != 1 {
                    return Err(RouterError::unsupported("a transaction must touch a single shard; split it or address a shard directly"));
                }
                let s = *ts.iter().next().unwrap();
                if target.map(|t| t != s).unwrap_or(false) {
                    return Err(RouterError::unsupported("cross-shard transactions are not supported in this version"));
                }
                target = Some(s);
            }
            call_shard(st, target.unwrap_or(0), req)
        }
        "insert" => route_insert(st, m, req),
        "aggregate" => route_aggregate(st, m),
        "scan" => {
            // ordered merge across shards
            let limit = m.get("limit").and_then(|l| l.as_u64()).unwrap_or(100) as usize;
            let reverse = m.get("reverse").and_then(|r| r.as_bool()).unwrap_or(false);
            let mut items: Vec<J> =
                scatter(st, req)?.into_iter().flat_map(|r| r.get("items").and_then(|i| i.as_array()).cloned().unwrap_or_default()).collect();
            let mut keyed: Vec<(Value, J)> =
                items.drain(..).map(|it| (it.get("key").map(|k| json::from_json(k).unwrap_or(Value::Null)).unwrap_or(Value::Null), it)).collect();
            keyed.sort_by(|a, b| if reverse { b.0.cmp(&a.0) } else { a.0.cmp(&b.0) });
            Ok(j!({"items": keyed.into_iter().map(|(_, it)| it).take(limit).collect::<Vec<_>>()}))
        }
        _ if TXN_OPS.contains(&op) || op == "history" || op == "diff" => {
            let targets = target_shards(st, m, op)?;
            match targets {
                Some(set) if set.len() == 1 => call_shard(st, *set.iter().next().unwrap(), req),
                Some(set) => merge_results(st, op, m, set.into_iter().collect(), req),
                None => {
                    if matches!(op, "update" | "updateOne") && m.get("upsert").and_then(|u| u.as_bool()).unwrap_or(false) {
                        return Err(RouterError::unsupported("upsert through the router needs an _id in the filter so the document has a home shard"));
                    }
                    merge_results(st, op, m, (0..st.shards.len()).collect(), req)
                }
            }
        }
        other => Err(RouterError::unsupported(format!("'{other}' is not available through the router"))),
    }
}

fn insert_shards(st: &RouterState, m: &serde_json::Map<String, J>) -> RResult<BTreeSet<usize>> {
    let docs = insert_docs(m)?;
    let mut set = BTreeSet::new();
    for d in docs {
        if let Some(id) = d.get("_id") {
            set.insert(shard_for(&json::from_json(id)?, st.shards.len()));
        } else {
            return Err(RouterError::unsupported("documents in a routed transaction must carry an _id"));
        }
    }
    Ok(set)
}

fn insert_docs(m: &serde_json::Map<String, J>) -> RResult<Vec<J>> {
    Ok(match (m.get("docs"), m.get("doc")) {
        (Some(J::Array(a)), _) => a.clone(),
        (_, Some(d @ J::Object(_))) => vec![d.clone()],
        (Some(d @ J::Object(_)), _) => vec![d.clone()],
        _ => return Err(RouterError::bad("insert needs 'docs' (array) or 'doc'")),
    })
}

fn route_insert(st: &RouterState, m: &serde_json::Map<String, J>, req: &J) -> RResult<J> {
    let coll = m.get("insert").and_then(|c| c.as_str()).ok_or_else(|| RouterError::bad("'insert' must be a collection name"))?;
    let mut docs = insert_docs(m)?;
    let n = st.shards.len();
    let mut per_shard: Vec<Vec<(usize, J)>> = vec![Vec::new(); n];
    for (i, d) in docs.iter_mut().enumerate() {
        let obj = d.as_object_mut().ok_or_else(|| RouterError::bad("docs must be documents"))?;
        if !obj.contains_key("_id") {
            obj.insert("_id".into(), J::String(uuid::Uuid::now_v7().to_string()));
        }
        let shard = shard_for(&json::from_json(&obj["_id"])?, n);
        per_shard[shard].push((i, d.clone()));
    }
    let mut ids: Vec<J> = vec![J::Null; docs.len()];
    let mut inserted = 0i64;
    for (shard, batch) in per_shard.into_iter().enumerate() {
        if batch.is_empty() {
            continue;
        }
        let mut sub = serde_json::Map::new();
        sub.insert("insert".into(), J::String(coll.to_string()));
        sub.insert("docs".into(), J::Array(batch.iter().map(|(_, d)| d.clone()).collect()));
        for k in ["isolation"] {
            if let Some(v) = req.get(k) {
                sub.insert(k.into(), v.clone());
            }
        }
        let r = call_shard(st, shard, &J::Object(sub))?;
        inserted += r.get("inserted").and_then(|v| v.as_i64()).unwrap_or(0);
        let rids = r.get("ids").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        for ((orig, _), id) in batch.iter().zip(rids) {
            ids[*orig] = id;
        }
    }
    Ok(j!({"inserted": inserted, "ids": ids}))
}

fn merge_results(st: &RouterState, op: &str, m: &serde_json::Map<String, J>, shards: Vec<usize>, req: &J) -> RResult<J> {
    match op {
        "find" => {
            let skip = m.get("skip").and_then(|s| s.as_u64()).unwrap_or(0) as usize;
            let limit = m.get("limit").and_then(|l| l.as_u64()).map(|l| l as usize);
            let mut sub = m.clone();
            sub.remove("skip");
            if let Some(l) = limit {
                sub.insert("limit".into(), J::from((l + skip) as u64));
            }
            let sub = J::Object(sub);
            let mut all: Vec<J> = Vec::new();
            for s in shards {
                all.extend(docs_of(&call_shard(st, s, &sub)?));
            }
            let mut docs = to_docs(all)?;
            if let Some(sort) = m.get("sort").and_then(|s| s.as_object()) {
                let sort_doc: Document = json::from_json(&J::Object(sort.clone()))?.as_map().cloned().unwrap_or_default();
                mmdb_core::engine::sort_docs(&mut docs, &sort_doc)?;
            }
            let docs: Vec<Document> = docs.into_iter().skip(skip).take(limit.unwrap_or(usize::MAX)).collect();
            Ok(j!({"docs": from_docs(docs)}))
        }
        "findOne" => {
            for s in shards {
                let r = call_shard(st, s, req)?;
                if r.get("doc").map(|d| !d.is_null()).unwrap_or(false) {
                    return Ok(r);
                }
            }
            Ok(j!({"doc": null}))
        }
        "count" => Ok(j!({"count": sum_field(&shards.into_iter().map(|s| call_shard(st, s, req)).collect::<RResult<Vec<_>>>()?, "count")})),
        "update" | "updateOne" | "delete" | "deleteOne" => {
            let single = op == "updateOne" || op == "deleteOne";
            let mut results = Vec::new();
            for s in shards {
                let r = call_shard(st, s, req)?;
                let hit = r.get("matched").and_then(|v| v.as_i64()).unwrap_or(0) > 0 || r.get("deleted").and_then(|v| v.as_i64()).unwrap_or(0) > 0;
                results.push(r);
                if single && hit {
                    break;
                }
            }
            if op.starts_with("delete") {
                return Ok(j!({"deleted": sum_field(&results, "deleted")}));
            }
            let docs: Vec<J> = results.iter().flat_map(docs_of).collect();
            let mut out = j!({"matched": sum_field(&results, "matched"), "modified": sum_field(&results, "modified")});
            if !docs.is_empty() {
                out["docs"] = J::Array(docs);
            }
            Ok(out)
        }
        "get" | "put" | "del" | "replace" | "history" | "diff" => call_shard(st, shards[0], req),
        other => Err(RouterError::unsupported(format!("'{other}' cannot be merged across shards"))),
    }
}

fn route_aggregate(st: &RouterState, m: &serde_json::Map<String, J>) -> RResult<J> {
    let coll = m.get("aggregate").cloned().unwrap_or(J::Null);
    let stages = m.get("pipeline").and_then(|p| p.as_array()).cloned().ok_or_else(|| RouterError::bad("aggregate needs 'pipeline'"))?;
    // Leading $match stages run on the shards as one find.
    let mut matches: Vec<J> = Vec::new();
    let mut rest: Vec<J> = Vec::new();
    let mut leading = true;
    for s in &stages {
        let is_match = s.as_object().map(|o| o.len() == 1 && o.contains_key("$match")).unwrap_or(false);
        if leading && is_match {
            matches.push(s["$match"].clone());
        } else {
            leading = false;
            rest.push(s.clone());
        }
    }
    let docs: Vec<Document> = if coll.is_null() {
        Vec::new()
    } else {
        let filter = match matches.len() {
            0 => j!({}),
            1 => matches.remove(0),
            _ => j!({"$and": matches}),
        };
        let find = j!({"find": coll, "filter": filter});
        let targets =
            target_shards(st, find.as_object().unwrap(), "find")?.map(|s| s.into_iter().collect::<Vec<_>>()).unwrap_or_else(|| (0..st.shards.len()).collect());
        let mut all: Vec<J> = Vec::new();
        for s in targets {
            all.extend(docs_of(&call_shard(st, s, &find)?));
        }
        to_docs(all)?
    };
    for s in &rest {
        if let Some(name) = s.as_object().and_then(|o| o.keys().next()) {
            if matches!(name.as_str(), "$lookup" | "$graphLookup" | "$traverse" | "$search" | "$knn" | "$vectorSearch" | "$geoNear" | "$out" | "$merge" | "$fn")
            {
                return Err(RouterError::unsupported(format!("{name} is not available through the router in this version; run it on a shard")));
            }
        }
    }
    let rest_v: Vec<Value> = rest.iter().map(json::from_json).collect::<Result<_, _>>()?;
    let mut vars = Vars::new();
    if let Some(J::Object(lets)) = m.get("let") {
        for (k, v) in lets {
            vars.insert(k.clone(), json::from_json(v)?);
        }
    }
    let mut txn = st.engine.begin();
    let out = pipeline::run(&st.engine, &mut txn, Source::Docs(docs), &rest_v, &vars)?;
    Ok(j!({"docs": from_docs(out)}))
}

// ------------------------------------------------------------------- HTTP

type AppState = Arc<RouterState>;

fn check_auth(st: &RouterState, headers: &HeaderMap) -> RResult<()> {
    if let Some(t) = &st.token {
        let ok =
            headers.get("authorization").and_then(|h| h.to_str().ok()).map(|h| h.strip_prefix("Bearer ").map(|x| x == t).unwrap_or(false)).unwrap_or(false);
        if !ok {
            return Err(RouterError::new(401, "unauthorized", "missing or invalid bearer token"));
        }
    }
    Ok(())
}

async fn db(State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(e) = check_auth(&st, &headers) {
        return e.into_response();
    }
    let req: J = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return RouterError::bad(format!("invalid JSON body: {e}")).into_response(),
    };
    let st2 = st.clone();
    match tokio::task::spawn_blocking(move || route(&st2, &req)).await {
        Ok(Ok(v)) => axum::Json(v).into_response(),
        Ok(Err(e)) => e.into_response(),
        Err(e) => RouterError::new(500, "internal", e.to_string()).into_response(),
    }
}

async fn healthz(State(st): State<AppState>) -> axum::Json<J> {
    axum::Json(j!({"ok": true, "version": VERSION, "router": true, "shards": st.shards.len()}))
}

async fn topology(State(st): State<AppState>) -> axum::Json<J> {
    let st2 = st.clone();
    let health = tokio::task::spawn_blocking(move || {
        st2.shards
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let (status, _, _) = forward_raw(&st2, i, &Method::GET, "/healthz", &[], None);
                let stats = if status == 200 {
                    let (sc, body, _) = forward_raw(&st2, i, &Method::POST, "/v1/db", br#"{"stats":true}"#, Some("application/json"));
                    if sc == 200 {
                        serde_json::from_slice::<J>(&body).ok()
                    } else {
                        None
                    }
                } else {
                    None
                };
                j!({"index": i, "url": s, "healthy": status == 200, "stats": stats})
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    axum::Json(j!({"shards": health, "placement": "fnv1a64(memcomparable(_id)) mod shards"}))
}

/// REST routes: the document, key or collection in the path decides the shard.
async fn rest(
    State(st): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(params): Path<HashMap<String, String>>,
    Query(q): Query<HashMap<String, String>>,
    uri: axum::http::Uri,
    body: Bytes,
) -> Response {
    if let Err(e) = check_auth(&st, &headers) {
        return e.into_response();
    }
    let id_param = params.get("id").or_else(|| params.get("key")).cloned();
    let path_and_query = uri.path_and_query().map(|p| p.to_string()).unwrap_or_else(|| uri.path().to_string());
    let content_type = headers.get("content-type").and_then(|h| h.to_str().ok()).map(|s| s.to_string());
    let st2 = st.clone();
    let coll = params.get("coll").cloned();
    let out = tokio::task::spawn_blocking(move || -> RResult<(u16, Vec<u8>, Option<String>)> {
        if let Some(id) = id_param {
            // the id in the path is text unless it parses as a JSON scalar
            let idv: Value = match serde_json::from_str::<J>(&id) {
                Ok(v) if v.is_number() || v.is_boolean() => json::from_json(&v)?,
                _ => Value::Text(id.clone()),
            };
            let shard = shard_for(&idv, st2.shards.len());
            return Ok(forward_raw(&st2, shard, &method, &path_and_query, &body, content_type.as_deref()));
        }
        // collection-level routes: translate to request documents
        let coll = coll.ok_or_else(|| RouterError::bad("unsupported route"))?;
        let req = match method {
            Method::POST => {
                let b: J = serde_json::from_slice(&body).map_err(|e| RouterError::bad(format!("invalid JSON body: {e}")))?;
                if b.is_array() {
                    j!({"insert": coll, "docs": b})
                } else {
                    j!({"insert": coll, "doc": b})
                }
            }
            Method::GET => {
                let mut r = j!({"find": coll});
                for (k, key) in [("filter", "filter"), ("sort", "sort"), ("project", "project")] {
                    if let Some(v) = q.get(k) {
                        r[key] = serde_json::from_str(v).map_err(|e| RouterError::bad(format!("bad {k}: {e}")))?;
                    }
                }
                for k in ["limit", "skip"] {
                    if let Some(v) = q.get(k).and_then(|v| v.parse::<u64>().ok()) {
                        r[k] = J::from(v);
                    }
                }
                r
            }
            _ => return Err(RouterError::bad("unsupported method for this route")),
        };
        let v = route(&st2, &req)?;
        Ok((200, v.to_string().into_bytes(), Some("application/json".into())))
    })
    .await;
    match out {
        Ok(Ok((status, bytes, ct))) => {
            let mut resp = Response::new(axum::body::Body::from(bytes));
            *resp.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            if let Some(ct) = ct {
                if let Ok(hv) = ct.parse() {
                    resp.headers_mut().insert("content-type", hv);
                }
            }
            resp
        }
        Ok(Err(e)) => e.into_response(),
        Err(e) => RouterError::new(500, "internal", e.to_string()).into_response(),
    }
}

async fn collections(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(e) = check_auth(&st, &headers) {
        return e.into_response();
    }
    let st2 = st.clone();
    match tokio::task::spawn_blocking(move || route(&st2, &j!({"listCollections": true}))).await {
        Ok(Ok(v)) => axum::Json(v).into_response(),
        Ok(Err(e)) => e.into_response(),
        Err(e) => RouterError::new(500, "internal", e.to_string()).into_response(),
    }
}

async fn unsupported() -> Response {
    RouterError::unsupported("this route is not available through the router in this version; address a shard directly").into_response()
}

/// Browser clients (the console's "inspect a router") need the same CORS
/// headers the server sends.
async fn cors(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let mut resp = if req.method() == Method::OPTIONS { (StatusCode::NO_CONTENT, "").into_response() } else { next.run(req).await };
    let h = resp.headers_mut();
    h.insert("access-control-allow-origin", axum::http::HeaderValue::from_static("*"));
    h.insert("access-control-allow-methods", axum::http::HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"));
    h.insert("access-control-allow-headers", axum::http::HeaderValue::from_static("authorization, content-type"));
    h.insert("access-control-max-age", axum::http::HeaderValue::from_static("86400"));
    resp
}

pub fn router(state: Arc<RouterState>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/router/topology", get(topology))
        .route("/v1/db", post(db))
        .route("/v1/collections", get(collections))
        .route("/v1/collections/:coll/docs", any(rest))
        .route("/v1/collections/:coll/docs/:id", any(rest))
        .route("/v1/kv/:coll/:key", any(rest))
        .route("/v1/blobs", any(unsupported))
        .route("/v1/blobs/:hash", any(unsupported))
        .route("/v1/changes", any(unsupported))
        .route("/v1/live/:name", any(unsupported))
        .route("/v1/sync/clock", any(unsupported))
        .route("/v1/sync/pull", any(unsupported))
        .route("/v1/sync/push", any(unsupported))
        .layer(axum::middleware::from_fn(cors))
        .with_state(state)
}

pub async fn serve_router(cfg: RouterConfig) -> anyhow::Result<()> {
    let state = Arc::new(RouterState::new(cfg.shards, cfg.token)?);
    let app = router(state.clone());
    let listener = tokio::net::TcpListener::bind(cfg.listen).await?;
    eprintln!("mmdb router {VERSION} listening on http://{} over {} shard(s)", cfg.listen, state.shards.len());
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn placement_is_stable_and_spread() {
        let n = 3;
        let a = shard_for(&Value::Text("u1".into()), n);
        assert_eq!(a, shard_for(&Value::Text("u1".into()), n));
        let mut counts = [0usize; 3];
        for i in 0..3000 {
            counts[shard_for(&Value::Int(i), n)] += 1;
        }
        assert!(counts.iter().all(|c| *c > 700), "{counts:?}");
    }
}
