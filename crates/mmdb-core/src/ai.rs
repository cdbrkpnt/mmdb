//! AI hooks: a provider trait the engine calls for embeddings and natural
//! language questions, agent memory primitives (`remember`, `recall`,
//! `forget`) and the background embedding runner that keeps `embed`
//! collections vectorised. The engine never depends on an SDK: providers
//! live in `mmdb-ai` and are installed with [`Engine::set_ai`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use mmdb_types::{time, Document, Path, Value};

use crate::catalog::{CollectionMeta, IndexKind};
use crate::engine::{Engine, FindOpts, IndexSpec, UpdateOpts};
use crate::error::{EngineError, Result};
use crate::filter;
use crate::text::{self, TextQuery};

/// Options for a natural-language question.
#[derive(Clone, Debug)]
pub struct AskOptions {
    /// Maximum number of tool-running rounds before the model must answer.
    pub max_steps: usize,
    /// Refuse mutating requests from the model.
    pub readonly: bool,
    /// Restrict the model to these collections (short or full names).
    pub collections: Option<Vec<String>>,
    /// Read every query as of this instant (nanoseconds since the epoch).
    pub as_of: Option<i64>,
    /// Which configured language-model provider answers (e.g. `anthropic`, `deepseek`); `None` means the default.
    pub provider: Option<String>,
    /// Override the provider's model for this question.
    pub model: Option<String>,
}

impl Default for AskOptions {
    fn default() -> Self {
        AskOptions { max_steps: 6, readonly: true, collections: None, as_of: None, provider: None, model: None }
    }
}

/// One request the model ran while answering.
#[derive(Clone, Debug)]
pub struct AskStep {
    pub request: Value,
    pub result_summary: Value,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug)]
pub struct AskResult {
    pub answer: String,
    pub steps: Vec<AskStep>,
    pub model: String,
    pub usage: Value,
}

impl AskResult {
    pub fn to_value(&self) -> Value {
        let mut m = Document::new();
        m.insert("answer".into(), Value::Text(self.answer.clone()));
        m.insert(
            "steps".into(),
            Value::Array(
                self.steps
                    .iter()
                    .map(|s| {
                        let mut d = Document::new();
                        d.insert("request".into(), s.request.clone());
                        d.insert("result".into(), s.result_summary.clone());
                        d.insert("elapsedMs".into(), Value::Int(s.elapsed_ms as i64));
                        Value::Map(d)
                    })
                    .collect(),
            ),
        );
        m.insert("model".into(), Value::Text(self.model.clone()));
        m.insert("usage".into(), self.usage.clone());
        Value::Map(m)
    }
}

/// What an AI provider offers the engine. `embed` must always work (a
/// local embedder is acceptable); `ask` may be unavailable.
pub trait AiProvider: Send + Sync {
    /// Name of the question-answering provider, e.g. `anthropic:claude-opus-5-6`, or `none`.
    fn name(&self) -> String;
    /// Name of the embedding provider, e.g. `local-hash-256` or `voyage:voyage-3-large`.
    fn embed_name(&self) -> String {
        self.name()
    }
    /// Embed a batch of texts; every vector has `embed_dims()` entries.
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    fn embed_dims(&self) -> usize;
    /// Whether `ask` can be served.
    fn ask_available(&self) -> bool {
        false
    }
    /// The configured question-answering providers, one document each:
    /// `{id, kind, model, default}`; keys are never included.
    fn ask_providers(&self) -> Vec<Value> {
        Vec::new()
    }
    fn ask(&self, engine: &Engine, db: &str, question: &str, opts: &AskOptions) -> Result<AskResult>;
}

/// Reserved path holding a hash of the embedded source text.
pub const EMBED_HASH_PATH: &str = "_embedHash";
/// Collection (per database) that `remember`/`recall` use.
pub const MEMORIES: &str = "memories";
/// Default half-life for recency weighting in `recall`.
pub const DEFAULT_RECENCY_HALF_LIFE_NS: i64 = 30 * 86_400 * 1_000_000_000;

/// Concatenated text at `paths` of a document (multikey over arrays).
pub fn source_text(doc: &Document, paths: &[String]) -> String {
    let root = Value::Map(doc.clone());
    let mut out = String::new();
    for p in paths {
        let Ok(path) = Path::parse(p) else { continue };
        let mut vals = Vec::new();
        path.get_all(&root, &mut vals);
        for v in vals {
            let t = text::all_text(v);
            if !t.trim().is_empty() {
                out.push_str(t.trim());
                out.push('\n');
            }
        }
    }
    out
}

pub fn source_hash(text: &str) -> String {
    hex::encode(&blake3::hash(text.as_bytes()).as_bytes()[..16])
}

fn provider_or_err(engine: &Engine) -> Result<Arc<dyn AiProvider>> {
    engine
        .ai()
        .ok_or_else(|| EngineError::Unsupported("no AI provider is configured: start the server with the AI feature on (see docs/API.md, section AI)".into()))
}

fn memories_name(db: &str) -> String {
    format!("{db}.{MEMORIES}")
}

impl Engine {
    /// Embed texts with the configured provider.
    pub fn embed_texts(&self, texts: &[String]) -> Result<(Vec<Vec<f32>>, usize, String)> {
        let p = provider_or_err(self)?;
        let v = p.embed(texts)?;
        Ok((v, p.embed_dims(), p.embed_name()))
    }

    /// Store a memory in `<db>.memories`; returns its id.
    pub fn remember(&self, db: &str, text: &str, metadata: Option<Document>, id: Option<Value>) -> Result<Value> {
        if text.trim().is_empty() {
            return Err(EngineError::bad("remember: text is empty"));
        }
        let coll = self.ensure_collection(&memories_name(db))?;
        let mut doc = Document::new();
        if let Some(id) = id {
            doc.insert("_id".into(), id);
        }
        doc.insert("text".into(), Value::Text(text.to_string()));
        if let Some(m) = metadata {
            doc.insert("metadata".into(), Value::Map(m));
        }
        doc.insert("createdAt".into(), Value::Timestamp(time::now_nanos()));
        if let Some(p) = self.ai() {
            let v = p.embed(&[text.to_string()])?;
            if let Some(first) = v.into_iter().next() {
                doc.insert("embedding".into(), Value::Vector(first));
            }
            self.ensure_vector_index(&coll, "embedding")?;
        }
        let mut txn = self.begin();
        let id = match doc.get("_id") {
            Some(_) => {
                let id = doc.get("_id").cloned().unwrap();
                self.replace_doc(&mut txn, &coll, &id, doc)?;
                id
            }
            None => self.insert_doc(&mut txn, &coll, doc)?,
        };
        self.commit(txn)?;
        Ok(id)
    }

    /// Hybrid recall: vector similarity (or text match without a provider)
    /// fused with recency.
    pub fn recall(&self, db: &str, query: &str, k: usize, filter: Option<&Document>, half_life_ns: i64) -> Result<Vec<Document>> {
        let coll = match self.resolve_collection(&memories_name(db)) {
            Ok(c) => c,
            Err(EngineError::NoCollection(_)) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let k = k.max(1);
        let mut txn = self.begin();
        let now = time::now_nanos();
        let mut scored: Vec<(Document, f64)> = Vec::new();
        let mut used_vectors = false;
        if let Some(p) = self.ai() {
            if let Some(qv) = p.embed(&[query.to_string()])?.into_iter().next() {
                let hits = self.vector_search(&mut txn, &coll, "embedding", &qv, k * 4, filter)?;
                for (id, dist) in hits {
                    if let Some(d) = self.get_doc(&mut txn, &coll, &id)? {
                        scored.push((d, (1.0 - dist as f64).clamp(0.0, 1.0)));
                    }
                }
                used_vectors = true;
            }
        }
        if !used_vectors {
            let q = TextQuery::parse(query);
            let hits = self.text_search(&mut txn, &coll, &q, k * 4)?;
            let max = hits.iter().map(|h| h.1).fold(0.0_f64, f64::max).max(1e-9);
            for (id, s) in hits {
                if let Some(d) = self.get_doc(&mut txn, &coll, &id)? {
                    if filter.map(|f| filter::matches(f, &Value::Map(d.clone())).unwrap_or(false)).unwrap_or(true) {
                        scored.push((d, s / max));
                    }
                }
            }
        }
        let half = half_life_ns.max(1) as f64;
        let mut out: Vec<(Document, f64)> = scored
            .into_iter()
            .map(|(d, sim)| {
                let age = match d.get("createdAt") {
                    Some(Value::Timestamp(t)) => (now - t).max(0) as f64,
                    _ => half,
                };
                let recency = 0.5_f64.powf(age / half);
                (d, 0.8 * sim + 0.2 * recency)
            })
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        out.truncate(k);
        Ok(out
            .into_iter()
            .map(|(mut d, score)| {
                d.remove("embedding");
                d.remove("_score");
                d.insert("score".into(), Value::Float((score * 1000.0).round() / 1000.0));
                d
            })
            .collect())
    }

    /// Delete memories by id or by filter; returns the count.
    pub fn forget(&self, db: &str, id: Option<&Value>, filter: Option<&Document>) -> Result<u64> {
        let coll = match self.resolve_collection(&memories_name(db)) {
            Ok(c) => c,
            Err(EngineError::NoCollection(_)) => return Ok(0),
            Err(e) => return Err(e),
        };
        let mut txn = self.begin();
        let n = match (id, filter) {
            (Some(id), _) => self.delete_doc(&mut txn, &coll, id)? as u64,
            (None, Some(f)) => self.delete_docs(&mut txn, &coll, f, true)?,
            (None, None) => return Err(EngineError::bad("forget needs an id or a filter")),
        };
        self.commit(txn)?;
        Ok(n)
    }

    fn ensure_vector_index(&self, coll: &CollectionMeta, path: &str) -> Result<()> {
        let has = self.catalog().indexes_of(coll.id).iter().any(|i| matches!(&i.kind, IndexKind::Vector { path: p, .. } if p == path));
        if !has {
            self.create_index(&coll.name, IndexSpec { name: None, kind: IndexKind::Vector { path: path.to_string(), dims: None, metric: "cosine".into() } })?;
        }
        Ok(())
    }

    /// Embed documents of `embed` collections changed after `since`.
    /// Returns the last change timestamp seen and how many documents were
    /// embedded. Documents whose source hash is current are skipped, which
    /// also makes the runner's own writes no-ops.
    pub fn run_embeddings_since(&self, since: u64, limit: usize) -> Result<(u64, usize)> {
        let Some(provider) = self.ai() else { return Ok((since, 0)) };
        let changes = self.changes_since(since, None, limit)?;
        let mut last = since;
        // (collection, id, text, hash) pending per collection, deduplicated by id
        let mut pending: Vec<(CollectionMeta, Vec<(Value, String, String)>)> = Vec::new();
        for ch in changes {
            last = ch.ts;
            if ch.op == "delete" {
                continue;
            }
            let Ok(coll) = self.resolve_collection(&ch.collection) else { continue };
            let Some(spec) = coll.embed.clone() else { continue };
            let Some(doc) = ch.doc else { continue };
            let text = source_text(&doc, &spec.paths);
            let hash = source_hash(&text);
            let current = doc.get(EMBED_HASH_PATH).and_then(|v| v.as_str()) == Some(hash.as_str());
            if current {
                continue;
            }
            let entry = match pending.iter_mut().find(|(c, _)| c.id == coll.id) {
                Some(e) => e,
                None => {
                    pending.push((coll.clone(), Vec::new()));
                    pending.last_mut().unwrap()
                }
            };
            entry.1.retain(|(id, _, _)| id != &ch.id);
            entry.1.push((ch.id, text, hash));
        }
        let mut embedded = 0usize;
        for (coll, items) in pending {
            let spec = coll.embed.clone().unwrap();
            for chunk in items.chunks(32) {
                let texts: Vec<String> = chunk.iter().map(|(_, t, _)| t.clone()).collect();
                let vectors = provider.embed(&texts)?;
                let mut txn = self.begin();
                for ((id, _, hash), vec) in chunk.iter().zip(vectors) {
                    let mut set = Document::new();
                    set.insert(spec.into.clone(), if texts.is_empty() { Value::Null } else { Value::Vector(vec) });
                    set.insert(EMBED_HASH_PATH.into(), Value::Text(hash.clone()));
                    let mut patch = Document::new();
                    patch.insert("$set".into(), Value::Map(set));
                    let mut f = Document::new();
                    f.insert("_id".into(), id.clone());
                    let r = self.update_docs(&mut txn, &coll, &f, &patch, &UpdateOpts { upsert: false, multi: false, return_docs: false })?;
                    embedded += r.modified as usize;
                }
                self.commit(txn)?;
            }
        }
        Ok((last, embedded))
    }

    /// Collections with an `embed` option in a database (helper for tools).
    pub fn embed_collections(&self) -> Vec<CollectionMeta> {
        self.list_collections().into_iter().filter(|c| c.embed.is_some()).collect()
    }

    /// Documents of an `embed` collection that still lack a current vector.
    pub fn embed_backlog(&self, coll: &CollectionMeta) -> Result<u64> {
        let Some(spec) = &coll.embed else { return Ok(0) };
        let mut txn = self.begin();
        let docs = self.find_docs(&mut txn, coll, &Document::new(), &FindOpts::default())?;
        Ok(docs.iter().filter(|d| d.get(EMBED_HASH_PATH).and_then(|v| v.as_str()) != Some(source_hash(&source_text(d, &spec.paths)).as_str())).count() as u64)
    }
}

/// Background embedding runner: follows the change log and embeds changed
/// documents of `embed` collections. Returns a stop flag.
pub fn start_embedding_runner(engine: Arc<Engine>) -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    std::thread::Builder::new()
        .name("mmdb-embeddings".into())
        .spawn(move || {
            // Start from the beginning of the retained change log so a
            // restart picks up documents written while the runner was down.
            let mut since = 0u64;
            let mut seen = engine.notifier.generation();
            while !stop2.load(Ordering::Relaxed) {
                match engine.run_embeddings_since(since, 1000) {
                    Ok((last, _)) => {
                        if last == since {
                            seen = engine.notifier.wait_past(seen, std::time::Duration::from_millis(500));
                        }
                        since = last;
                    }
                    Err(e) => {
                        eprintln!("mmdb: embedding runner: {e}");
                        std::thread::sleep(std::time::Duration::from_secs(5));
                    }
                }
            }
        })
        .expect("spawn embedding runner");
    stop
}
