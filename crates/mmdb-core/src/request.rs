//! Request-document dispatcher: the one entry point every protocol uses.
//! A request is a document; the first recognised key names the operation.

use mmdb_types::{hlc, json, time, Document, Value};

use crate::catalog::{CollectionMeta, KeyMode, TtlSpec};
use crate::crdt::{clock_from_value, clock_to_value};
use crate::engine::{CollectionSpec, Engine, FindOpts, IndexSpec, UpdateOpts};
use crate::error::{EngineError, Result};
use crate::expr::Vars;
use crate::pipeline;
use crate::sync;
use crate::txn::{Isolation, Txn};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Operations that run inside a transaction (data plane).
const TXN_OPS: &[&str] =
    &["insert", "find", "findOne", "update", "updateOne", "replace", "delete", "deleteOne", "count", "aggregate", "get", "put", "del", "scan"];

// ------------------------------------------------------------------ helpers

fn req_map(req: &Value) -> Result<&Document> {
    req.as_map().ok_or_else(|| EngineError::bad("request must be a document"))
}

fn str_of<'a>(m: &'a Document, k: &str) -> Result<&'a str> {
    m.get(k).and_then(|v| v.as_str()).ok_or_else(|| EngineError::bad(format!("'{k}' must be a string")))
}

fn opt_str<'a>(m: &'a Document, k: &str) -> Option<&'a str> {
    m.get(k).and_then(|v| v.as_str())
}

fn doc_of(m: &Document, k: &str) -> Result<Document> {
    match m.get(k) {
        None | Some(Value::Null) => Ok(Document::new()),
        Some(Value::Map(d)) => Ok(d.clone()),
        Some(_) => Err(EngineError::bad(format!("'{k}' must be a document"))),
    }
}

fn opt_doc(m: &Document, k: &str) -> Result<Option<Document>> {
    match m.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Map(d)) => Ok(Some(d.clone())),
        Some(_) => Err(EngineError::bad(format!("'{k}' must be a document"))),
    }
}

fn usize_of(m: &Document, k: &str) -> Result<Option<usize>> {
    match m.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_i64().filter(|n| *n >= 0).map(|n| Some(n as usize)).ok_or_else(|| EngineError::bad(format!("'{k}' must be a non-negative integer"))),
    }
}

fn bool_of(m: &Document, k: &str, default: bool) -> bool {
    m.get(k).map(|v| v.truthy()).unwrap_or(default)
}

fn serde_to_value<T: serde::Serialize>(t: &T) -> Result<Value> {
    let j = serde_json::to_value(t)?;
    Ok(json::from_json(&j)?)
}

fn collection_value(c: &CollectionMeta) -> Result<Value> {
    let mut v = serde_to_value(c)?;
    if let Some(m) = v.as_map_mut() {
        m.insert("history".into(), Value::Text(time::format_duration(c.history_ns)));
        m.insert("database".into(), Value::Text(c.database().to_string()));
        m.insert("collection".into(), Value::Text(c.short_name().to_string()));
    }
    Ok(v)
}

// ------------------------------------------------------- database qualification

/// Ops whose own value is a collection name.
const COLLECTION_OPS: &[&str] = &[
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
    "createIndex",
    "dropIndex",
    "listIndexes",
    "shapes",
    "history",
    "diff",
];

fn qualify_name(db: &str, name: &str) -> String {
    if name.contains('.') {
        name.to_string()
    } else {
        format!("{db}.{name}")
    }
}

fn qualify_stages(db: &str, stages: &mut [Value]) {
    for st in stages.iter_mut() {
        let Some(m) = st.as_map_mut() else { continue };
        for (stage, arg) in m.iter_mut() {
            match (stage.as_str(), arg) {
                ("$lookup" | "$graphLookup", Value::Map(a)) => {
                    if let Some(Value::Text(from)) = a.get("from").cloned() {
                        a.insert("from".into(), Value::Text(qualify_name(db, &from)));
                    }
                    if let Some(Value::Array(sub)) = a.get_mut("pipeline") {
                        qualify_stages(db, sub);
                    }
                }
                ("$out", Value::Text(t)) => *t = qualify_name(db, t),
                ("$out", Value::Map(a)) | ("$merge", Value::Map(a)) => {
                    for key in ["into", "coll", "collection"] {
                        if let Some(Value::Text(t)) = a.get(key).cloned() {
                            a.insert(key.into(), Value::Text(qualify_name(db, &t)));
                        }
                    }
                }
                ("$merge", Value::Text(t)) => *t = qualify_name(db, t),
                ("$facet", Value::Map(a)) => {
                    for sub in a.values_mut() {
                        if let Value::Array(sub) = sub {
                            qualify_stages(db, sub);
                        }
                    }
                }
                ("$traverse", Value::Map(a)) => {
                    if let Some(Value::Text(c)) = a.get("collection").cloned() {
                        a.insert("collection".into(), Value::Text(qualify_name(db, &c)));
                    }
                }
                _ => {}
            }
        }
    }
}

/// Rewrite every unqualified collection name in a request with its
/// database (`db` field, or `inherited` from an enclosing transaction,
/// or `default`). Qualified names (`shop.orders`) are left alone.
pub fn qualify_request(req: &Value, inherited: Option<&str>) -> Result<Value> {
    let m = req_map(req)?;
    let db: String = match m.get("db") {
        Some(Value::Text(d)) => d.clone(),
        Some(Value::Null) | None => inherited.unwrap_or(crate::catalog::DEFAULT_DB).to_string(),
        Some(other) => return Err(EngineError::bad(format!("'db' must be a string, found {}", other.type_tag().name()))),
    };
    let mut out = m.clone();
    out.insert("db".into(), Value::Text(db.clone()));
    for op in COLLECTION_OPS {
        if let Some(Value::Text(name)) = out.get(*op).cloned() {
            out.insert((*op).to_string(), Value::Text(qualify_name(&db, &name)));
        }
    }
    if let Some(Value::Text(name)) = out.get("collection").cloned() {
        out.insert("collection".into(), Value::Text(qualify_name(&db, &name)));
    }
    if let Some(Value::Array(stages)) = out.get_mut("pipeline") {
        qualify_stages(&db, stages);
    }
    if let Some(Value::Array(colls)) = out.get("collections").cloned() {
        out.insert(
            "collections".into(),
            Value::Array(
                colls
                    .into_iter()
                    .map(|c| match c {
                        Value::Text(t) => Value::Text(qualify_name(&db, &t)),
                        other => other,
                    })
                    .collect(),
            ),
        );
    }
    if let Some(Value::Map(inner)) = out.get("request").cloned() {
        out.insert("request".into(), qualify_request(&Value::Map(inner), Some(&db))?);
    }
    if let Some(Value::Array(items)) = out.get("transaction").cloned() {
        out.insert("transaction".into(), Value::Array(items.iter().map(|r| qualify_request(r, Some(&db))).collect::<Result<_>>()?));
    }
    Ok(Value::Map(out))
}

fn result(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Document::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Map(m)
}

fn docs_value(docs: Vec<Document>) -> Value {
    Value::Array(docs.into_iter().map(Value::Map).collect())
}

fn parse_isolation(m: &Document) -> Result<Isolation> {
    Ok(match opt_str(m, "isolation") {
        None | Some("snapshot") | Some("si") => Isolation::Snapshot,
        Some("serializable") => Isolation::Serializable,
        Some(other) => return Err(EngineError::bad(format!("unknown isolation '{other}'"))),
    })
}

/// A point in time given as RFC 3339 text, `{$date}`, `"now"`, or a raw HLC
/// timestamp integer. Returns nanoseconds since the epoch.
fn instant_nanos(v: &Value) -> Result<i64> {
    Ok(match v {
        Value::Text(s) if s == "now" => time::now_nanos(),
        Value::Text(s) => time::parse_rfc3339(s)?,
        Value::Timestamp(ns) => *ns,
        Value::Int(ts) => hlc::to_nanos(*ts as u64),
        other => return Err(EngineError::bad(format!("expected a time, found {}", other.type_tag().name()))),
    })
}

/// Resume point for change streams / history bounds: raw HLC ts or an instant.
fn since_ts(v: &Value) -> Result<u64> {
    Ok(match v {
        Value::Int(ts) => *ts as u64,
        other => hlc::from_nanos(instant_nanos(other)?),
    })
}

fn as_of_nanos(m: &Document) -> Result<Option<i64>> {
    match m.get("asOf") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(instant_nanos(v)?)),
    }
}

fn op_name(m: &Document) -> Result<&str> {
    // `explain: true` with a data op is handled specially
    if m.get("explain").map(|v| v.truthy()).unwrap_or(false) && (m.contains_key("find") || m.contains_key("aggregate") || m.contains_key("count")) {
        return Ok("explain");
    }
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
        "listDatabases",
        "createDatabase",
        "dropDatabase",
        "createIndex",
        "dropIndex",
        "listIndexes",
        "shapes",
        "timeseries",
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
        "runEmbeddings",
        "ask",
        "embed",
        "remember",
        "recall",
        "forget",
    ];
    for k in KNOWN {
        if m.contains_key(*k) {
            return Ok(k);
        }
    }
    let keys: Vec<&str> = m.keys().map(|k| k.as_str()).filter(|k| !matches!(*k, "asOf" | "isolation" | "explain")).collect();
    Err(EngineError::bad(format!("unknown request: keys {keys:?}")))
}

fn kv_key(m: &Document) -> Result<Value> {
    match m.get("key") {
        Some(Value::Null) | None => Err(EngineError::bad("'key' is required")),
        Some(v) => Ok(v.clone()),
    }
}

/// Ensure a key-value collection exists (bytes key mode, per-item `_expires` TTL).
fn ensure_kv_collection(engine: &Engine, name: &str) -> Result<CollectionMeta> {
    match engine.resolve_collection(name) {
        Ok(c) => Ok(c),
        Err(EngineError::NoCollection(_)) => {
            match engine.create_collection(CollectionSpec {
                name: name.to_string(),
                key: KeyMode::Bytes,
                validation: None,
                history_ns: None,
                ttl: Some(TtlSpec { path: "_expires".into(), after_ns: 0 }),
                mergeable: false,
                timeseries: None,
                embed: None,
            }) {
                Ok(c) => Ok(c),
                Err(EngineError::CollectionExists(_)) => engine.resolve_collection(name),
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}

// ------------------------------------------------------------------ public

/// `{error: {code, message, status}}`
pub fn error_value(e: &EngineError) -> Value {
    let mut inner = Document::new();
    inner.insert("code".into(), Value::Text(e.code().to_string()));
    inner.insert("message".into(), Value::Text(e.to_string()));
    inner.insert("status".into(), Value::Int(e.status() as i64));
    match e {
        EngineError::Duplicate { index, value } => {
            inner.insert("index".into(), Value::Text(index.clone()));
            inner.insert("value".into(), Value::Text(value.clone()));
        }
        EngineError::NoCollection(n) | EngineError::CollectionExists(n) | EngineError::NoIndex(n) => {
            inner.insert("name".into(), Value::Text(n.clone()));
        }
        _ => {}
    }
    let mut m = Document::new();
    m.insert("error".into(), Value::Map(inner));
    Value::Map(m)
}

/// Execute a request, managing its transaction.
pub fn execute(engine: &Engine, req: &Value) -> Result<Value> {
    let req = &qualify_request(req, None)?;
    let m = req_map(req)?;
    let op = op_name(m)?;
    if op == "transaction" {
        return execute_transaction(engine, m);
    }
    if TXN_OPS.contains(&op) || op == "explain" {
        let isolation = parse_isolation(m)?;
        let as_of = as_of_nanos(m)?;
        let mut attempts = 0;
        loop {
            attempts += 1;
            let mut txn = match as_of {
                Some(_) => engine.begin_with(isolation, as_of)?,
                None if isolation == Isolation::Serializable => engine.begin_with(isolation, None)?,
                None => engine.begin(),
            };
            let out = execute_in(engine, &mut txn, req)?;
            if as_of.is_some() || txn.is_read_only() {
                return Ok(out);
            }
            match engine.commit(txn) {
                Ok(_) => return Ok(out),
                Err(EngineError::Conflict(_)) if attempts < 3 => continue,
                Err(e) => return Err(e),
            }
        }
    }
    execute_admin(engine, m, op)
}

/// Execute a data-plane request inside an existing transaction.
pub fn execute_in(engine: &Engine, txn: &mut Txn, req: &Value) -> Result<Value> {
    let req = &qualify_request(req, None)?;
    let m = req_map(req)?;
    let op = op_name(m)?;
    match op {
        "insert" => {
            let coll = engine.ensure_collection(str_of(m, "insert")?)?;
            let docs: Vec<Document> = match (m.get("docs"), m.get("doc")) {
                (Some(Value::Array(a)), _) => {
                    a.iter().map(|d| d.as_map().cloned().ok_or_else(|| EngineError::bad("docs must be documents"))).collect::<Result<_>>()?
                }
                (_, Some(Value::Map(d))) => vec![d.clone()],
                (Some(Value::Map(d)), _) => vec![d.clone()],
                _ => return Err(EngineError::bad("insert needs 'docs' (array) or 'doc'")),
            };
            let mut ids = Vec::with_capacity(docs.len());
            for d in docs {
                ids.push(engine.insert_doc(txn, &coll, d)?);
            }
            Ok(result(vec![("inserted", Value::Int(ids.len() as i64)), ("ids", Value::Array(ids))]))
        }
        "find" | "findOne" => {
            // Reading a collection that does not exist yet yields no documents,
            // the same as reading an empty one.
            let coll = match engine.resolve_collection(str_of(m, op)?) {
                Ok(c) => c,
                Err(EngineError::NoCollection(_)) => {
                    return Ok(if op == "find" { result(vec![("docs", Value::Array(Vec::new()))]) } else { result(vec![("doc", Value::Null)]) });
                }
                Err(e) => return Err(e),
            };
            let filter = doc_of(m, "filter")?;
            let mut opts = FindOpts {
                projection: opt_doc(m, "project")?.or(opt_doc(m, "projection")?),
                sort: opt_doc(m, "sort")?,
                limit: usize_of(m, "limit")?,
                skip: usize_of(m, "skip")?.unwrap_or(0),
            };
            if op == "findOne" {
                opts.limit = Some(1);
            }
            let docs = engine.find_docs(txn, &coll, &filter, &opts)?;
            if op == "findOne" {
                Ok(result(vec![("doc", docs.into_iter().next().map(Value::Map).unwrap_or(Value::Null))]))
            } else {
                Ok(result(vec![("docs", docs_value(docs))]))
            }
        }
        "update" | "updateOne" => {
            // {"update": coll, "filter": {...}, "patch": {operators}} ("u" is an alias)
            let coll = engine.ensure_collection(str_of(m, op)?)?;
            let filter = doc_of(m, "filter")?;
            let update = ["patch", "u", "ops"].iter().find_map(|k| opt_doc(m, k).ok().flatten()).unwrap_or_default();
            if update.is_empty() {
                return Err(EngineError::bad("'patch' (update operators) is required"));
            }
            let opts = UpdateOpts {
                upsert: bool_of(m, "upsert", false),
                multi: if op == "updateOne" { false } else { bool_of(m, "multi", true) },
                return_docs: bool_of(m, "returnDocs", false),
            };
            let r = engine.update_docs(txn, &coll, &filter, &update, &opts)?;
            let mut pairs = vec![("matched", Value::Int(r.matched as i64)), ("modified", Value::Int(r.modified as i64))];
            if let Some(id) = r.upserted_id {
                pairs.push(("upsertedId", id));
            }
            if opts.return_docs {
                pairs.push(("docs", docs_value(r.docs)));
            }
            Ok(result(pairs))
        }
        "replace" => {
            let coll = engine.ensure_collection(str_of(m, "replace")?)?;
            let id = m.get("id").cloned().ok_or_else(|| EngineError::bad("'id' is required"))?;
            let doc = doc_of(m, "doc")?;
            engine.replace_doc(txn, &coll, &id, doc)?;
            Ok(result(vec![("ok", Value::Bool(true)), ("id", id)]))
        }
        "delete" | "deleteOne" => {
            let coll = match engine.resolve_collection(str_of(m, op)?) {
                Ok(c) => c,
                Err(EngineError::NoCollection(_)) => return Ok(result(vec![("deleted", Value::Int(0))])),
                Err(e) => return Err(e),
            };
            let filter = doc_of(m, "filter")?;
            let multi = if op == "deleteOne" { false } else { bool_of(m, "multi", true) };
            let n = engine.delete_docs(txn, &coll, &filter, multi)?;
            Ok(result(vec![("deleted", Value::Int(n as i64))]))
        }
        "count" => {
            let coll = match engine.resolve_collection(str_of(m, "count")?) {
                Ok(c) => c,
                Err(EngineError::NoCollection(_)) => return Ok(result(vec![("count", Value::Int(0))])),
                Err(e) => return Err(e),
            };
            let n = engine.count_docs(txn, &coll, &doc_of(m, "filter")?)?;
            Ok(result(vec![("count", Value::Int(n as i64))]))
        }
        "aggregate" => {
            let stages: Vec<Value> = m.get("pipeline").and_then(|p| p.as_array()).cloned().ok_or_else(|| EngineError::bad("'pipeline' must be an array"))?;
            let mut vars = Vars::new();
            if let Some(Value::Map(l)) = m.get("let") {
                for (k, v) in l {
                    vars.insert(k.clone(), v.clone());
                }
            }
            let docs = match m.get("aggregate") {
                Some(Value::Text(name)) => match engine.resolve_collection(name) {
                    Ok(coll) => pipeline::run(engine, txn, pipeline::Source::Collection(&coll), &stages, &vars)?,
                    Err(EngineError::NoCollection(_)) => pipeline::run(engine, txn, pipeline::Source::Docs(Vec::new()), &stages, &vars)?,
                    Err(e) => return Err(e),
                },
                Some(Value::Null) | Some(Value::Int(1)) | None => pipeline::run(engine, txn, pipeline::Source::Docs(Vec::new()), &stages, &vars)?,
                Some(_) => return Err(EngineError::bad("'aggregate' must be a collection name or null")),
            };
            Ok(result(vec![("docs", docs_value(docs))]))
        }
        "get" => {
            let coll = match engine.resolve_collection(str_of(m, "get")?) {
                Ok(c) => c,
                Err(EngineError::NoCollection(_)) => return Ok(result(vec![("key", kv_key(m)?), ("value", Value::Null)])),
                Err(e) => return Err(e),
            };
            let key = kv_key(m)?;
            let doc = engine.get_doc(txn, &coll, &key)?;
            let value = match doc {
                Some(mut d) => {
                    if let Some(Value::Timestamp(exp)) = d.get("_expires") {
                        if *exp <= time::now_nanos() {
                            return Ok(result(vec![("key", key), ("value", Value::Null)]));
                        }
                    }
                    d.remove("value").unwrap_or_else(|| {
                        d.remove("_id");
                        d.remove("_expires");
                        Value::Map(d)
                    })
                }
                None => Value::Null,
            };
            Ok(result(vec![("key", key), ("value", value)]))
        }
        "put" => {
            let coll = ensure_kv_collection(engine, str_of(m, "put")?)?;
            let key = kv_key(m)?;
            let value = m.get("value").cloned().unwrap_or(Value::Null);
            let mut d = Document::new();
            d.insert("_id".into(), key.clone());
            d.insert("value".into(), value);
            if let Some(ttl) = m.get("ttl") {
                let ns = match ttl {
                    Value::Text(s) => time::parse_duration(s)?,
                    Value::Duration(d) => *d,
                    Value::Int(secs) => secs * 1_000_000_000,
                    Value::Null => 0,
                    _ => return Err(EngineError::bad("'ttl' must be a duration")),
                };
                if ns > 0 {
                    d.insert("_expires".into(), Value::Timestamp(time::now_nanos() + ns));
                }
            }
            engine.replace_doc(txn, &coll, &key, d)?;
            Ok(result(vec![("ok", Value::Bool(true)), ("key", key)]))
        }
        "del" => {
            let coll = match engine.resolve_collection(str_of(m, "del")?) {
                Ok(c) => c,
                Err(EngineError::NoCollection(_)) => return Ok(result(vec![("deleted", Value::Int(0))])),
                Err(e) => return Err(e),
            };
            let key = kv_key(m)?;
            let n = engine.delete_doc(txn, &coll, &key)?;
            Ok(result(vec![("deleted", Value::Int(n as i64))]))
        }
        "scan" => {
            let coll = match engine.resolve_collection(str_of(m, "scan")?) {
                Ok(c) => c,
                Err(EngineError::NoCollection(_)) => return Ok(result(vec![("items", Value::Array(Vec::new()))])),
                Err(e) => return Err(e),
            };
            let from = m.get("from").filter(|v| !v.is_null());
            let to = m.get("to").filter(|v| !v.is_null());
            let limit = usize_of(m, "limit")?.unwrap_or(1000);
            let reverse = bool_of(m, "reverse", false);
            let items = engine.scan_docs(txn, &coll, from, to, limit, reverse)?;
            let now = time::now_nanos();
            let items: Vec<Value> = items
                .into_iter()
                .filter(|(_, d)| !matches!(d.get("_expires"), Some(Value::Timestamp(e)) if *e <= now))
                .map(|(k, mut d)| {
                    let value = d.remove("value").unwrap_or_else(|| {
                        d.remove("_id");
                        d.remove("_expires");
                        Value::Map(d)
                    });
                    result(vec![("key", k), ("value", value)])
                })
                .collect();
            Ok(result(vec![("items", Value::Array(items))]))
        }
        "explain" => execute_explain(engine, txn, m),
        other => Err(EngineError::bad(format!("'{other}' cannot run inside a transaction"))),
    }
}

fn execute_explain(engine: &Engine, txn: &mut Txn, m: &Document) -> Result<Value> {
    let mut pairs: Vec<(&str, Value)> = Vec::new();
    if let Some(Value::Text(name)) = m.get("find").or_else(|| m.get("count")) {
        pairs.push(("collection", Value::Text(name.clone())));
        match engine.resolve_collection(name) {
            Ok(coll) => {
                let filter = doc_of(m, "filter")?;
                pairs.push(("plan", engine.explain(txn, &coll, &filter)?));
            }
            Err(EngineError::NoCollection(_)) => pairs.push(("plan", Value::Text("collection does not exist: nothing to scan".into()))),
            Err(e) => return Err(e),
        }
    }
    if let Some(Value::Array(stages)) = m.get("pipeline") {
        if let Some(Value::Text(name)) = m.get("aggregate") {
            let coll = engine.resolve_collection(name)?;
            pairs.push(("collection", Value::Text(name.clone())));
            if let Some(Value::Map(first)) = stages.first() {
                if let Some(Value::Map(f)) = first.get("$match") {
                    pairs.push(("plan", engine.explain(txn, &coll, f)?));
                }
            }
        }
        pairs.push(("stages", pipeline::explain(stages)));
    }
    if pairs.is_empty() {
        return Err(EngineError::bad("explain needs 'find', 'count' or 'aggregate'"));
    }
    Ok(result(pairs))
}

fn execute_transaction(engine: &Engine, m: &Document) -> Result<Value> {
    let reqs = m.get("transaction").and_then(|t| t.as_array()).ok_or_else(|| EngineError::bad("'transaction' must be an array of requests"))?;
    let isolation = parse_isolation(m)?;
    let as_of = as_of_nanos(m)?;
    let mut attempts = 0;
    loop {
        attempts += 1;
        let mut txn = engine.begin_with(isolation, as_of)?;
        let mut results = Vec::with_capacity(reqs.len());
        for r in reqs {
            results.push(execute_in(engine, &mut txn, r)?);
        }
        if as_of.is_some() || txn.is_read_only() {
            return Ok(result(vec![("results", Value::Array(results)), ("ts", Value::Null)]));
        }
        match engine.commit(txn) {
            Ok(ts) => return Ok(result(vec![("results", Value::Array(results)), ("ts", Value::Int(ts as i64))])),
            Err(EngineError::Conflict(_)) if attempts < 3 => continue,
            Err(e) => return Err(e),
        }
    }
}

fn execute_admin(engine: &Engine, m: &Document, op: &str) -> Result<Value> {
    match op {
        "ping" => Ok(result(vec![("ok", Value::Bool(true)), ("version", Value::Text(VERSION.into())), ("actor", Value::Text(hex::encode(engine.actor())))])),
        "stats" => Ok(engine.stats()),
        "verify" => {
            let report = engine.verify()?;
            let ok = report.iter().all(|l| !l.contains("FAILED"));
            Ok(result(vec![("ok", Value::Bool(ok)), ("report", Value::Array(report.into_iter().map(Value::Text).collect()))]))
        }
        "maintenance" => engine.maintenance(),
        "createFunction" => {
            let name = str_of(m, "createFunction")?;
            let wasm = match m.get("wasm") {
                Some(Value::Bytes(b)) => b.clone(),
                Some(Value::Blob { hash, .. }) => engine.get_blob(hash)?,
                _ => return Err(EngineError::bad("'wasm' must be {$bytes: base64} or a {$blob} reference")),
            };
            let fuel = m.get("fuel").and_then(|f| f.as_i64()).map(|f| f.max(0) as u64);
            let mem = m.get("memoryBytes").and_then(|f| f.as_i64()).map(|f| f.max(0) as usize);
            let meta = engine.create_function(name, &wasm, fuel, mem)?;
            Ok(result(vec![("function", serde_to_value(&meta)?)]))
        }
        "dropFunction" => {
            engine.drop_function(str_of(m, "dropFunction")?)?;
            Ok(result(vec![("ok", Value::Bool(true))]))
        }
        "listFunctions" => {
            let fs = engine.list_functions()?.iter().map(serde_to_value).collect::<Result<Vec<_>>>()?;
            Ok(result(vec![("functions", Value::Array(fs))]))
        }
        "callFunction" => {
            let name = str_of(m, "callFunction")?;
            let input = m.get("input").cloned().unwrap_or(Value::Null);
            Ok(result(vec![("output", engine.call_function(name, &input)?)]))
        }
        "createTrigger" => {
            let name = str_of(m, "createTrigger")?;
            let coll = str_of(m, "collection")?;
            let func = opt_str(m, "function");
            let webhook = opt_str(m, "webhook");
            let on: Vec<String> =
                m.get("on").and_then(|o| o.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
            let meta = engine.create_trigger(name, coll, func, webhook, on)?;
            Ok(result(vec![("trigger", serde_to_value(&meta)?)]))
        }
        "runEmbeddings" => {
            let since = m.get("since").and_then(|s| s.as_i64()).unwrap_or(0).max(0) as u64;
            let (last, embedded) = engine.run_embeddings_since(since, 10_000)?;
            Ok(result(vec![("last", Value::Int(last as i64)), ("embedded", Value::Int(embedded as i64))]))
        }
        "ask" => {
            let question = str_of(m, "ask")?;
            let provider = engine.ai().ok_or_else(|| {
                EngineError::Unsupported("no AI provider is configured: start the server with the AI feature on (see docs/API.md, section AI)".into())
            })?;
            if !provider.ask_available() {
                return Err(EngineError::Unsupported(
                    "ask needs a language-model provider: sign in with `ant auth login`, set ANTHROPIC_API_KEY, DEEPSEEK_API_KEY or OPENAI_API_KEY, or add a provider in the console (Agents and MCP)".into(),
                ));
            }
            let db = opt_str(m, "db").unwrap_or(crate::catalog::DEFAULT_DB).to_string();
            let opts = crate::ai::AskOptions {
                max_steps: usize_of(m, "maxSteps")?.unwrap_or(6).clamp(1, 20),
                readonly: m.get("readonly").map(|v| v.truthy()).unwrap_or(true),
                collections: m.get("collections").and_then(|c| c.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()),
                as_of: as_of_nanos(m)?,
                provider: opt_str(m, "provider").map(|s| s.to_string()),
                model: opt_str(m, "model").map(|s| s.to_string()),
            };
            Ok(provider.ask(engine, &db, question, &opts)?.to_value())
        }
        "embed" => {
            let texts: Vec<String> = match m.get("embed") {
                Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect(),
                Some(Value::Text(t)) => vec![t.clone()],
                _ => return Err(EngineError::bad("embed takes a string or an array of strings")),
            };
            let (vectors, dims, provider) = engine.embed_texts(&texts)?;
            Ok(result(vec![
                ("vectors", Value::Array(vectors.into_iter().map(Value::Vector).collect())),
                ("dims", Value::Int(dims as i64)),
                ("provider", Value::Text(provider)),
            ]))
        }
        "remember" => {
            let db = opt_str(m, "db").unwrap_or(crate::catalog::DEFAULT_DB).to_string();
            let (text, metadata, id) = match m.get("remember") {
                Some(Value::Text(t)) => (t.clone(), None, None),
                Some(Value::Map(r)) => (
                    r.get("text").and_then(|t| t.as_str()).ok_or_else(|| EngineError::bad("remember.text is required"))?.to_string(),
                    r.get("metadata").and_then(|v| v.as_map().cloned()),
                    r.get("id").cloned(),
                ),
                _ => return Err(EngineError::bad("remember takes a string or {text, metadata?, id?}")),
            };
            let id = engine.remember(&db, &text, metadata, id)?;
            Ok(result(vec![("id", id)]))
        }
        "recall" => {
            let db = opt_str(m, "db").unwrap_or(crate::catalog::DEFAULT_DB).to_string();
            let (query, k, filter, half_life) = match m.get("recall") {
                Some(Value::Text(q)) => (q.clone(), 10usize, None, crate::ai::DEFAULT_RECENCY_HALF_LIFE_NS),
                Some(Value::Map(r)) => (
                    r.get("query").and_then(|t| t.as_str()).ok_or_else(|| EngineError::bad("recall.query is required"))?.to_string(),
                    r.get("k").and_then(|v| v.as_i64()).unwrap_or(10).clamp(1, 200) as usize,
                    r.get("filter").and_then(|v| v.as_map().cloned()),
                    match r.get("recency") {
                        Some(Value::Text(d)) => mmdb_types::time::parse_duration(d)?,
                        Some(Value::Duration(d)) => *d,
                        _ => crate::ai::DEFAULT_RECENCY_HALF_LIFE_NS,
                    },
                ),
                _ => return Err(EngineError::bad("recall takes a string or {query, k?, filter?, recency?}")),
            };
            let memories = engine.recall(&db, &query, k, filter.as_ref(), half_life)?;
            Ok(result(vec![("memories", docs_value(memories))]))
        }
        "forget" => {
            let db = opt_str(m, "db").unwrap_or(crate::catalog::DEFAULT_DB).to_string();
            let (id, filter) = match m.get("forget") {
                Some(Value::Map(r)) if r.contains_key("id") || r.contains_key("filter") => {
                    (r.get("id").cloned(), r.get("filter").and_then(|v| v.as_map().cloned()))
                }
                Some(other @ (Value::Text(_) | Value::Int(_))) => (Some(other.clone()), None),
                _ => return Err(EngineError::bad("forget takes an id or {id} or {filter}")),
            };
            let n = engine.forget(&db, id.as_ref(), filter.as_ref())?;
            Ok(result(vec![("forgotten", Value::Int(n as i64))]))
        }
        "dropTrigger" => {
            engine.drop_trigger(str_of(m, "dropTrigger")?)?;
            Ok(result(vec![("ok", Value::Bool(true))]))
        }
        "listTriggers" => {
            let ts = engine.list_triggers()?.iter().map(serde_to_value).collect::<Result<Vec<_>>>()?;
            Ok(result(vec![("triggers", Value::Array(ts))]))
        }
        "runTriggers" => {
            let since = m.get("since").and_then(|s| s.as_i64()).unwrap_or(0).max(0) as u64;
            let (last, fired) = engine.run_triggers_since(since, 10_000)?;
            Ok(result(vec![("last", Value::Int(last as i64)), ("fired", Value::Int(fired as i64))]))
        }
        "createCollection" => {
            let name = str_of(m, "createCollection")?;
            let options = opt_doc(m, "options")?;
            let spec = CollectionSpec::from_value(name, options.as_ref())?;
            let meta = engine.create_collection(spec)?;
            Ok(result(vec![("collection", collection_value(&meta)?)]))
        }
        "dropCollection" => {
            engine.drop_collection(str_of(m, "dropCollection")?)?;
            Ok(result(vec![("ok", Value::Bool(true))]))
        }
        "listCollections" => {
            // With `all: true` every database is listed; otherwise the request's
            // database (`db`, default `default`). `_system` only when asked for.
            let all = bool_of(m, "all", false);
            let db = opt_str(m, "db").unwrap_or(crate::catalog::DEFAULT_DB).to_string();
            let include_system = bool_of(m, "includeSystem", false) || db == crate::catalog::SYSTEM_DB;
            let mut cols: Vec<CollectionMeta> = if all { engine.list_collections() } else { engine.list_collections_in(&db) };
            cols.retain(|c| include_system || c.database() != crate::catalog::SYSTEM_DB);
            let cols = cols.iter().map(collection_value).collect::<Result<Vec<_>>>()?;
            Ok(result(vec![("collections", Value::Array(cols)), ("database", if all { Value::Null } else { Value::Text(db) })]))
        }
        "listDatabases" => {
            let include_system = bool_of(m, "includeSystem", false);
            let dbs = engine.list_databases(include_system)?.iter().map(serde_to_value).collect::<Result<Vec<_>>>()?;
            Ok(result(vec![("databases", Value::Array(dbs))]))
        }
        "createDatabase" => {
            let name = str_of(m, "createDatabase")?;
            engine.create_database(name)?;
            Ok(result(vec![("ok", Value::Bool(true)), ("database", Value::Text(name.to_string()))]))
        }
        "dropDatabase" => {
            let name = str_of(m, "dropDatabase")?;
            if name == crate::catalog::SYSTEM_DB {
                return Err(EngineError::bad("the _system database cannot be dropped"));
            }
            let n = engine.drop_database(name)?;
            Ok(result(vec![("dropped", Value::Int(n as i64)), ("database", Value::Text(name.to_string()))]))
        }
        "createIndex" => {
            let coll = str_of(m, "createIndex")?;
            let spec_doc = opt_doc(m, "index")?.ok_or_else(|| EngineError::bad("'index' is required"))?;
            let spec = IndexSpec::from_value(&spec_doc)?;
            engine.ensure_collection(coll)?;
            let ix = engine.create_index(coll, spec)?;
            Ok(result(vec![("index", serde_to_value(&ix)?)]))
        }
        "dropIndex" => {
            engine.drop_index(str_of(m, "dropIndex")?, str_of(m, "name")?)?;
            Ok(result(vec![("ok", Value::Bool(true))]))
        }
        "listIndexes" => {
            let ixs = engine.list_indexes(str_of(m, "listIndexes")?)?;
            Ok(result(vec![("indexes", Value::Array(ixs.iter().map(serde_to_value).collect::<Result<Vec<_>>>()?))]))
        }
        "shapes" => engine.shapes(str_of(m, "shapes")?),
        "timeseries" => match str_of(m, "timeseries")? {
            "stats" => engine.timeseries_stats(str_of(m, "collection")?),
            other => Err(EngineError::bad(format!("unknown timeseries action {other}; expected \"stats\""))),
        },
        "history" => {
            let coll = str_of(m, "history")?;
            let id = m.get("id").cloned().ok_or_else(|| EngineError::bad("'id' is required"))?;
            let limit = usize_of(m, "limit")?.unwrap_or(100);
            let versions = engine.history(coll, &id, limit)?;
            Ok(result(vec![("versions", Value::Array(versions.into_iter().map(|(ts, d)| version_value(ts, d)).collect()))]))
        }
        "diff" => execute_diff(engine, m),
        "changes" => {
            let since = match m.get("since") {
                None | Some(Value::Null) => 0,
                Some(v) => since_ts(v)?,
            };
            let coll = opt_str(m, "collection");
            let limit = usize_of(m, "limit")?.unwrap_or(1000);
            let changes = engine.changes_since(since, coll, limit)?;
            let next = changes.last().map(|c| c.ts).unwrap_or(since);
            Ok(result(vec![("changes", Value::Array(changes.iter().map(|c| c.to_value()).collect())), ("next", Value::Int(next as i64))]))
        }
        "live" => {
            let action = str_of(m, "live")?;
            match action {
                "create" | "register" => {
                    let name = str_of(m, "name")?;
                    let request = m.get("request").cloned().ok_or_else(|| EngineError::bad("'request' is required"))?;
                    engine.live_register(name, request, bool_of(m, "persist", false))
                }
                "poll" => {
                    let (gen, deltas) = engine.live_poll(str_of(m, "name")?)?;
                    Ok(result(vec![("generation", Value::Int(gen as i64)), ("deltas", Value::Array(deltas.iter().map(|d| d.to_value()).collect()))]))
                }
                "snapshot" => {
                    let name = str_of(m, "name")?;
                    Ok(result(vec![("name", Value::Text(name.into())), ("docs", docs_value(engine.live_snapshot(name)?))]))
                }
                "list" => Ok(result(vec![("live", Value::Array(engine.live_list()))])),
                "drop" => {
                    engine.live_drop(str_of(m, "name")?)?;
                    Ok(result(vec![("ok", Value::Bool(true))]))
                }
                other => Err(EngineError::bad(format!("unknown live action '{other}'"))),
            }
        }
        "sync" => {
            let action = str_of(m, "sync")?;
            match action {
                "clock" => Ok(result(vec![("clock", clock_to_value(&engine.clock()?))])),
                "pull" => {
                    let since = m.get("since").map(clock_from_value).unwrap_or_default();
                    let colls: Option<Vec<String>> = match m.get("collections") {
                        Some(Value::Array(a)) => Some(a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()),
                        Some(Value::Text(s)) => Some(vec![s.clone()]),
                        _ => None,
                    };
                    let filter = opt_doc(m, "filter")?;
                    let limit = usize_of(m, "limit")?.unwrap_or(1000).clamp(1, 10_000);
                    let ops = engine.ops_since(&since, colls.as_deref(), filter.as_ref(), limit)?;
                    Ok(sync::pull_response(&ops, &engine.clock()?))
                }
                "push" => {
                    let ops = sync::ops_from_value(m.get("ops").ok_or_else(|| EngineError::bad("'ops' is required"))?)?;
                    let applied = engine.apply_remote_ops(&ops)?;
                    Ok(result(vec![("applied", Value::Int(applied as i64)), ("clock", clock_to_value(&engine.clock()?))]))
                }
                other => Err(EngineError::bad(format!("unknown sync action '{other}'"))),
            }
        }
        other => Err(EngineError::bad(format!("unknown request '{other}'"))),
    }
}

fn version_value(ts: u64, doc: Option<Document>) -> Value {
    result(vec![("ts", Value::Int(ts as i64)), ("time", Value::Timestamp(hlc::to_nanos(ts))), ("doc", doc.map(Value::Map).unwrap_or(Value::Null))])
}

fn execute_diff(engine: &Engine, m: &Document) -> Result<Value> {
    let coll = str_of(m, "diff")?;
    let id = m.get("id").cloned().ok_or_else(|| EngineError::bad("'id' is required"))?;
    let versions = engine.history(coll, &id, usize::MAX)?; // newest first
    if versions.is_empty() {
        return Err(EngineError::NotFound);
    }
    let pick = |bound: Option<&Value>, default_oldest: bool| -> Result<(u64, Option<Document>)> {
        match bound {
            None | Some(Value::Null) => Ok(if default_oldest { versions.last().cloned().unwrap() } else { versions.first().cloned().unwrap() }),
            Some(Value::Text(s)) if s == "now" => Ok(versions.first().cloned().unwrap()),
            Some(v) => {
                let limit = match v {
                    Value::Int(ts) => *ts as u64,
                    other => hlc::at_or_before_nanos(instant_nanos(other)?),
                };
                Ok(versions.iter().find(|(ts, _)| *ts <= limit).cloned().unwrap_or((0, None)))
            }
        }
    };
    let (from_ts, from_doc) = pick(m.get("from"), true)?;
    let (to_ts, to_doc) = pick(m.get("to"), false)?;
    let changes = flat_diff(from_doc.as_ref(), to_doc.as_ref());
    Ok(result(vec![("from", version_value(from_ts, from_doc)), ("to", version_value(to_ts, to_doc)), ("changes", Value::Array(changes))]))
}

fn flatten(prefix: &str, v: &Value, out: &mut Vec<(String, Value)>) {
    match v {
        Value::Map(m) if !m.is_empty() => {
            for (k, c) in m {
                let p = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten(&p, c, out);
            }
        }
        other => out.push((prefix.to_string(), other.clone())),
    }
}

/// Flat path-level diff between two document versions.
pub fn flat_diff(from: Option<&Document>, to: Option<&Document>) -> Vec<Value> {
    let mut a = Vec::new();
    let mut b = Vec::new();
    if let Some(d) = from {
        flatten("", &Value::Map(d.clone()), &mut a);
    }
    if let Some(d) = to {
        flatten("", &Value::Map(d.clone()), &mut b);
    }
    let amap: std::collections::BTreeMap<String, Value> = a.into_iter().collect();
    let bmap: std::collections::BTreeMap<String, Value> = b.into_iter().collect();
    let mut paths: Vec<&String> = amap.keys().chain(bmap.keys()).collect();
    paths.sort();
    paths.dedup();
    let mut out = Vec::new();
    for p in paths {
        let (x, y) = (amap.get(p), bmap.get(p));
        if x == y {
            continue;
        }
        let mut c = Document::new();
        c.insert("path".into(), Value::Text(p.clone()));
        if let Some(x) = x {
            c.insert("from".into(), x.clone());
        }
        if let Some(y) = y {
            c.insert("to".into(), y.clone());
        }
        c.insert(
            "kind".into(),
            Value::Text(
                match (x, y) {
                    (None, Some(_)) => "added",
                    (Some(_), None) => "removed",
                    _ => "changed",
                }
                .into(),
            ),
        );
        out.push(Value::Map(c));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diff_paths() {
        let a = json::parse_document(r#"{"a":1,"b":{"c":2,"d":3},"e":[1,2]}"#).unwrap();
        let b = json::parse_document(r#"{"a":1,"b":{"c":5},"e":[1,2,3],"f":true}"#).unwrap();
        let d = flat_diff(Some(&a), Some(&b));
        let paths: Vec<String> = d.iter().map(|c| c.as_map().unwrap().get("path").unwrap().as_str().unwrap().to_string()).collect();
        assert_eq!(paths, vec!["b.c", "b.d", "e", "f"]);
    }
    #[test]
    fn error_shape() {
        let v = error_value(&EngineError::NoCollection("x".into()));
        let e = v.as_map().unwrap().get("error").unwrap().as_map().unwrap();
        assert_eq!(e.get("status"), Some(&Value::Int(404)));
        assert_eq!(e.get("name"), Some(&Value::Text("x".into())));
    }
}
