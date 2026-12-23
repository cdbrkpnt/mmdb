//! `mmdb`: the command-line entry point. Serve a store, talk to a store or
//! a server from a JSON shell, verify, back up, export/import, and sync
//! mergeable collections with a remote peer.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use clap::{Parser, Subcommand};
use mmdb_core::crdt::{clock_to_value, Clock, Op};
use mmdb_core::sync::{clock_of, ops_from_value, ops_to_value, sync_with, SyncPeer};
use mmdb_core::{Engine, EngineOptions, Value};
use mmdb_kernel::StoreOptions;
use mmdb_types::json;

#[derive(Parser)]
#[command(name = "mmdb", version, about = "mmdb: a lightweight multi-model NoSQL database")]
struct Cli {
    /// Memtable size in MiB.
    #[arg(long, global = true, default_value_t = 64)]
    memtable_mb: usize,
    /// Block cache size in MiB.
    #[arg(long, global = true, default_value_t = 128)]
    cache_mb: usize,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Serve a store over HTTP.
    Serve {
        store: PathBuf,
        #[arg(long, default_value = "127.0.0.1:7777")]
        listen: String,
        /// Require `Authorization: Bearer <token>` on every request.
        #[arg(long)]
        token: Option<String>,
        /// Role-based access control config (JSON: tokens, roles, document policies).
        #[arg(long)]
        auth_file: Option<PathBuf>,
        /// Also speak the MongoDB wire protocol on this address (e.g. 127.0.0.1:27017).
        #[arg(long)]
        mongo_listen: Option<String>,
        /// SCRAM-SHA-256 users for the MongoDB listener: name:password,name2:password2.
        #[arg(long)]
        mongo_users: Option<String>,
        /// Do not serve the embedded web UI under /ui/.
        #[arg(long, default_value_t = false)]
        no_ui: bool,
        /// Run WASM and webhook triggers in the background.
        #[arg(long, default_value_t = true)]
        triggers: bool,
        /// Disable the in-database AI (ask, embeddings, memory). Providers come from the environment:
        /// Anthropic credentials for `ask`, VOYAGE_API_KEY or MMDB_EMBED_URL for embeddings, else a local embedder.
        #[arg(long)]
        no_ai: bool,
        /// Disable the MCP endpoint at /mcp.
        #[arg(long)]
        no_mcp: bool,
        /// Raft: this node's id (1-based). Enables replication together with --raft-listen and --raft-peers.
        #[arg(long)]
        raft_id: Option<u64>,
        /// Raft: address this node listens on for peers.
        #[arg(long)]
        raft_listen: Option<String>,
        /// Raft: peers as id=host:port, comma separated (exclude this node).
        #[arg(long)]
        raft_peers: Option<String>,
    },
    /// Manage console/API accounts directly in a store (server must be stopped): lockout recovery and scripting.
    Users {
        /// Store directory.
        store: PathBuf,
        #[command(subcommand)]
        action: UsersAction,
    },
    /// Speak the Model Context Protocol over stdio for a local store, or forward to a server's /mcp.
    Mcp {
        /// Local store directory or http(s) URL of a running server.
        target: String,
        /// Expose only read-only tools.
        #[arg(long)]
        readonly: bool,
        #[arg(long)]
        token: Option<String>,
    },
    /// Run a sharding router in front of several mmdb servers (documents placed by hash of _id).
    Router {
        /// Backend servers, e.g. http://10.0.0.1:7777,http://10.0.0.2:7777
        #[arg(long, value_delimiter = ',')]
        shards: Vec<String>,
        #[arg(long, default_value = "127.0.0.1:7700")]
        listen: String,
        /// Bearer token required by clients and forwarded to the shards.
        #[arg(long)]
        token: Option<String>,
    },
    /// Restore a backup to a new store, optionally at a point in time.
    Restore {
        backup: PathBuf,
        dest: PathBuf,
        /// RFC 3339 instant; only state committed at or before it is restored.
        #[arg(long)]
        until: Option<String>,
    },
    /// Interactive JSON shell against a local store or an http(s) URL.
    Shell {
        target: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Execute one request document against a local store or URL.
    Exec {
        target: String,
        request: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Verify every checksum in a store.
    Verify { store: PathBuf },
    /// Print store statistics.
    Stats { store: PathBuf },
    /// Write a consistent backup of a store to a directory.
    Backup { store: PathBuf, dest: PathBuf },
    /// Export a collection as JSON Lines.
    Export {
        store: PathBuf,
        collection: String,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Import JSON Lines (or a JSON array) into a collection.
    Import { store: PathBuf, collection: String, file: PathBuf },
    /// Sync mergeable collections with a remote server, both ways.
    Sync {
        store: PathBuf,
        #[arg(long)]
        remote: String,
        /// Comma-separated collection names (default: all mergeable).
        #[arg(long)]
        collections: Option<String>,
        /// Repeat every N seconds.
        #[arg(long = "loop")]
        every: Option<u64>,
        #[arg(long)]
        token: Option<String>,
        #[arg(long, default_value_t = 500)]
        batch: usize,
    },
    /// Run TTL sweep and log trimming now.
    Maintenance { store: PathBuf },
}

fn open(path: &Path, cli_mem: usize, cli_cache: usize) -> Result<Engine> {
    let opts =
        EngineOptions { store: StoreOptions { memtable_bytes: cli_mem << 20, cache_bytes: cli_cache << 20, ..Default::default() }, ..Default::default() };
    Engine::open(path, opts).with_context(|| format!("opening store {}", path.display()))
}

/// Where a request goes: an in-process engine or a remote server.
#[allow(clippy::large_enum_variant)]
enum Target {
    Local(Engine),
    Remote { url: String, token: Option<String> },
}

impl Target {
    fn open(target: &str, token: Option<String>, mem: usize, cache: usize) -> Result<Target> {
        if target.starts_with("http://") || target.starts_with("https://") {
            Ok(Target::Remote { url: target.trim_end_matches('/').to_string(), token })
        } else {
            Ok(Target::Local(open(Path::new(target), mem, cache)?))
        }
    }

    fn execute(&self, req: &Value) -> Result<Value> {
        match self {
            Target::Local(e) => Ok(mmdb_core::request::execute(e, req)?),
            Target::Remote { url, token } => {
                let body = json::to_json(req);
                let r = http_post(&format!("{url}/v1/db"), token.as_deref(), &body)?;
                Ok(json::from_json(&r)?)
            }
        }
    }
}

fn http_request(method: &str, url: &str, token: Option<&str>, body: Option<&serde_json::Value>) -> Result<serde_json::Value> {
    let mut req = ureq::request(method, url).set("Accept", "application/json");
    if let Some(t) = token {
        req = req.set("Authorization", &format!("Bearer {t}"));
    }
    let resp = match body {
        Some(b) => req.send_json(b),
        None => req.call(),
    };
    match resp {
        Ok(r) => Ok(r.into_json().context("decoding JSON response")?),
        Err(ureq::Error::Status(code, r)) => {
            let text = r.into_string().unwrap_or_default();
            let msg = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.get("message")).and_then(|m| m.as_str()).map(|s| s.to_string()))
                .unwrap_or(text);
            Err(anyhow!("HTTP {code}: {msg}"))
        }
        Err(e) => Err(anyhow!("request failed: {e}")),
    }
}

fn http_post(url: &str, token: Option<&str>, body: &serde_json::Value) -> Result<serde_json::Value> {
    http_request("POST", url, token, Some(body))
}

/// A remote mmdb server as a sync peer, over the `/v1/sync/*` routes.
struct HttpPeer {
    url: String,
    token: Option<String>,
}

impl HttpPeer {
    fn err(e: anyhow::Error) -> mmdb_core::EngineError {
        mmdb_core::EngineError::Other(e.to_string())
    }
    fn to_value(j: serde_json::Value) -> mmdb_core::Result<Value> {
        Ok(json::from_json(&j)?)
    }
}

impl SyncPeer for HttpPeer {
    fn clock(&self) -> mmdb_core::Result<Clock> {
        let j = http_request("GET", &format!("{}/v1/sync/clock", self.url), self.token.as_deref(), None).map_err(Self::err)?;
        let v = Self::to_value(j)?;
        let clock = v.as_map().and_then(|m| m.get("clock")).cloned().unwrap_or(v);
        Ok(clock_of(&clock))
    }

    fn pull(&self, since: &Clock, collections: Option<&[String]>, limit: usize) -> mmdb_core::Result<Vec<Op>> {
        let mut body = serde_json::Map::new();
        body.insert("since".into(), json::to_json(&clock_to_value(since)));
        if let Some(c) = collections {
            body.insert("collections".into(), serde_json::Value::Array(c.iter().map(|s| serde_json::Value::String(s.clone())).collect()));
        }
        body.insert("limit".into(), serde_json::Value::from(limit as u64));
        let j = http_post(&format!("{}/v1/sync/pull", self.url), self.token.as_deref(), &serde_json::Value::Object(body)).map_err(Self::err)?;
        let v = Self::to_value(j)?;
        let ops = v.as_map().and_then(|m| m.get("ops")).cloned().unwrap_or(Value::Array(vec![]));
        ops_from_value(&ops)
    }

    fn push(&self, ops: &[Op]) -> mmdb_core::Result<Clock> {
        let body = serde_json::json!({ "ops": json::to_json(&ops_to_value(ops)) });
        let j = http_post(&format!("{}/v1/sync/push", self.url), self.token.as_deref(), &body).map_err(Self::err)?;
        let v = Self::to_value(j)?;
        let clock = v.as_map().and_then(|m| m.get("clock")).cloned().unwrap_or(Value::Map(Default::default()));
        Ok(clock_of(&clock))
    }
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(&json::to_json(v)).unwrap_or_else(|_| json::to_string(v))
}

fn parse_request(line: &str) -> Result<Value> {
    json::parse(line).map_err(|e| anyhow!("invalid request JSON: {e}"))
}

const SHELL_HELP: &str = r#"Each line is a request document, e.g.
  {"insert": "users", "docs": [{"name": "Ada"}]}
  {"find": "users", "filter": {"name": "Ada"}}
  {"aggregate": "users", "pipeline": [{"$group": {"_id": null, "n": {"$count": {}}}}]}
  {"listCollections": true}   {"stats": true}   {"ping": true}
Commands: .help  .quit"#;

fn shell(target: Target) -> Result<()> {
    println!("mmdb shell. Type .help for help, .quit to exit.");
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    loop {
        print!("mmdb> ");
        out.flush()?;
        let mut line = String::new();
        if stdin.lock().read_line(&mut line)? == 0 {
            break;
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match line {
            ".quit" | ".exit" | "quit" | "exit" => break,
            ".help" | "help" => {
                println!("{SHELL_HELP}");
                continue;
            }
            _ => {}
        }
        match parse_request(line).and_then(|r| target.execute(&r)) {
            Ok(v) => println!("{}", pretty(&v)),
            Err(e) => eprintln!("error: {e}"),
        }
    }
    Ok(())
}

fn export(engine: &Engine, coll: &str, out: Option<PathBuf>) -> Result<u64> {
    let mut w: Box<dyn Write> = match out {
        Some(p) => Box::new(std::io::BufWriter::new(std::fs::File::create(&p).with_context(|| format!("creating {}", p.display()))?)),
        None => Box::new(std::io::BufWriter::new(std::io::stdout())),
    };
    let mut last: Option<Value> = None;
    let mut n = 0u64;
    loop {
        let mut filter = mmdb_types::Document::new();
        if let Some(l) = &last {
            filter.insert("_id".into(), Value::Map(mmdb_types::doc! {"$gt" => l.clone()}));
        }
        let req = Value::Map(mmdb_types::doc! {
            "find" => coll,
            "filter" => Value::Map(filter),
            "sort" => Value::Map(mmdb_types::doc! {"_id" => 1i64}),
            "limit" => 1000i64
        });
        let res = mmdb_core::request::execute(engine, &req)?;
        let docs = res.as_map().and_then(|m| m.get("docs")).and_then(|d| d.as_array()).cloned().unwrap_or_default();
        if docs.is_empty() {
            break;
        }
        for d in &docs {
            writeln!(w, "{}", json::to_string(d))?;
            n += 1;
            last = d.as_map().and_then(|m| m.get("_id")).cloned();
        }
        if last.is_none() {
            break;
        }
    }
    w.flush()?;
    Ok(n)
}

fn import(engine: &Engine, coll: &str, file: &Path) -> Result<u64> {
    let text = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let trimmed = text.trim_start();
    let mut docs: Vec<Value> = Vec::new();
    if trimmed.starts_with('[') {
        docs = json::parse(trimmed)?.as_array().cloned().ok_or_else(|| anyhow!("expected a JSON array"))?;
    } else {
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            docs.push(json::parse(line).with_context(|| format!("line {}", i + 1))?);
        }
    }
    let mut n = 0u64;
    for chunk in docs.chunks(1000) {
        let req = Value::Map(mmdb_types::doc! {"insert" => coll, "docs" => Value::Array(chunk.to_vec())});
        let res = mmdb_core::request::execute(engine, &req)?;
        n += res.as_map().and_then(|m| m.get("inserted")).and_then(|v| v.as_i64()).unwrap_or(chunk.len() as i64) as u64;
    }
    Ok(n)
}

#[derive(Subcommand)]
enum UsersAction {
    /// List accounts and roles.
    List,
    /// Create an account. The password is read from MMDB_PASSWORD or prompted on the terminal.
    Add {
        name: String,
        /// Roles: admin, writer, reader (repeatable).
        #[arg(long, default_values_t = vec!["reader".to_string()])]
        roles: Vec<String>,
    },
    /// Set a new password (from MMDB_PASSWORD or a prompt) and/or roles.
    Set {
        name: String,
        #[arg(long)]
        roles: Vec<String>,
        /// Change the password.
        #[arg(long)]
        password: bool,
    },
    /// Delete an account (the last admin cannot be deleted).
    Remove { name: String },
}

fn read_password(prompt: &str) -> Result<String> {
    if let Ok(p) = std::env::var("MMDB_PASSWORD") {
        if !p.is_empty() {
            return Ok(p);
        }
    }
    eprint!("{prompt}: ");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let p = line.trim_end_matches(['\r', '\n']).to_string();
    if p.len() < 8 {
        return Err(anyhow!("password must be at least 8 characters"));
    }
    Ok(p)
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let (mem, cache) = (cli.memtable_mb, cli.cache_mb);
    match cli.cmd {
        Cmd::Serve { store, listen, token, auth_file, mongo_listen, mongo_users, no_ui, triggers, no_ai, no_mcp, raft_id, raft_listen, raft_peers } => {
            let engine = Arc::new(open(&store, mem, cache)?);
            let addr: std::net::SocketAddr = listen.parse().with_context(|| format!("bad listen address {listen}"))?;
            let auth = auth_file.map(|p| mmdb_server::AuthConfig::from_file(&p).with_context(|| format!("reading auth file {}", p.display()))).transpose()?;
            let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
            let mut leader_hint: Option<Arc<dyn Fn() -> Option<String> + Send + Sync>> = None;
            let mut cluster_status: Option<mmdb_server::ClusterStatus> = None;
            if let Some(id) = raft_id {
                let rl: std::net::SocketAddr =
                    raft_listen.as_deref().ok_or_else(|| anyhow!("--raft-listen is required with --raft-id"))?.parse().context("bad --raft-listen")?;
                let mut peers = Vec::new();
                for p in raft_peers.as_deref().unwrap_or("").split(',').filter(|s| !s.trim().is_empty()) {
                    let (pid, paddr) = p.split_once('=').ok_or_else(|| anyhow!("--raft-peers entries must be id=host:port, got {p}"))?;
                    peers.push((pid.trim().parse::<u64>().context("peer id")?, paddr.trim().parse::<std::net::SocketAddr>().context("peer address")?));
                }
                let cfg = mmdb_repl::RaftConfig { node_id: id, listen: rl, peers, data_dir: store.clone(), ..Default::default() };
                let handle = rt.block_on(mmdb_repl::start(engine.clone(), cfg))?;
                eprintln!("mmdb raft node {id} on {rl}");
                let h = Arc::new(handle);
                let h2 = h.clone();
                leader_hint = Some(Arc::new(move || h2.leader().map(|(id, a)| format!("{id}@{a}"))));
                let h3 = h.clone();
                cluster_status = Some(Arc::new(move || h3.info()));
                std::mem::forget(h); // lives for the process
            }
            if triggers {
                let _stop = mmdb_core::wasm::start_trigger_runner(engine.clone());
            }
            if !no_ai {
                let summary = mmdb_ai::install(&engine);
                match &summary.ask {
                    Some(model) => eprintln!(
                        "mmdb ai: ask via {model} (providers: {}); embeddings {} ({} dims)",
                        summary.ask_providers.join(", "),
                        summary.embed,
                        summary.dims
                    ),
                    None => eprintln!(
                        "mmdb ai: ask unavailable ({}); embeddings {} ({} dims)",
                        summary.ask_error.clone().unwrap_or_else(|| "no language-model provider configured".into()),
                        summary.embed,
                        summary.dims
                    ),
                }
                let _stop = mmdb_core::ai::start_embedding_runner(engine.clone());
            }
            if let Some(m) = mongo_listen {
                let maddr: std::net::SocketAddr = m.parse().with_context(|| format!("bad --mongo-listen {m}"))?;
                let e2 = engine.clone();
                let auth = mongo_users.as_deref().map(|u| mmdb_mongo::MongoAuth {
                    users: u
                        .split(',')
                        .filter(|s| !s.trim().is_empty())
                        .filter_map(|s| s.split_once(':').map(|(n, p)| (n.trim().to_string(), p.to_string())))
                        .collect(),
                });
                rt.spawn(async move {
                    if let Err(e) = mmdb_mongo::serve_mongo(e2, maddr, auth).await {
                        eprintln!("mmdb: mongo listener failed: {e:#}");
                    }
                });
                eprintln!("mmdb speaking MongoDB wire protocol on mongodb://{maddr}");
            }
            if !no_ui {
                eprintln!("mmdb web UI on http://{addr}/ui/");
            }
            eprintln!("mmdb serving {} on http://{addr}", store.display());
            rt.block_on(mmdb_server::serve(
                engine,
                addr,
                mmdb_server::ServerOptions {
                    token,
                    auth,
                    leader_hint,
                    cluster_status,
                    ui: Some(!no_ui),
                    mcp: Some(!no_mcp),
                    ai_admin: Some(!no_ai),
                    ..Default::default()
                },
            ))?;
        }
        Cmd::Users { store, action } => {
            let engine = open(&store, mem, cache)?;
            let print = |u: &mmdb_server::users::UserInfo| println!("{:<24} {}", u.name, u.roles.join(","));
            match action {
                UsersAction::List => {
                    for u in mmdb_server::users::list(&engine)? {
                        print(&u);
                    }
                }
                UsersAction::Add { name, roles } => {
                    let pw = read_password(&format!("password for {name}"))?;
                    print(&mmdb_server::users::create(&engine, &name, &pw, &roles)?);
                }
                UsersAction::Set { name, roles, password } => {
                    let pw = if password { Some(read_password(&format!("new password for {name}"))?) } else { None };
                    let roles = if roles.is_empty() { None } else { Some(roles) };
                    print(&mmdb_server::users::update(&engine, &name, pw.as_deref(), roles.as_deref())?);
                }
                UsersAction::Remove { name } => {
                    mmdb_server::users::delete(&engine, &name)?;
                    println!("removed {name}");
                }
            }
            engine.flush()?;
        }
        Cmd::Mcp { target, readonly, token } => {
            if target.starts_with("http://") || target.starts_with("https://") {
                // forward newline-delimited JSON-RPC from stdin to the server's /mcp
                let url = format!("{}/mcp", target.trim_end_matches('/'));
                let stdin = std::io::stdin();
                let mut line = String::new();
                loop {
                    line.clear();
                    if stdin.read_line(&mut line)? == 0 {
                        break;
                    }
                    if line.trim().is_empty() {
                        continue;
                    }
                    let mut req = ureq::post(&url).set("content-type", "application/json");
                    if let Some(t) = &token {
                        req = req.set("authorization", &format!("Bearer {t}"));
                    }
                    match req.send_string(line.trim()) {
                        Ok(resp) => {
                            if resp.status() != 202 {
                                println!("{}", resp.into_string()?);
                            }
                        }
                        Err(ureq::Error::Status(code, resp)) => println!(
                            "{}",
                            resp.into_string()
                                .unwrap_or_else(|_| format!("{{\"jsonrpc\":\"2.0\",\"error\":{{\"code\":-32000,\"message\":\"http {code}\"}},\"id\":null}}"))
                        ),
                        Err(e) => eprintln!("mmdb mcp: {e}"),
                    }
                }
            } else {
                let engine = Arc::new(open(std::path::Path::new(&target), mem, cache)?);
                let _ = mmdb_ai::install(&engine);
                mmdb_mcp::run_stdio(engine, readonly)?;
            }
        }
        Cmd::Router { shards, listen, token } => {
            if shards.is_empty() {
                return Err(anyhow!("--shards needs at least one backend URL"));
            }
            let addr: std::net::SocketAddr = listen.parse().with_context(|| format!("bad listen address {listen}"))?;
            let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
            eprintln!("mmdb router on http://{addr} over {} shard(s)", shards.len());
            rt.block_on(mmdb_router::serve_router(mmdb_router::RouterConfig { shards, token, listen: addr }))?;
        }
        Cmd::Restore { backup, dest, until } => {
            let until_label = until.clone().unwrap_or_else(|| "latest".into());
            let until_ts = match until {
                Some(s) => mmdb_types::hlc::at_or_before_nanos(mmdb_types::time::parse_rfc3339(&s).with_context(|| format!("bad --until {s}"))?),
                None => u64::MAX,
            };
            let opts = mmdb_kernel::StoreOptions { memtable_bytes: mem << 20, cache_bytes: cache << 20, ..Default::default() };
            mmdb_kernel::Store::restore_to(&backup, &dest, until_ts, opts)?;
            let engine = open(&dest, mem, cache)?;
            engine.reload_catalog()?;
            println!("restored {} -> {} (until {})", backup.display(), dest.display(), until_label);
        }
        Cmd::Shell { target, token } => shell(Target::open(&target, token, mem, cache)?)?,
        Cmd::Exec { target, request, token } => {
            let t = Target::open(&target, token, mem, cache)?;
            let v = t.execute(&parse_request(&request)?)?;
            println!("{}", pretty(&v));
        }
        Cmd::Verify { store } => {
            let engine = open(&store, mem, cache)?;
            let report = engine.verify()?;
            let failed = report.iter().filter(|l| l.contains("FAILED")).count();
            for l in &report {
                println!("{l}");
            }
            if failed > 0 {
                return Err(anyhow!("{failed} check(s) failed"));
            }
            println!("ok: {} item(s) verified", report.len());
        }
        Cmd::Stats { store } => {
            let engine = open(&store, mem, cache)?;
            println!("{}", pretty(&engine.stats()));
        }
        Cmd::Backup { store, dest } => {
            let engine = open(&store, mem, cache)?;
            engine.backup_to(&dest)?;
            println!("backup written to {}", dest.display());
        }
        Cmd::Export { store, collection, out } => {
            let engine = open(&store, mem, cache)?;
            let n = export(&engine, &collection, out)?;
            eprintln!("exported {n} document(s)");
        }
        Cmd::Import { store, collection, file } => {
            let engine = open(&store, mem, cache)?;
            let n = import(&engine, &collection, &file)?;
            println!("imported {n} document(s) into {collection}");
        }
        Cmd::Sync { store, remote, collections, every, token, batch } => {
            let engine = open(&store, mem, cache)?;
            let peer = HttpPeer { url: remote.trim_end_matches('/').to_string(), token };
            let colls: Option<Vec<String>> = collections.map(|c| c.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect());
            loop {
                match sync_with(&engine, &peer, colls.as_deref(), batch) {
                    Ok(r) => println!("sync: pushed {} pulled {} in {} round(s)", r.pushed, r.pulled, r.rounds),
                    Err(e) => eprintln!("sync error: {e}"),
                }
                match every {
                    Some(secs) => std::thread::sleep(std::time::Duration::from_secs(secs.max(1))),
                    None => break,
                }
            }
        }
        Cmd::Maintenance { store } => {
            let engine = open(&store, mem, cache)?;
            println!("{}", pretty(&engine.maintenance()?));
        }
    }
    Ok(())
}
