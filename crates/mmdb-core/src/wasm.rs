//! WebAssembly functions: compute next to the data, inside a sandbox.
//!
//! A function is a WebAssembly module stored as a blob and registered in
//! the catalog under its name. ABI (documented in docs/API.md):
//!
//! * export `memory`
//! * export `alloc(len: i32) -> i32` returning a pointer to `len` bytes
//! * export `run(ptr: i32, len: i32) -> i64` taking UTF-8 extended-JSON
//!   input and returning `(out_ptr << 32) | out_len` of UTF-8 JSON output
//!
//! Every call runs in a fresh store with a fuel budget and a memory limit,
//! so a buggy or hostile module can only fail its own call. Compiled
//! modules are cached by content hash.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use mmdb_types::{json, time, Document, Value};
use wasmi::{Config, Engine as WEngine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

use crate::engine::Engine;
use crate::error::{EngineError, Result};
use crate::keys;

pub const DEFAULT_FUEL: u64 = 50_000_000;
pub const DEFAULT_MEMORY_BYTES: usize = 64 << 20;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FunctionMeta {
    pub name: String,
    pub hash: String,
    pub len: u64,
    #[serde(default)]
    pub fuel: Option<u64>,
    #[serde(default)]
    pub memory_bytes: Option<usize>,
    pub created_ns: i64,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct TriggerMeta {
    pub name: String,
    pub collection: String,
    /// WASM function to call (one of `function` or `webhook` is set).
    #[serde(default)]
    pub function: Option<String>,
    /// HTTP(S) URL that receives the change as JSON by POST.
    #[serde(default)]
    pub webhook: Option<String>,
    /// Subset of "insert", "update", "delete". Empty means all.
    #[serde(default)]
    pub on: Vec<String>,
    pub created_ns: i64,
}

pub struct Compiled {
    engine: WEngine,
    module: Module,
}

fn cache() -> &'static Mutex<HashMap<String, Arc<Compiled>>> {
    static C: OnceLock<Mutex<HashMap<String, Arc<Compiled>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn compile(hash: &str, bytes: &[u8]) -> Result<Arc<Compiled>> {
    if let Some(c) = cache().lock().unwrap().get(hash) {
        return Ok(c.clone());
    }
    let mut config = Config::default();
    config.consume_fuel(true);
    let engine = WEngine::new(&config);
    let module = Module::new(&engine, bytes).map_err(|e| EngineError::bad(format!("invalid wasm module: {e}")))?;
    let c = Arc::new(Compiled { engine, module });
    let mut g = cache().lock().unwrap();
    if g.len() > 64 {
        g.clear();
    }
    g.insert(hash.to_string(), c.clone());
    Ok(c)
}

struct HostState {
    limits: StoreLimits,
}

/// Run a compiled module on one input, returning its JSON output.
pub fn invoke(compiled: &Compiled, input: &[u8], fuel: u64, memory_bytes: usize) -> Result<Vec<u8>> {
    let limits = StoreLimitsBuilder::new().memory_size(memory_bytes).build();
    let mut store = Store::new(&compiled.engine, HostState { limits });
    store.limiter(|s| &mut s.limits);
    store.set_fuel(fuel).map_err(|e| EngineError::Other(format!("fuel: {e}")))?;
    let linker: Linker<HostState> = Linker::new(&compiled.engine);
    let instance =
        linker.instantiate(&mut store, &compiled.module).and_then(|i| i.start(&mut store)).map_err(|e| EngineError::bad(format!("wasm instantiate: {e}")))?;
    let memory = instance.get_memory(&store, "memory").ok_or_else(|| EngineError::bad("wasm module must export `memory`"))?;
    let alloc =
        instance.get_typed_func::<i32, i32>(&store, "alloc").map_err(|e| EngineError::bad(format!("wasm module must export `alloc(i32) -> i32`: {e}")))?;
    let run = instance
        .get_typed_func::<(i32, i32), i64>(&store, "run")
        .map_err(|e| EngineError::bad(format!("wasm module must export `run(i32, i32) -> i64`: {e}")))?;
    let trap = |e: wasmi::Error| -> EngineError {
        let msg = e.to_string();
        if msg.contains("fuel") {
            EngineError::Other("wasm function exceeded its fuel budget".into())
        } else {
            EngineError::Other(format!("wasm trap: {msg}"))
        }
    };
    let ptr = alloc.call(&mut store, input.len() as i32).map_err(trap)?;
    if ptr < 0 {
        return Err(EngineError::Other("wasm alloc failed".into()));
    }
    memory.write(&mut store, ptr as usize, input).map_err(|e| EngineError::Other(format!("wasm memory write: {e}")))?;
    let packed = run.call(&mut store, (ptr, input.len() as i32)).map_err(trap)?;
    let out_ptr = (packed as u64 >> 32) as usize;
    let out_len = (packed as u64 & 0xFFFF_FFFF) as usize;
    if out_len > memory_bytes {
        return Err(EngineError::Other("wasm output length out of range".into()));
    }
    let mut out = vec![0u8; out_len];
    memory.read(&store, out_ptr, &mut out).map_err(|e| EngineError::Other(format!("wasm memory read: {e}")))?;
    Ok(out)
}

fn fn_key(name: &str) -> Vec<u8> {
    keys::catalog(keys::CAT_META, format!("fn:{name}").as_bytes())
}
fn trigger_key(name: &str) -> Vec<u8> {
    keys::catalog(keys::CAT_META, format!("trigger:{name}").as_bytes())
}

impl Engine {
    /// Register (or replace) a function from its WebAssembly bytes.
    pub fn create_function(&self, name: &str, wasm: &[u8], fuel: Option<u64>, memory_bytes: Option<usize>) -> Result<FunctionMeta> {
        if name.is_empty() || name.contains(':') {
            return Err(EngineError::bad("invalid function name"));
        }
        let hash_hex = hex::encode(blake3::hash(wasm).as_bytes());
        compile(&hash_hex, wasm)?; // validate before storing
        let blob = self.put_blob(wasm)?;
        let Value::Blob { len, .. } = blob else { unreachable!() };
        let meta = FunctionMeta { name: name.to_string(), hash: hash_hex, len, fuel, memory_bytes, created_ns: time::now_nanos() };
        let mut txn = self.begin();
        txn.put(fn_key(name), serde_json::to_vec(&meta).unwrap());
        txn.add(keys::blob_ref_key(&blob_hash(&meta)?), 1);
        self.commit(txn)?;
        Ok(meta)
    }

    pub fn drop_function(&self, name: &str) -> Result<()> {
        let meta = self.function_meta(name)?;
        let mut txn = self.begin();
        txn.delete(fn_key(name));
        txn.add(keys::blob_ref_key(&blob_hash(&meta)?), -1);
        self.commit(txn)?;
        Ok(())
    }

    pub fn function_meta(&self, name: &str) -> Result<FunctionMeta> {
        let v = self.store.get(&fn_key(name), u64::MAX)?.ok_or(EngineError::NotFound)?;
        serde_json::from_slice(&v.value).map_err(|e| EngineError::Other(format!("function meta: {e}")))
    }

    pub fn list_functions(&self) -> Result<Vec<FunctionMeta>> {
        let lo = keys::catalog(keys::CAT_META, b"fn:");
        let mut out = Vec::new();
        for e in self.store.scan(&lo, &keys::prefix_end(&lo), u64::MAX)?.collect_all()? {
            if let Ok(m) = serde_json::from_slice::<FunctionMeta>(&e.value) {
                out.push(m);
            }
        }
        Ok(out)
    }

    /// Call a function with a JSON value; returns its JSON output as a Value.
    pub fn call_function(&self, name: &str, input: &Value) -> Result<Value> {
        let meta = self.function_meta(name)?;
        let bytes = self.get_blob(&blob_hash(&meta)?)?;
        let compiled = compile(&meta.hash, &bytes)?;
        let input_json = json::to_string(input);
        let out = invoke(&compiled, input_json.as_bytes(), meta.fuel.unwrap_or(DEFAULT_FUEL), meta.memory_bytes.unwrap_or(DEFAULT_MEMORY_BYTES))?;
        if out.is_empty() {
            return Ok(Value::Null);
        }
        let s = std::str::from_utf8(&out).map_err(|_| EngineError::Other("wasm output is not UTF-8".into()))?;
        json::parse(s).map_err(|e| EngineError::Other(format!("wasm output is not JSON: {e}")))
    }

    // ---- triggers

    pub fn create_trigger(&self, name: &str, collection: &str, function: Option<&str>, webhook: Option<&str>, on: Vec<String>) -> Result<TriggerMeta> {
        match (function, webhook) {
            (Some(f), _) => {
                self.function_meta(f)?;
            }
            (None, Some(url)) => {
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    return Err(EngineError::bad("webhook must be an http(s) URL"));
                }
            }
            (None, None) => return Err(EngineError::bad("a trigger needs a function or a webhook")),
        }
        let collection = &self.resolve_collection(collection)?.name;
        for o in &on {
            if !matches!(o.as_str(), "insert" | "update" | "delete") {
                return Err(EngineError::bad(format!("trigger event must be insert|update|delete, got {o}")));
            }
        }
        let meta = TriggerMeta {
            name: name.to_string(),
            collection: collection.to_string(),
            function: function.map(|f| f.to_string()),
            webhook: webhook.map(|w| w.to_string()),
            on,
            created_ns: time::now_nanos(),
        };
        let mut txn = self.begin();
        txn.put(trigger_key(name), serde_json::to_vec(&meta).unwrap());
        self.commit(txn)?;
        Ok(meta)
    }

    pub fn drop_trigger(&self, name: &str) -> Result<()> {
        if self.store.get(&trigger_key(name), u64::MAX)?.is_none() {
            return Err(EngineError::NotFound);
        }
        let mut txn = self.begin();
        txn.delete(trigger_key(name));
        self.commit(txn)?;
        Ok(())
    }

    pub fn list_triggers(&self) -> Result<Vec<TriggerMeta>> {
        let lo = keys::catalog(keys::CAT_META, b"trigger:");
        let mut out = Vec::new();
        for e in self.store.scan(&lo, &keys::prefix_end(&lo), u64::MAX)?.collect_all()? {
            if let Ok(m) = serde_json::from_slice::<TriggerMeta>(&e.value) {
                out.push(m);
            }
        }
        Ok(out)
    }

    /// Run triggers for all changes after `since`; returns the last change
    /// timestamp processed. A trigger function receives
    /// `{trigger, collection, id, op, doc}` and may return
    /// `{"requests": [request documents]}` which are executed.
    pub fn run_triggers_since(&self, since: u64, limit: usize) -> Result<(u64, usize)> {
        let triggers = self.list_triggers()?;
        let changes = self.changes_since(since, None, limit)?;
        let mut last = since;
        let mut fired = 0usize;
        for ch in changes {
            last = ch.ts;
            for t in triggers.iter().filter(|t| t.collection == ch.collection && (t.on.is_empty() || t.on.contains(&ch.op))) {
                let mut input = Document::new();
                input.insert("trigger".into(), Value::Text(t.name.clone()));
                input.insert("collection".into(), Value::Text(ch.collection.clone()));
                input.insert("id".into(), ch.id.clone());
                input.insert("op".into(), Value::Text(ch.op.clone()));
                if let Some(d) = &ch.doc {
                    input.insert("doc".into(), Value::Map(d.clone()));
                }
                input.insert("ts".into(), Value::Int(ch.ts as i64));
                fired += 1;
                if let Some(url) = &t.webhook {
                    if let Err(e) = post_webhook(url, &Value::Map(input.clone())) {
                        eprintln!("mmdb: trigger {} webhook failed: {e}", t.name);
                    }
                }
                let Some(function) = &t.function else { continue };
                match self.call_function(function, &Value::Map(input)) {
                    Ok(Value::Map(out)) => {
                        if let Some(Value::Array(reqs)) = out.get("requests") {
                            for r in reqs {
                                if let Err(e) = crate::request::execute(self, r) {
                                    eprintln!("mmdb: trigger {} request failed: {e}", t.name);
                                }
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("mmdb: trigger {} failed: {e}", t.name),
                }
            }
        }
        Ok((last, fired))
    }
}

/// POST a change to a webhook with a 5 s timeout, retrying once.
pub fn post_webhook(url: &str, payload: &Value) -> Result<()> {
    let body = json::to_string(payload);
    let agent = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(5)).build();
    let mut last_err = String::new();
    for attempt in 0..2 {
        match agent.post(url).set("content-type", "application/json").send_string(&body) {
            Ok(_) => return Ok(()),
            Err(e) => {
                last_err = e.to_string();
                if attempt == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        }
    }
    Err(EngineError::Other(format!("webhook {url}: {last_err}")))
}

fn blob_hash(meta: &FunctionMeta) -> Result<[u8; 32]> {
    hex::decode(&meta.hash).ok().and_then(|b| b.try_into().ok()).ok_or_else(|| EngineError::Other("bad function hash".into()))
}

/// Background trigger runner: follows the change log and fires triggers.
/// Returns a stop handle. Trigger-caused writes are themselves changes, so
/// functions must not write to their own trigger collection unboundedly.
pub fn start_trigger_runner(engine: Arc<Engine>) -> Arc<std::sync::atomic::AtomicBool> {
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    std::thread::Builder::new()
        .name("mmdb-triggers".into())
        .spawn(move || {
            let mut since = engine.now_ts();
            let mut seen = engine.notifier.generation();
            while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
                seen = engine.notifier.wait_past(seen, std::time::Duration::from_millis(500));
                match engine.run_triggers_since(since, 1000) {
                    Ok((last, _)) => since = last,
                    Err(e) => eprintln!("mmdb: trigger runner: {e}"),
                }
            }
        })
        .expect("spawn trigger runner");
    stop
}

/// A minimal valid module used by tests and as an ABI example: `run`
/// echoes its input. Built by hand so tests need no wasm toolchain.
pub fn echo_module() -> Vec<u8> {
    fn leb(mut v: u32, out: &mut Vec<u8>) {
        loop {
            let b = (v & 0x7F) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }
    fn section(id: u8, body: Vec<u8>, out: &mut Vec<u8>) {
        out.push(id);
        leb(body.len() as u32, out);
        out.extend(body);
    }
    let mut m = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];
    // types: (i32)->i32 ; (i32,i32)->i64
    section(1, vec![2, 0x60, 1, 0x7F, 1, 0x7F, 0x60, 2, 0x7F, 0x7F, 1, 0x7E], &mut m);
    section(3, vec![2, 0, 1], &mut m); // functions
    section(5, vec![1, 0x00, 1], &mut m); // memory: 1 page
                                          // global: mut i32 = 1024
    let mut g = vec![1, 0x7F, 0x01, 0x41];
    leb(1024, &mut g);
    g.push(0x0B);
    section(6, g, &mut m);
    // exports
    let mut ex = vec![3];
    for (name, kind, idx) in [("memory", 0x02u8, 0u8), ("alloc", 0x00, 0), ("run", 0x00, 1)] {
        leb(name.len() as u32, &mut ex);
        ex.extend(name.as_bytes());
        ex.push(kind);
        ex.push(idx);
    }
    section(7, ex, &mut m);
    // code
    let alloc_body = vec![0, 0x23, 0, 0x23, 0, 0x20, 0, 0x6A, 0x24, 0, 0x0B];
    let run_body = vec![0, 0x20, 0, 0xAD, 0x42, 32, 0x86, 0x20, 1, 0xAD, 0x84, 0x0B];
    let mut code = vec![2];
    for b in [alloc_body, run_body] {
        leb(b.len() as u32, &mut code);
        code.extend(b);
    }
    section(10, code, &mut m);
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn echo_module_runs_in_sandbox() {
        let bytes = echo_module();
        let c = compile("echo", &bytes).unwrap();
        let out = invoke(&c, br#"{"a":1}"#, DEFAULT_FUEL, 1 << 20).unwrap();
        assert_eq!(out, br#"{"a":1}"#);
        // fuel exhaustion is an error, not a hang or a crash
        assert!(invoke(&c, b"x", 1, 1 << 20).is_err());
    }
}
