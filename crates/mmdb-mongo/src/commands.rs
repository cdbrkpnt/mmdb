//! Command dispatch: MongoDB commands → mmdb request documents.

use std::sync::Arc;

use mmdb_core::request::execute;
use mmdb_core::{Engine, EngineError};
use mmdb_types::{time, Document, Value};

use crate::VERSION;

pub struct Ctx {
    pub engine: Arc<Engine>,
    pub peer: String,
    pub connection_id: i32,
    /// Server-wide SCRAM credentials; `None` means an open server.
    pub auth: Option<Arc<crate::auth::AuthState>>,
    /// Per-connection mutable state (never held across an await).
    pub conn: std::sync::Mutex<ConnState>,
}

#[derive(Default)]
pub struct ConnState {
    /// Database of the command being dispatched (from `$db`), injected into
    /// every engine request as `db`.
    pub db: String,
    pub user: Option<String>,
    pub sasl: Option<crate::auth::Conversation>,
    pub cursors: crate::cursors::CursorTable,
}

/// Commands allowed before authentication when auth is configured.
const PRE_AUTH: &[&str] = &["hello", "ismaster", "ping", "buildinfo", "saslstart", "saslcontinue", "getparameter", "endsessions", "logout", "whatsmyuri"];

fn batch_size(v: Option<&Value>) -> Option<usize> {
    v.and_then(|b| b.as_i64()).filter(|b| *b > 0).map(|b| b as usize)
}

/// Build a cursor reply, parking the remainder in the connection's table.
fn open_cursor(ctx: &Ctx, cmd: &Document, coll: &str, docs: Vec<Value>, batch: Option<usize>, single_batch: bool) -> Document {
    let ns_s = format!("{}.{}", db_name(cmd), coll);
    let (first, id) = ctx.conn.lock().unwrap().cursors.open(ns_s.clone(), docs, batch, single_batch);
    let mut c = Document::new();
    c.insert("id".into(), Value::Int(id));
    c.insert("ns".into(), Value::Text(ns_s));
    c.insert("firstBatch".into(), Value::Array(first));
    ok_doc(vec![("cursor", Value::Map(c))])
}

const MAX_BSON: i64 = 16 * 1024 * 1024;

pub fn ok_doc(mut fields: Vec<(&str, Value)>) -> Document {
    let mut d = Document::new();
    for (k, v) in fields.drain(..) {
        d.insert(k.to_string(), v);
    }
    d.insert("ok".into(), Value::Float(1.0));
    d
}

pub fn error_doc(msg: &str, code: i64, code_name: &str) -> Document {
    let mut d = Document::new();
    d.insert("ok".into(), Value::Float(0.0));
    d.insert("errmsg".into(), Value::Text(msg.to_string()));
    d.insert("code".into(), Value::Int(code));
    d.insert("codeName".into(), Value::Text(code_name.to_string()));
    d
}

fn error_code(e: &EngineError) -> (i64, &'static str) {
    match e {
        EngineError::Duplicate { .. } => (11000, "DuplicateKey"),
        EngineError::NoCollection(_) => (26, "NamespaceNotFound"),
        EngineError::CollectionExists(_) => (48, "NamespaceExists"),
        EngineError::NoIndex(_) => (27, "IndexNotFound"),
        EngineError::NotFound => (26, "NamespaceNotFound"),
        EngineError::Conflict(_) => (112, "WriteConflict"),
        EngineError::Validation(_) => (121, "DocumentValidationFailure"),
        EngineError::BadRequest(_) | EngineError::Type(_) => (2, "BadValue"),
        EngineError::Unsupported(_) => (115, "CommandNotSupported"),
        EngineError::ReadOnly => (10107, "NotWritablePrimary"),
        EngineError::SnapshotTooOld => (246, "SnapshotTooOld"),
        _ => (1, "InternalError"),
    }
}

fn engine_error(e: &EngineError) -> Document {
    let (code, name) = error_code(e);
    error_doc(&e.to_string(), code, name)
}

fn req(fields: Vec<(&str, Value)>) -> Value {
    let mut d = Document::new();
    for (k, v) in fields {
        d.insert(k.to_string(), v);
    }
    Value::Map(d)
}

/// Map a MongoDB database name to an mmdb database: the driver defaults
/// (`admin`, `test` is kept) and the legacy placeholder `mmdb` land in `default`.
pub fn mmdb_db(mongo_db: &str) -> String {
    match mongo_db {
        "admin" | "local" | "config" | "mmdb" | "" => "default".to_string(),
        other => other.to_string(),
    }
}

async fn run(ctx: &Ctx, mut request: Value) -> Result<Document, Document> {
    let db = ctx.conn.lock().map(|c| c.db.clone()).unwrap_or_default();
    if let Some(m) = request.as_map_mut() {
        if !db.is_empty() && !m.contains_key("db") {
            m.insert("db".into(), Value::Text(db));
        }
    }
    let engine = ctx.engine.clone();
    let r = tokio::task::spawn_blocking(move || execute(&engine, &request)).await;
    match r {
        Ok(Ok(Value::Map(m))) => Ok(m),
        Ok(Ok(other)) => {
            let mut m = Document::new();
            m.insert("value".into(), other);
            Ok(m)
        }
        Ok(Err(e)) => Err(engine_error(&e)),
        Err(e) => Err(error_doc(&format!("engine task failed: {e}"), 1, "InternalError")),
    }
}

fn coll_name(cmd: &Document, key: &str) -> Result<String, Document> {
    match cmd.get(key) {
        Some(Value::Text(s)) => Ok(s.clone()),
        Some(Value::Int(1)) | Some(Value::Float(_)) => Ok(String::new()),
        _ => Err(error_doc(&format!("'{key}' must be a collection name"), 2, "BadValue")),
    }
}

fn db_name(cmd: &Document) -> String {
    cmd.get("$db").and_then(|d| d.as_str()).unwrap_or("mmdb").to_string()
}

fn ns(cmd: &Document, coll: &str) -> Value {
    Value::Text(format!("{}.{}", db_name(cmd), coll))
}

fn cursor(cmd: &Document, coll: &str, docs: Vec<Value>, batch_key: &str) -> Document {
    let mut c = Document::new();
    c.insert("id".into(), Value::Int(0));
    c.insert("ns".into(), ns(cmd, coll));
    c.insert(batch_key.into(), Value::Array(docs));
    ok_doc(vec![("cursor", Value::Map(c))])
}

fn docs_of(m: &Document) -> Vec<Value> {
    m.get("docs").and_then(|d| d.as_array()).cloned().unwrap_or_default()
}

fn hello(ctx: &Ctx, cmd: &Document, legacy_name: bool) -> Document {
    let mut d = ok_doc(vec![
        ("isWritablePrimary", Value::Bool(!ctx.engine.is_read_only())),
        ("helloOk", Value::Bool(true)),
        (
            "topologyVersion",
            Value::Map(Document::from([("processId".to_string(), Value::Text("000000000000000000000000".into())), ("counter".to_string(), Value::Int(0))])),
        ),
        ("maxBsonObjectSize", Value::Int(MAX_BSON)),
        ("maxMessageSizeBytes", Value::Int(48_000_000)),
        ("maxWriteBatchSize", Value::Int(100_000)),
        ("localTime", Value::Timestamp(time::now_nanos())),
        ("logicalSessionTimeoutMinutes", Value::Int(30)),
        ("connectionId", Value::Int(ctx.connection_id as i64)),
        ("minWireVersion", Value::Int(0)),
        ("maxWireVersion", Value::Int(17)),
        ("readOnly", Value::Bool(ctx.engine.is_read_only())),
    ]);
    if legacy_name {
        d.insert("ismaster".into(), Value::Bool(!ctx.engine.is_read_only()));
    }
    if cmd.contains_key("saslSupportedMechs") {
        d.insert("saslSupportedMechs".into(), Value::Array(vec![Value::Text(crate::auth::MECHANISM.into())]));
    }
    d
}

fn index_key_doc(ix: &Value) -> (Document, String) {
    let m = ix.as_map().cloned().unwrap_or_default();
    let name = m.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
    let kind = m.get("kind").and_then(|k| k.as_str()).unwrap_or("path");
    let mut key = Document::new();
    let paths: Vec<String> = match m.get("paths") {
        Some(Value::Array(a)) => a.iter().filter_map(|p| p.as_str().map(|s| s.to_string())).collect(),
        _ => m.get("path").and_then(|p| p.as_str()).map(|s| vec![s.to_string()]).unwrap_or_default(),
    };
    for p in paths {
        let v = match kind {
            "text" => Value::Text("text".into()),
            "geo" => Value::Text("2dsphere".into()),
            "vector" => Value::Text("vector".into()),
            _ => Value::Int(1),
        };
        key.insert(p, v);
    }
    (key, name)
}

fn index_doc(ix: &Value) -> Value {
    let (key, name) = index_key_doc(ix);
    let m = ix.as_map().cloned().unwrap_or_default();
    let mut d = Document::new();
    d.insert("v".into(), Value::Int(2));
    d.insert("key".into(), Value::Map(key));
    d.insert("name".into(), Value::Text(name));
    if m.get("unique").map(|u| u.truthy()).unwrap_or(false) {
        d.insert("unique".into(), Value::Bool(true));
    }
    if m.get("sparse").map(|u| u.truthy()).unwrap_or(false) {
        d.insert("sparse".into(), Value::Bool(true));
    }
    Value::Map(d)
}

fn id_index() -> Value {
    let mut d = Document::new();
    d.insert("v".into(), Value::Int(2));
    d.insert("key".into(), Value::Map(Document::from([("_id".to_string(), Value::Int(1))])));
    d.insert("name".into(), Value::Text("_id_".into()));
    Value::Map(d)
}

/// Pipeline-form update (`u` is an array of stages): run the stages over
/// each matched document with `$documents` and write the result back.
/// Returns (matched, modified, upserted id).
async fn pipeline_update(ctx: &Ctx, coll: &str, q: &Value, stages: &[Value], multi: bool, upsert: bool) -> Result<(i64, i64, Option<Value>), Document> {
    let mut fields = vec![("find", Value::Text(coll.to_string())), ("filter", q.clone())];
    if !multi {
        fields.push(("limit", Value::Int(1)));
    }
    let matched_docs = docs_of(&run(ctx, req(fields)).await?);
    if matched_docs.is_empty() {
        if !upsert {
            return Ok((0, 0, None));
        }
        // seed from the equality fields of the filter, then run the pipeline
        let mut seed = Document::new();
        if let Some(f) = q.as_map() {
            for (k, v) in f {
                if !k.starts_with('$') && !matches!(v, Value::Map(m) if m.keys().any(|k| k.starts_with('$'))) {
                    seed.insert(k.clone(), v.clone());
                }
            }
        }
        let out = run_stages(ctx, Value::Map(seed), stages).await?;
        let r = run(ctx, req(vec![("insert", Value::Text(coll.to_string())), ("docs", Value::Array(vec![Value::Map(out)]))])).await?;
        let id = r.get("ids").and_then(|a| a.as_array()).and_then(|a| a.first()).cloned();
        return Ok((0, 0, id));
    }
    let mut modified = 0i64;
    let matched = matched_docs.len() as i64;
    for d in matched_docs {
        let Some(id) = d.as_map().and_then(|m| m.get("_id")).cloned() else { continue };
        let before = d.as_map().cloned().unwrap_or_default();
        let mut out = run_stages(ctx, d, stages).await?;
        out.insert("_id".into(), id.clone());
        if out != before {
            run(ctx, req(vec![("replace", Value::Text(coll.to_string())), ("id", id), ("doc", Value::Map(out))])).await?;
            modified += 1;
        }
    }
    Ok((matched, modified, None))
}

async fn run_stages(ctx: &Ctx, doc: Value, stages: &[Value]) -> Result<Document, Document> {
    let mut pipeline = vec![Value::Map(Document::from([("$documents".to_string(), Value::Array(vec![doc]))]))];
    pipeline.extend(stages.iter().cloned());
    let r = run(ctx, req(vec![("aggregate", Value::Null), ("pipeline", Value::Array(pipeline))])).await?;
    docs_of(&r).into_iter().next().and_then(|d| d.as_map().cloned()).ok_or_else(|| error_doc("update pipeline produced no document", 2, "BadValue"))
}

/// Handle one command document and return the reply document.
pub async fn dispatch(ctx: &Ctx, first_key: Option<String>, cmd: Document, sequences: Vec<(String, Vec<Document>)>) -> Document {
    if let Ok(mut c) = ctx.conn.lock() {
        c.db = mmdb_db(&db_name(&cmd));
    }
    const META: &[&str] = &[
        "$db",
        "$readPreference",
        "$clusterTime",
        "lsid",
        "txnNumber",
        "autocommit",
        "startTransaction",
        "apiVersion",
        "apiStrict",
        "apiDeprecationErrors",
        "$audit",
        "$client",
        "maxTimeMS",
        "comment",
        "readConcern",
        "writeConcern",
    ];
    let name = match first_key.filter(|k| cmd.contains_key(k) && !META.contains(&k.as_str())) {
        Some(k) => k,
        None => match cmd.keys().find(|k| !META.contains(&k.as_str())) {
            Some(k) => k.clone(),
            None => return error_doc("empty command", 2, "BadValue"),
        },
    };
    if ctx.auth.is_some() {
        let lname = name.to_ascii_lowercase();
        let authed = ctx.conn.lock().unwrap().user.is_some();
        if !authed && !PRE_AUTH.contains(&lname.as_str()) {
            return error_doc(&format!("command {name} requires authentication"), 13, "Unauthorized");
        }
    }
    match dispatch_inner(ctx, &name, &cmd, &sequences).await {
        Ok(d) => d,
        Err(d) => d,
    }
}

fn sasl_reply(r: crate::auth::SaslReply) -> Document {
    ok_doc(vec![("conversationId", Value::Int(1)), ("done", Value::Bool(r.done)), ("payload", Value::Bytes(r.payload))])
}

fn payload_of(cmd: &Document) -> Vec<u8> {
    match cmd.get("payload") {
        Some(Value::Bytes(b)) => b.clone(),
        Some(Value::Text(s)) => {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.decode(s).unwrap_or_else(|_| s.as_bytes().to_vec())
        }
        _ => Vec::new(),
    }
}

async fn dispatch_inner(ctx: &Ctx, name: &str, cmd: &Document, sequences: &[(String, Vec<Document>)]) -> Result<Document, Document> {
    let lname = name.to_ascii_lowercase();
    Ok(match lname.as_str() {
        "hello" => hello(ctx, cmd, false),
        "ismaster" => hello(ctx, cmd, true),
        "ping" => ok_doc(vec![]),
        "buildinfo" => ok_doc(vec![
            ("version", Value::Text(VERSION.into())),
            ("gitVersion", Value::Text("mmdb".into())),
            ("versionArray", Value::Array(vec![7i64.into(), 0i64.into(), 0i64.into(), 0i64.into()])),
            ("modules", Value::Array(vec![])),
            ("sysInfo", Value::Text("deprecated".into())),
            ("bits", Value::Int(64)),
            ("debug", Value::Bool(false)),
            ("maxBsonObjectSize", Value::Int(MAX_BSON)),
            ("storageEngines", Value::Array(vec!["mmdb".into()])),
        ]),
        "getparameter" => {
            let mut d = ok_doc(vec![]);
            if cmd.contains_key("featureCompatibilityVersion") || cmd.get("getParameter").and_then(|v| v.as_str()) == Some("*") {
                d.insert("featureCompatibilityVersion".into(), Value::Map(Document::from([("version".to_string(), Value::Text("7.0".into()))])));
            }
            d
        }
        "whatsmyuri" => ok_doc(vec![("you", Value::Text(ctx.peer.clone()))]),
        "saslstart" => match &ctx.auth {
            None => ok_doc(vec![("conversationId", Value::Int(1)), ("done", Value::Bool(true)), ("payload", Value::Bytes(Vec::new()))]),
            Some(auth) => {
                let mechanism = cmd.get("mechanism").and_then(|m| m.as_str()).unwrap_or("").to_string();
                let skip = cmd.get("options").and_then(|o| o.as_map()).and_then(|o| o.get("skipEmptyExchange")).map(|v| v.truthy()).unwrap_or(false);
                match crate::auth::start(auth, &mechanism, &payload_of(cmd), skip) {
                    Ok((conv, reply)) => {
                        ctx.conn.lock().unwrap().sasl = Some(conv);
                        sasl_reply(reply)
                    }
                    Err(e) => return Err(error_doc(&e.0, 18, "AuthenticationFailed")),
                }
            }
        },
        "saslcontinue" => match &ctx.auth {
            None => ok_doc(vec![("conversationId", Value::Int(1)), ("done", Value::Bool(true)), ("payload", Value::Bytes(Vec::new()))]),
            Some(auth) => {
                let conv = ctx.conn.lock().unwrap().sasl.take();
                let Some(conv) = conv else { return Err(error_doc("no SASL conversation in progress", 17, "ProtocolError")) };
                match crate::auth::cont(auth, conv, &payload_of(cmd)) {
                    Ok((next, reply)) => {
                        let mut st = ctx.conn.lock().unwrap();
                        st.sasl = next;
                        if let Some(u) = &reply.user {
                            st.user = Some(u.clone());
                        }
                        drop(st);
                        sasl_reply(reply)
                    }
                    Err(e) => return Err(error_doc(&e.0, 18, "AuthenticationFailed")),
                }
            }
        },
        "authenticate" => return Err(error_doc("use SCRAM-SHA-256 via saslStart", 2, "BadValue")),
        "logout" => {
            let mut st = ctx.conn.lock().unwrap();
            st.user = None;
            st.sasl = None;
            ok_doc(vec![])
        }
        "connectionstatus" => {
            let user = ctx.conn.lock().unwrap().user.clone();
            let users: Vec<Value> = user
                .into_iter()
                .map(|u| Value::Map(Document::from([("user".to_string(), Value::Text(u)), ("db".to_string(), Value::Text("admin".into()))])))
                .collect();
            let roles: Vec<Value> = if users.is_empty() {
                vec![]
            } else {
                vec![Value::Map(Document::from([
                    ("role".to_string(), Value::Text("readWriteAnyDatabase".into())),
                    ("db".to_string(), Value::Text("admin".into())),
                ]))]
            };
            ok_doc(vec![(
                "authInfo",
                Value::Map(Document::from([
                    ("authenticatedUsers".to_string(), Value::Array(users)),
                    ("authenticatedUserRoles".to_string(), Value::Array(roles)),
                ])),
            )])
        }
        "endsessions" | "startsession" | "refreshsessions" | "setfeaturecompatibilityversion" | "replsetgetstatus" => ok_doc(vec![]),
        "getlog" => ok_doc(vec![("totalLinesWritten", Value::Int(0)), ("log", Value::Array(vec![]))]),
        "getcmdlineopts" => ok_doc(vec![("argv", Value::Array(vec!["mmdb".into()])), ("parsed", Value::Map(Document::new()))]),
        "hostinfo" => ok_doc(vec![("system", Value::Map(Document::from([("hostname".to_string(), Value::Text("mmdb".into()))])))]),
        "killcursors" => {
            let ids: Vec<i64> = cmd.get("cursors").and_then(|c| c.as_array()).map(|a| a.iter().filter_map(|v| v.as_i64()).collect()).unwrap_or_default();
            let mut killed = Vec::new();
            let mut not_found = Vec::new();
            let mut st = ctx.conn.lock().unwrap();
            for id in ids {
                if st.cursors.kill(id) {
                    killed.push(Value::Int(id));
                } else {
                    not_found.push(Value::Int(id));
                }
            }
            ok_doc(vec![
                ("cursorsKilled", Value::Array(killed)),
                ("cursorsNotFound", Value::Array(not_found)),
                ("cursorsAlive", Value::Array(vec![])),
                ("cursorsUnknown", Value::Array(vec![])),
            ])
        }
        "getmore" => {
            let id = cmd.get("getMore").and_then(|v| v.as_i64()).ok_or_else(|| error_doc("getMore needs a cursor id", 2, "BadValue"))?;
            let batch = batch_size(cmd.get("batchSize"));
            let next = ctx.conn.lock().unwrap().cursors.next(id, batch);
            match next {
                Some((docs, next_id, ns_s)) => {
                    let mut c = Document::new();
                    c.insert("id".into(), Value::Int(next_id));
                    c.insert("ns".into(), Value::Text(ns_s));
                    c.insert("nextBatch".into(), Value::Array(docs));
                    ok_doc(vec![("cursor", Value::Map(c))])
                }
                None => return Err(error_doc(&format!("cursor id {id} not found"), 43, "CursorNotFound")),
            }
        }
        "listdatabases" => {
            let r = run(ctx, req(vec![("listDatabases", Value::Bool(true))])).await?;
            let name_only = cmd.get("nameOnly").map(|n| n.truthy()).unwrap_or(false);
            let mut total = 0i64;
            let dbs: Vec<Value> = r
                .get("databases")
                .and_then(|d| d.as_array())
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|d| d.as_map().cloned())
                .map(|d| {
                    let name = d.get("name").and_then(|n| n.as_str()).unwrap_or("default").to_string();
                    let docs = d.get("documents").and_then(|n| n.as_i64()).unwrap_or(0);
                    let size = docs * 256;
                    total += size;
                    let mut m = Document::from([("name".to_string(), Value::Text(name))]);
                    if !name_only {
                        m.insert("sizeOnDisk".into(), Value::Int(size));
                        m.insert("empty".into(), Value::Bool(docs == 0));
                    }
                    Value::Map(m)
                })
                .collect();
            ok_doc(vec![("databases", Value::Array(dbs)), ("totalSize", Value::Int(total)), ("totalSizeMb", Value::Int(total / (1 << 20)))])
        }
        "dbstats" => {
            let cols = run(ctx, req(vec![("listCollections", Value::Bool(true))])).await?;
            let n = cols.get("collections").and_then(|c| c.as_array()).map(|a| a.len()).unwrap_or(0) as i64;
            ok_doc(vec![
                ("db", Value::Text(db_name(cmd))),
                ("collections", Value::Int(n)),
                ("views", Value::Int(0)),
                ("objects", Value::Int(0)),
                ("dataSize", Value::Int(0)),
                ("storageSize", Value::Int(0)),
                ("indexes", Value::Int(0)),
                ("indexSize", Value::Int(0)),
                ("scaleFactor", Value::Int(1)),
            ])
        }
        "collstats" => {
            let coll = coll_name(cmd, name)?;
            let c = run(ctx, req(vec![("count", Value::Text(coll.clone()))])).await?;
            let n = c.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
            ok_doc(vec![
                ("ns", ns(cmd, &coll)),
                ("count", Value::Int(n)),
                ("size", Value::Int(0)),
                ("storageSize", Value::Int(0)),
                ("nindexes", Value::Int(1)),
                ("totalIndexSize", Value::Int(0)),
            ])
        }
        "insert" => {
            let coll = coll_name(cmd, name)?;
            let docs: Vec<Document> = match sequences.iter().find(|(k, _)| k == "documents") {
                Some((_, d)) => d.clone(),
                None => cmd.get("documents").and_then(|d| d.as_array()).map(|a| a.iter().filter_map(|x| x.as_map().cloned()).collect()).unwrap_or_default(),
            };
            let ordered = cmd.get("ordered").map(|o| o.truthy()).unwrap_or(true);
            let mut inserted = 0i64;
            let mut write_errors = Vec::new();
            // insert one by one so per-document errors can be reported
            for (i, d) in docs.into_iter().enumerate() {
                match run(ctx, req(vec![("insert", Value::Text(coll.clone())), ("docs", Value::Array(vec![Value::Map(d)]))])).await {
                    Ok(_) => inserted += 1,
                    Err(e) => {
                        let mut we = Document::new();
                        we.insert("index".into(), Value::Int(i as i64));
                        we.insert("code".into(), e.get("code").cloned().unwrap_or(Value::Int(1)));
                        we.insert("errmsg".into(), e.get("errmsg").cloned().unwrap_or(Value::Text("error".into())));
                        write_errors.push(Value::Map(we));
                        if ordered {
                            break;
                        }
                    }
                }
            }
            let mut d = ok_doc(vec![("n", Value::Int(inserted))]);
            if !write_errors.is_empty() {
                d.insert("writeErrors".into(), Value::Array(write_errors));
            }
            d
        }
        "find" => {
            let coll = coll_name(cmd, name)?;
            let mut fields = vec![("find", Value::Text(coll.clone()))];
            if let Some(f) = cmd.get("filter") {
                fields.push(("filter", f.clone()));
            }
            if let Some(p) = cmd.get("projection") {
                fields.push(("project", p.clone()));
            }
            if let Some(s) = cmd.get("sort") {
                fields.push(("sort", s.clone()));
            }
            if let Some(l) = cmd.get("limit").and_then(|l| l.as_i64()) {
                if l != 0 {
                    fields.push(("limit", Value::Int(l.abs())));
                }
            }
            if let Some(s) = cmd.get("skip").and_then(|l| l.as_i64()) {
                if s > 0 {
                    fields.push(("skip", Value::Int(s)));
                }
            }
            let r = run(ctx, req(fields)).await?;
            let single =
                cmd.get("singleBatch").map(|s| s.truthy()).unwrap_or(false) || cmd.get("limit").and_then(|l| l.as_i64()).map(|l| l < 0).unwrap_or(false);
            open_cursor(ctx, cmd, &coll, docs_of(&r), batch_size(cmd.get("batchSize")), single)
        }
        "update" => {
            let coll = coll_name(cmd, name)?;
            let updates: Vec<Document> = match sequences.iter().find(|(k, _)| k == "updates") {
                Some((_, d)) => d.clone(),
                None => cmd.get("updates").and_then(|d| d.as_array()).map(|a| a.iter().filter_map(|x| x.as_map().cloned()).collect()).unwrap_or_default(),
            };
            let (mut n, mut n_modified) = (0i64, 0i64);
            let mut upserted = Vec::new();
            let mut write_errors = Vec::new();
            for (i, u) in updates.iter().enumerate() {
                let q = u.get("q").cloned().unwrap_or(Value::Map(Document::new()));
                let multi = u.get("multi").map(|m| m.truthy()).unwrap_or(false);
                let upsert = u.get("upsert").map(|m| m.truthy()).unwrap_or(false);
                let patch = match u.get("u") {
                    Some(Value::Map(m)) => Value::Map(m.clone()),
                    Some(Value::Array(stages)) => {
                        match pipeline_update(ctx, &coll, &q, stages, multi, upsert).await {
                            Ok((matched, modified, upserted_id)) => {
                                n += matched;
                                n_modified += modified;
                                if let Some(id) = upserted_id {
                                    n += 1;
                                    upserted.push(Value::Map(Document::from([("index".to_string(), Value::Int(i as i64)), ("_id".to_string(), id)])));
                                }
                            }
                            Err(e) => {
                                write_errors.push(Value::Map(Document::from([
                                    ("index".to_string(), Value::Int(i as i64)),
                                    ("code".to_string(), e.get("code").cloned().unwrap_or(Value::Int(1))),
                                    ("errmsg".to_string(), e.get("errmsg").cloned().unwrap_or(Value::Text("error".into()))),
                                ])));
                                if cmd.get("ordered").map(|o| o.truthy()).unwrap_or(true) {
                                    break;
                                }
                            }
                        }
                        continue;
                    }
                    _ => {
                        write_errors.push(Value::Map(Document::from([
                            ("index".to_string(), Value::Int(i as i64)),
                            ("code".to_string(), Value::Int(2)),
                            ("errmsg".to_string(), Value::Text("update needs 'u'".into())),
                        ])));
                        continue;
                    }
                };
                match run(
                    ctx,
                    req(vec![
                        ("update", Value::Text(coll.clone())),
                        ("filter", q),
                        ("patch", patch),
                        ("multi", Value::Bool(multi)),
                        ("upsert", Value::Bool(upsert)),
                    ]),
                )
                .await
                {
                    Ok(r) => {
                        n += r.get("matched").and_then(|v| v.as_i64()).unwrap_or(0);
                        n_modified += r.get("modified").and_then(|v| v.as_i64()).unwrap_or(0);
                        if let Some(id) = r.get("upsertedId") {
                            n += 1;
                            upserted.push(Value::Map(Document::from([("index".to_string(), Value::Int(i as i64)), ("_id".to_string(), id.clone())])));
                        }
                    }
                    Err(e) => {
                        write_errors.push(Value::Map(Document::from([
                            ("index".to_string(), Value::Int(i as i64)),
                            ("code".to_string(), e.get("code").cloned().unwrap_or(Value::Int(1))),
                            ("errmsg".to_string(), e.get("errmsg").cloned().unwrap_or(Value::Text("error".into()))),
                        ])));
                        if cmd.get("ordered").map(|o| o.truthy()).unwrap_or(true) {
                            break;
                        }
                    }
                }
            }
            let mut d = ok_doc(vec![("n", Value::Int(n)), ("nModified", Value::Int(n_modified))]);
            if !upserted.is_empty() {
                d.insert("upserted".into(), Value::Array(upserted));
            }
            if !write_errors.is_empty() {
                d.insert("writeErrors".into(), Value::Array(write_errors));
            }
            d
        }
        "delete" => {
            let coll = coll_name(cmd, name)?;
            let deletes: Vec<Document> = match sequences.iter().find(|(k, _)| k == "deletes") {
                Some((_, d)) => d.clone(),
                None => cmd.get("deletes").and_then(|d| d.as_array()).map(|a| a.iter().filter_map(|x| x.as_map().cloned()).collect()).unwrap_or_default(),
            };
            let mut n = 0i64;
            for d in deletes {
                let q = d.get("q").cloned().unwrap_or(Value::Map(Document::new()));
                let limit = d.get("limit").and_then(|l| l.as_i64()).unwrap_or(0);
                let r = run(ctx, req(vec![("delete", Value::Text(coll.clone())), ("filter", q), ("multi", Value::Bool(limit == 0))])).await?;
                n += r.get("deleted").and_then(|v| v.as_i64()).unwrap_or(0);
            }
            ok_doc(vec![("n", Value::Int(n))])
        }
        "count" => {
            let coll = coll_name(cmd, name)?;
            let mut fields = vec![("count", Value::Text(coll))];
            if let Some(q) = cmd.get("query") {
                fields.push(("filter", q.clone()));
            }
            let r = run(ctx, req(fields)).await?;
            ok_doc(vec![("n", Value::Int(r.get("count").and_then(|v| v.as_i64()).unwrap_or(0)))])
        }
        "aggregate" => {
            let coll = coll_name(cmd, name)?;
            let pipeline = cmd.get("pipeline").cloned().unwrap_or(Value::Array(vec![]));
            let target = if coll.is_empty() { Value::Null } else { Value::Text(coll.clone()) };
            let mut fields = vec![("aggregate", target), ("pipeline", pipeline)];
            if let Some(l) = cmd.get("let") {
                fields.push(("let", l.clone()));
            }
            let r = run(ctx, req(fields)).await?;
            let batch = batch_size(cmd.get("cursor").and_then(|c| c.as_map()).and_then(|c| c.get("batchSize")));
            open_cursor(ctx, cmd, &coll, docs_of(&r), batch, false)
        }
        "distinct" => {
            let coll = coll_name(cmd, name)?;
            let key = cmd.get("key").and_then(|k| k.as_str()).ok_or_else(|| error_doc("distinct needs 'key'", 2, "BadValue"))?.to_string();
            let mut stages = Vec::new();
            if let Some(q) = cmd.get("query") {
                stages.push(Value::Map(Document::from([("$match".to_string(), q.clone())])));
            }
            stages.push(Value::Map(Document::from([(
                "$unwind".to_string(),
                Value::Map(Document::from([
                    ("path".to_string(), Value::Text(format!("${key}"))),
                    ("preserveNullAndEmptyArrays".to_string(), Value::Bool(true)),
                ])),
            )])));
            stages.push(Value::Map(Document::from([(
                "$group".to_string(),
                Value::Map(Document::from([
                    ("_id".to_string(), Value::Null),
                    ("values".to_string(), Value::Map(Document::from([("$addToSet".to_string(), Value::Text(format!("${key}")))]))),
                ])),
            )])));
            let r = run(ctx, req(vec![("aggregate", Value::Text(coll)), ("pipeline", Value::Array(stages))])).await?;
            let values = docs_of(&r).first().and_then(|d| d.as_map()).and_then(|m| m.get("values")).and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let values: Vec<Value> = values.into_iter().filter(|v| !v.is_null()).collect();
            ok_doc(vec![("values", Value::Array(values))])
        }
        "createindexes" => {
            let coll = coll_name(cmd, name)?;
            let before = run(ctx, req(vec![("listIndexes", Value::Text(coll.clone()))]))
                .await
                .map(|r| r.get("indexes").and_then(|i| i.as_array()).map(|a| a.len()).unwrap_or(0))
                .unwrap_or(0) as i64
                + 1;
            let specs = cmd.get("indexes").and_then(|i| i.as_array()).cloned().unwrap_or_default();
            for spec in specs {
                let Some(sm) = spec.as_map() else { continue };
                let mut index = Document::new();
                if let Some(k) = sm.get("key") {
                    index.insert("keys".into(), k.clone());
                }
                for f in ["name", "unique", "sparse"] {
                    if let Some(v) = sm.get(f) {
                        index.insert(f.into(), v.clone());
                    }
                }
                run(ctx, req(vec![("createIndex", Value::Text(coll.clone())), ("index", Value::Map(index))])).await?;
            }
            let after =
                run(ctx, req(vec![("listIndexes", Value::Text(coll.clone()))])).await?.get("indexes").and_then(|i| i.as_array()).map(|a| a.len()).unwrap_or(0)
                    as i64
                    + 1;
            ok_doc(vec![
                ("numIndexesBefore", Value::Int(before)),
                ("numIndexesAfter", Value::Int(after)),
                ("createdCollectionAutomatically", Value::Bool(false)),
            ])
        }
        "listindexes" => {
            let coll = coll_name(cmd, name)?;
            let r = run(ctx, req(vec![("listIndexes", Value::Text(coll.clone()))])).await?;
            let mut docs = vec![id_index()];
            docs.extend(r.get("indexes").and_then(|i| i.as_array()).cloned().unwrap_or_default().iter().map(index_doc));
            cursor(cmd, &coll, docs, "firstBatch")
        }
        "dropindexes" => {
            let coll = coll_name(cmd, name)?;
            let r = run(ctx, req(vec![("listIndexes", Value::Text(coll.clone()))])).await?;
            let existing: Vec<String> = r.get("indexes").and_then(|i| i.as_array()).cloned().unwrap_or_default().iter().map(|ix| index_key_doc(ix).1).collect();
            let targets: Vec<String> = match cmd.get("index") {
                Some(Value::Text(s)) if s == "*" => existing.clone(),
                Some(Value::Text(s)) => vec![s.clone()],
                Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect(),
                Some(Value::Map(key)) => {
                    // match by key document
                    let want: Vec<&String> = key.keys().collect();
                    r.get("indexes")
                        .and_then(|i| i.as_array())
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .filter(|ix| index_key_doc(ix).0.keys().collect::<Vec<_>>() == want)
                        .map(|ix| index_key_doc(ix).1)
                        .collect()
                }
                _ => return Err(error_doc("dropIndexes needs 'index'", 2, "BadValue")),
            };
            for t in &targets {
                if t == "_id_" {
                    continue;
                }
                run(ctx, req(vec![("dropIndex", Value::Text(coll.clone())), ("name", Value::Text(t.clone()))])).await?;
            }
            ok_doc(vec![("nIndexesWas", Value::Int(existing.len() as i64 + 1))])
        }
        "listcollections" => {
            let r = run(ctx, req(vec![("listCollections", Value::Bool(true))])).await?;
            let filter_name = cmd.get("filter").and_then(|f| f.as_map()).and_then(|f| f.get("name")).and_then(|n| n.as_str()).map(|s| s.to_string());
            let name_only = cmd.get("nameOnly").map(|n| n.truthy()).unwrap_or(false);
            let docs: Vec<Value> = r
                .get("collections")
                .and_then(|c| c.as_array())
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter_map(|c| c.as_map())
                .filter(|c| {
                    filter_name.as_ref().map(|n| c.get("collection").or_else(|| c.get("name")).and_then(|x| x.as_str()) == Some(n.as_str())).unwrap_or(true)
                })
                .map(|c| {
                    let mut d = Document::new();
                    d.insert("name".into(), c.get("collection").or_else(|| c.get("name")).cloned().unwrap_or(Value::Null));
                    d.insert("type".into(), Value::Text("collection".into()));
                    if !name_only {
                        d.insert("options".into(), Value::Map(Document::new()));
                        d.insert("info".into(), Value::Map(Document::from([("readOnly".to_string(), Value::Bool(ctx.engine.is_read_only()))])));
                        d.insert("idIndex".into(), id_index());
                    }
                    Value::Map(d)
                })
                .collect();
            cursor(cmd, "$cmd.listCollections", docs, "firstBatch")
        }
        "create" => {
            let coll = coll_name(cmd, name)?;
            let mut options = Document::new();
            if let Some(Value::Map(v)) = cmd.get("validator") {
                if let Some(schema) = v.get("$jsonSchema") {
                    options.insert("validation".into(), schema.clone());
                }
            }
            if let Some(Value::Map(o)) = cmd.get("mmdb") {
                for (k, v) in o {
                    options.insert(k.clone(), v.clone());
                }
            }
            match run(ctx, req(vec![("createCollection", Value::Text(coll)), ("options", Value::Map(options))])).await {
                Ok(_) => ok_doc(vec![]),
                Err(e) if e.get("code") == Some(&Value::Int(48)) => return Err(e),
                Err(e) => return Err(e),
            }
        }
        "drop" => {
            let coll = coll_name(cmd, name)?;
            match run(ctx, req(vec![("dropCollection", Value::Text(coll.clone()))])).await {
                Ok(_) => ok_doc(vec![("ns", ns(cmd, &coll)), ("nIndexesWas", Value::Int(1))]),
                Err(e) => return Err(e),
            }
        }
        "dropdatabase" => {
            let db = mmdb_db(&db_name(cmd));
            run(ctx, req(vec![("dropDatabase", Value::Text(db))])).await?;
            ok_doc(vec![("dropped", Value::Text(db_name(cmd)))])
        }
        "explain" => {
            let inner = cmd.get("explain").and_then(|e| e.as_map()).cloned().ok_or_else(|| error_doc("explain needs a command document", 2, "BadValue"))?;
            let inner_name = inner.keys().next().cloned().unwrap_or_default();
            let coll = inner.get(&inner_name).and_then(|c| c.as_str()).unwrap_or("").to_string();
            let mut fields = vec![("explain", Value::Bool(true))];
            match inner_name.as_str() {
                "find" => {
                    fields.push(("find", Value::Text(coll)));
                    fields.push(("filter", inner.get("filter").cloned().unwrap_or(Value::Map(Document::new()))));
                }
                "aggregate" => {
                    fields.push(("aggregate", Value::Text(coll)));
                    fields.push(("pipeline", inner.get("pipeline").cloned().unwrap_or(Value::Array(vec![]))));
                }
                "count" => {
                    fields.push(("count", Value::Text(coll)));
                    fields.push(("filter", inner.get("query").cloned().unwrap_or(Value::Map(Document::new()))));
                }
                other => return Err(error_doc(&format!("cannot explain {other}"), 115, "CommandNotSupported")),
            }
            let r = run(ctx, req(fields)).await?;
            ok_doc(vec![("queryPlanner", Value::Map(r))])
        }
        "findandmodify" => {
            let coll = coll_name(cmd, name)?;
            let query = cmd.get("query").cloned().unwrap_or(Value::Map(Document::new()));
            if cmd.get("remove").map(|r| r.truthy()).unwrap_or(false) {
                let before = run(ctx, req(vec![("findOne", Value::Text(coll.clone())), ("filter", query.clone())])).await?;
                let doc = before.get("doc").cloned().unwrap_or(Value::Null);
                run(ctx, req(vec![("delete", Value::Text(coll)), ("filter", query), ("multi", Value::Bool(false))])).await?;
                return Ok(ok_doc(vec![("value", doc), ("lastErrorObject", Value::Map(Document::from([("n".to_string(), Value::Int(1))])))]));
            }
            let update = cmd.get("update").cloned().ok_or_else(|| error_doc("findAndModify needs 'update' or 'remove'", 2, "BadValue"))?;
            let new = cmd.get("new").map(|n| n.truthy()).unwrap_or(false);
            let upsert = cmd.get("upsert").map(|n| n.truthy()).unwrap_or(false);
            let before = if new {
                None
            } else {
                Some(run(ctx, req(vec![("findOne", Value::Text(coll.clone())), ("filter", query.clone())])).await?.get("doc").cloned().unwrap_or(Value::Null))
            };
            let r = run(
                ctx,
                req(vec![
                    ("update", Value::Text(coll.clone())),
                    ("filter", query),
                    ("patch", update),
                    ("multi", Value::Bool(false)),
                    ("upsert", Value::Bool(upsert)),
                    ("returnDocs", Value::Bool(true)),
                ]),
            )
            .await?;
            let after = docs_of(&r).into_iter().next().unwrap_or(Value::Null);
            let value = if new { after } else { before.unwrap_or(Value::Null) };
            let mut leo = Document::new();
            leo.insert("n".into(), Value::Int(r.get("matched").and_then(|v| v.as_i64()).unwrap_or(0) + r.get("upsertedId").map(|_| 1).unwrap_or(0)));
            leo.insert("updatedExisting".into(), Value::Bool(r.get("matched").and_then(|v| v.as_i64()).unwrap_or(0) > 0));
            if let Some(id) = r.get("upsertedId") {
                leo.insert("upserted".into(), id.clone());
            }
            ok_doc(vec![("value", value), ("lastErrorObject", Value::Map(leo))])
        }
        "validate" => {
            let coll = coll_name(cmd, name)?;
            let c = run(ctx, req(vec![("count", Value::Text(coll.clone()))])).await?;
            ok_doc(vec![
                ("ns", ns(cmd, &coll)),
                ("nrecords", c.get("count").cloned().unwrap_or(Value::Int(0))),
                ("valid", Value::Bool(true)),
                ("errors", Value::Array(vec![])),
            ])
        }
        "serverstatus" => {
            let stats = run(ctx, req(vec![("stats", Value::Bool(true))])).await?;
            ok_doc(vec![
                ("host", Value::Text("mmdb".into())),
                ("version", Value::Text(VERSION.into())),
                ("process", Value::Text("mmdb".into())),
                ("uptime", Value::Int(0)),
                ("localTime", Value::Timestamp(time::now_nanos())),
                ("mmdb", Value::Map(stats)),
            ])
        }
        "currentop" => ok_doc(vec![("inprog", Value::Array(vec![]))]),
        _ => error_doc(&format!("no such command: '{name}'"), 59, "CommandNotFound"),
    })
}
