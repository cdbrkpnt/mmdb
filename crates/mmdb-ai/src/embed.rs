//! Embedding providers: a local hashing embedder that needs no network,
//! Voyage AI, and any OpenAI-compatible `/embeddings` endpoint.

use std::time::Duration;

use mmdb_core::{EngineError, Result};
use parking_lot::Mutex;

pub trait Embedder: Send + Sync {
    fn name(&self) -> String;
    fn dims(&self) -> usize;
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
}

/// Feature hashing of unigrams and bigrams into a fixed number of
/// dimensions with sign hashing and L2 normalisation. Deterministic, fast,
/// offline. Good enough for recall over an agent's own notes; swap in a
/// model-backed embedder for semantic quality.
pub struct LocalEmbedder {
    dims: usize,
}

impl LocalEmbedder {
    pub const DEFAULT_DIMS: usize = 256;
    pub fn new() -> LocalEmbedder {
        LocalEmbedder { dims: Self::DEFAULT_DIMS }
    }
    pub fn with_dims(dims: usize) -> LocalEmbedder {
        LocalEmbedder { dims: dims.max(8) }
    }
    fn fnv64(s: &str) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in s.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }
    pub fn embed_one(&self, text: &str) -> Vec<f32> {
        let toks = mmdb_core::text::tokenize(text);
        let mut v = vec![0f32; self.dims];
        let mut feature = |f: &str, weight: f32| {
            let h = Self::fnv64(f);
            let idx = (h % self.dims as u64) as usize;
            let sign = if (h >> 63) & 1 == 1 { 1.0 } else { -1.0 };
            v[idx] += sign * weight;
        };
        for t in &toks {
            feature(t, 1.0);
        }
        for w in toks.windows(2) {
            feature(&format!("{} {}", w[0], w[1]), 0.7);
        }
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for x in &mut v {
                *x /= norm;
            }
        }
        v
    }
}

impl Default for LocalEmbedder {
    fn default() -> Self {
        Self::new()
    }
}

impl Embedder for LocalEmbedder {
    fn name(&self) -> String {
        format!("local-hash-{}", self.dims)
    }
    fn dims(&self) -> usize {
        self.dims
    }
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| self.embed_one(t)).collect())
    }
}

/// Shared HTTP embedding client for Voyage and OpenAI-compatible APIs.
struct HttpEmbedder {
    url: String,
    api_key: Option<String>,
    model: String,
    dims: Mutex<Option<usize>>,
    default_dims: usize,
    label: &'static str,
}

impl HttpEmbedder {
    fn call(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(60)).build();
        let mut req = agent.post(&self.url).set("content-type", "application/json");
        if let Some(k) = &self.api_key {
            req = req.set("authorization", &format!("Bearer {k}"));
        }
        let body = serde_json::json!({ "input": texts, "model": self.model });
        let resp = req.send_string(&body.to_string()).map_err(|e| EngineError::Other(format!("{} embeddings: {e}", self.label)))?;
        let parsed: serde_json::Value = resp.into_json().map_err(|e| EngineError::Other(format!("{} embeddings: bad JSON: {e}", self.label)))?;
        let data = parsed
            .get("data")
            .and_then(|d| d.as_array())
            .ok_or_else(|| EngineError::Other(format!("{} embeddings: response has no data array", self.label)))?;
        let mut out: Vec<(usize, Vec<f32>)> = Vec::with_capacity(data.len());
        for (i, item) in data.iter().enumerate() {
            let idx = item.get("index").and_then(|x| x.as_u64()).map(|x| x as usize).unwrap_or(i);
            let emb = item
                .get("embedding")
                .and_then(|e| e.as_array())
                .ok_or_else(|| EngineError::Other(format!("{} embeddings: item without embedding", self.label)))?
                .iter()
                .map(|x| x.as_f64().unwrap_or(0.0) as f32)
                .collect::<Vec<f32>>();
            out.push((idx, emb));
        }
        out.sort_by_key(|(i, _)| *i);
        if let Some((_, first)) = out.first() {
            *self.dims.lock() = Some(first.len());
        }
        Ok(out.into_iter().map(|(_, v)| v).collect())
    }
    fn dims(&self) -> usize {
        self.dims.lock().unwrap_or(self.default_dims)
    }
}

/// Voyage AI embeddings (`VOYAGE_API_KEY`; model `voyage-3-large` by default).
pub struct VoyageEmbedder(HttpEmbedder);

impl VoyageEmbedder {
    pub fn new(api_key: String, model: Option<String>) -> VoyageEmbedder {
        let model = model.unwrap_or_else(|| "voyage-3-large".into());
        let default_dims = match model.as_str() {
            "voyage-3-lite" => 512,
            "voyage-code-3" | "voyage-3-large" | "voyage-3" | "voyage-3.5" | "voyage-3.5-lite" => 1024,
            _ => 1024,
        };
        VoyageEmbedder(HttpEmbedder {
            url: "https://api.voyageai.com/v1/embeddings".into(),
            api_key: Some(api_key),
            model,
            dims: Mutex::new(None),
            default_dims,
            label: "voyage",
        })
    }
}

impl Embedder for VoyageEmbedder {
    fn name(&self) -> String {
        format!("voyage:{}", self.0.model)
    }
    fn dims(&self) -> usize {
        self.0.dims()
    }
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.0.call(texts)
    }
}

/// Any OpenAI-compatible embeddings endpoint (`MMDB_EMBED_URL` is the API
/// base, e.g. `https://api.openai.com/v1` or a local server).
pub struct OpenAiCompatEmbedder(HttpEmbedder);

impl OpenAiCompatEmbedder {
    pub fn new(base_url: String, api_key: Option<String>, model: Option<String>) -> OpenAiCompatEmbedder {
        let url = if base_url.ends_with("/embeddings") { base_url } else { format!("{}/embeddings", base_url.trim_end_matches('/')) };
        let model = model.unwrap_or_else(|| "text-embedding-3-small".into());
        OpenAiCompatEmbedder(HttpEmbedder { url, api_key, model, dims: Mutex::new(None), default_dims: 1536, label: "openai-compatible" })
    }
}

impl Embedder for OpenAiCompatEmbedder {
    fn name(&self) -> String {
        format!("openai-compatible:{}", self.0.model)
    }
    fn dims(&self) -> usize {
        self.0.dims()
    }
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.0.call(texts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_is_deterministic_and_normalised() {
        let e = LocalEmbedder::new();
        let a = e.embed(&["The quick brown fox".into(), "the quick brown fox".into(), "stock market report".into()]).unwrap();
        assert_eq!(a.len(), 3);
        assert_eq!(a[0].len(), 256);
        assert_eq!(a[0], a[1]);
        let norm: f32 = a[0].iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4);
        let cos = |x: &[f32], y: &[f32]| x.iter().zip(y).map(|(p, q)| p * q).sum::<f32>();
        assert!(cos(&a[0], &a[1]) > 0.999);
        assert!(cos(&a[0], &a[2]) < 0.5);
        assert!(e.embed(&["".into()]).unwrap()[0].iter().all(|x| *x == 0.0));
    }
}
