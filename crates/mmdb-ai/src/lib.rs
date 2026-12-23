//! mmdb-ai: AI providers for the mmdb engine.
//!
//! * Embeddings: a local hashing embedder (offline), Voyage AI, or any
//!   OpenAI-compatible `/embeddings` endpoint.
//! * `ask`: natural-language questions answered by a language model through
//!   a tool loop over mmdb requests. Backends: Anthropic (official SDK) and
//!   any OpenAI-compatible chat API (DeepSeek, OpenAI, Groq, OpenRouter,
//!   Mistral, Gemini, Ollama, vLLM, ...). Several can be configured at once;
//!   a request picks one with `provider` and may override its `model`.
//!
//! Install into an engine with [`install`] (configuration from environment
//! variables plus the JSON config file) or [`install_with`].
//!
//! Environment variables:
//! - Anthropic: `ANTHROPIC_API_KEY` (or the `ant auth login` sign-in);
//!   `ANTHROPIC_MODEL` (default `claude-opus-5-6`); `MMDB_ASK_EFFORT`
//!   low|medium|high|xhigh|max (default medium); `MMDB_ASK_STREAM=0`.
//! - DeepSeek `DEEPSEEK_API_KEY` (+ `DEEPSEEK_MODEL`, `DEEPSEEK_BASE_URL`);
//!   OpenAI `OPENAI_API_KEY`; Groq `GROQ_API_KEY`; OpenRouter
//!   `OPENROUTER_API_KEY`; Mistral `MISTRAL_API_KEY`; Gemini `GEMINI_API_KEY`;
//!   Ollama `OLLAMA_MODEL` (+ `OLLAMA_HOST`); each with `<NAME>_MODEL` and
//!   `<NAME>_BASE_URL` overrides. Any other endpoint: `MMDB_ASK_URL`,
//!   `MMDB_ASK_API_KEY`, `MMDB_ASK_MODEL`.
//! - `MMDB_ASK_PROVIDER` picks the default provider id; `MMDB_ASK_MODEL`
//!   overrides the default provider's model.
//! - `MMDB_AI_CONFIG` names the JSON config file (default
//!   `$XDG_CONFIG_HOME/mmdb/ai.json`), which the console's admin endpoints
//!   write: `{"default": "deepseek", "providers": [{"id": "deepseek",
//!   "kind": "openai", "url": "...", "apiKey": "...", "model": "..."}]}`.
//! - `MMDB_EMBED_PROVIDER` local|voyage|openai (default: voyage if
//!   `VOYAGE_API_KEY` is set, openai if `MMDB_EMBED_URL` is set, else local);
//!   `VOYAGE_API_KEY`, `MMDB_EMBED_URL`, `MMDB_EMBED_API_KEY`, `MMDB_EMBED_MODEL`.

pub mod anthropic;
pub mod ask;
pub mod embed;
pub mod openai_compat;

use std::sync::Arc;

use mmdb_core::ai::{AiProvider, AskOptions, AskResult};
use mmdb_core::{Engine, EngineError, Result};
use mmdb_types::{Document, Value};
use serde::{Deserialize, Serialize};

pub use anthropic::AnthropicAsk;
pub use ask::AskBackend;
pub use embed::{Embedder, LocalEmbedder, OpenAiCompatEmbedder, VoyageEmbedder};
pub use openai_compat::OpenAiCompatAsk;

#[derive(Clone, Debug)]
pub enum EmbedChoice {
    Local,
    Voyage { api_key: String, model: Option<String> },
    OpenAi { url: String, api_key: Option<String>, model: Option<String> },
}

/// One language-model provider, as stored in the config file.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AskProviderConfig {
    pub id: String,
    /// `anthropic` or `openai`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// A literal key, or `env:VAR_NAME` to read it from the environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl AskProviderConfig {
    fn resolved_key(&self) -> Option<String> {
        let k = self.api_key.as_deref()?.trim();
        if k.is_empty() {
            return None;
        }
        match k.strip_prefix("env:") {
            Some(var) => std::env::var(var.trim()).ok().filter(|v| !v.trim().is_empty()),
            None => Some(k.to_string()),
        }
    }
    /// For display: never the key itself.
    pub fn public(&self, default: bool) -> Value {
        let mut m = Document::new();
        m.insert("id".into(), Value::Text(self.id.clone()));
        m.insert("kind".into(), Value::Text(self.kind.clone()));
        m.insert("model".into(), self.model.clone().map(Value::Text).unwrap_or(Value::Null));
        m.insert("url".into(), self.url.clone().map(Value::Text).unwrap_or(Value::Null));
        m.insert("hasKey".into(), Value::Bool(self.api_key.as_deref().map(|k| !k.trim().is_empty()).unwrap_or(false)));
        m.insert("default".into(), Value::Bool(default));
        Value::Map(m)
    }
}

/// The persisted part of the configuration (`ai.json`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AiFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default)]
    pub providers: Vec<AskProviderConfig>,
}

impl AiFile {
    /// Path of the config file: `MMDB_AI_CONFIG`, else `$XDG_CONFIG_HOME/mmdb/ai.json`.
    pub fn path() -> std::path::PathBuf {
        if let Some(p) = std::env::var("MMDB_AI_CONFIG").ok().filter(|v| !v.trim().is_empty()) {
            return std::path::PathBuf::from(p);
        }
        let home = std::env::var("HOME").unwrap_or_default();
        let cfg = std::env::var("XDG_CONFIG_HOME").unwrap_or_else(|_| format!("{home}/.config"));
        std::path::Path::new(&cfg).join("mmdb").join("ai.json")
    }
    pub fn load() -> AiFile {
        Self::load_from(&Self::path())
    }
    pub fn load_from(path: &std::path::Path) -> AiFile {
        std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    /// Write with owner-only permissions (it may hold API keys).
    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::path())
    }
    pub fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, text)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
    /// Add or replace a provider; `make_default` also selects it.
    pub fn upsert(&mut self, p: AskProviderConfig, make_default: bool) {
        if let Some(existing) = self.providers.iter_mut().find(|x| x.id == p.id) {
            // Keep a stored key when the update leaves it out.
            let key = p.api_key.clone().or_else(|| existing.api_key.clone());
            *existing = AskProviderConfig { api_key: key, ..p.clone() };
        } else {
            self.providers.push(p.clone());
        }
        if make_default || self.default.is_none() {
            self.default = Some(p.id);
        }
    }
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.providers.len();
        self.providers.retain(|p| p.id != id);
        if self.default.as_deref() == Some(id) {
            self.default = None;
        }
        before != self.providers.len()
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// Providers in order; ids must be unique.
    pub ask_providers: Vec<AskProviderConfig>,
    /// Default provider id (falls back to `anthropic`, then the first configured).
    pub ask_default: Option<String>,
    pub ask_effort: String,
    pub ask_stream: bool,
    /// Try to enable `ask`.
    pub ask_enabled: bool,
    pub embed: EmbedChoice,
}

/// Known OpenAI-compatible vendors: (id, key env var, default base URL, default model).
const KNOWN_OPENAI_COMPAT: &[(&str, &str, &str, &str)] = &[
    ("deepseek", "DEEPSEEK_API_KEY", "https://api.deepseek.com/v1", "deepseek-chat"),
    ("openai", "OPENAI_API_KEY", "https://api.openai.com/v1", "gpt-4.1"),
    ("groq", "GROQ_API_KEY", "https://api.groq.com/openai/v1", "llama-3.3-70b-versatile"),
    ("openrouter", "OPENROUTER_API_KEY", "https://openrouter.ai/api/v1", "deepseek/deepseek-chat"),
    ("mistral", "MISTRAL_API_KEY", "https://api.mistral.ai/v1", "mistral-large-latest"),
    ("gemini", "GEMINI_API_KEY", "https://generativelanguage.googleapis.com/v1beta/openai", "gemini-2.5-flash"),
];

/// Vendor presets the console offers (id, label, base URL, default model, key env var).
pub fn presets() -> Vec<Value> {
    let mut out: Vec<Value> = KNOWN_OPENAI_COMPAT.iter().map(|(id, key, url, model)| preset(id, "openai", Some(url), model, Some(key))).collect();
    out.insert(0, preset("anthropic", "anthropic", None, ask::DEFAULT_MODEL, Some("ANTHROPIC_API_KEY")));
    out.push(preset("ollama", "openai", Some("http://127.0.0.1:11434/v1"), "llama3.1", None));
    out.push(preset("custom", "openai", Some("http://localhost:8000/v1"), "", None));
    out
}

fn preset(id: &str, kind: &str, url: Option<&str>, model: &str, key_env: Option<&str>) -> Value {
    let mut m = Document::new();
    m.insert("id".into(), Value::Text(id.into()));
    m.insert("kind".into(), Value::Text(kind.into()));
    m.insert("url".into(), url.map(|u| Value::Text(u.into())).unwrap_or(Value::Null));
    m.insert("model".into(), Value::Text(model.into()));
    m.insert("keyEnv".into(), key_env.map(|k| Value::Text(k.into())).unwrap_or(Value::Null));
    Value::Map(m)
}

impl Config {
    /// Environment variables, then the config file (which wins on conflicts).
    pub fn from_env() -> Config {
        Self::from_env_and_file(&AiFile::load())
    }

    pub fn from_env_and_file(file: &AiFile) -> Config {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let embed = match env("MMDB_EMBED_PROVIDER").as_deref() {
            Some("local") => EmbedChoice::Local,
            Some("voyage") => EmbedChoice::Voyage { api_key: env("VOYAGE_API_KEY").unwrap_or_default(), model: env("MMDB_EMBED_MODEL") },
            Some("openai") => EmbedChoice::OpenAi {
                url: env("MMDB_EMBED_URL").unwrap_or_else(|| "https://api.openai.com/v1".into()),
                api_key: env("MMDB_EMBED_API_KEY"),
                model: env("MMDB_EMBED_MODEL"),
            },
            _ => {
                if let Some(key) = env("VOYAGE_API_KEY") {
                    EmbedChoice::Voyage { api_key: key, model: env("MMDB_EMBED_MODEL") }
                } else if let Some(url) = env("MMDB_EMBED_URL") {
                    EmbedChoice::OpenAi { url, api_key: env("MMDB_EMBED_API_KEY"), model: env("MMDB_EMBED_MODEL") }
                } else {
                    EmbedChoice::Local
                }
            }
        };
        let mut providers: Vec<AskProviderConfig> = Vec::new();
        if credentials_present() {
            providers.push(AskProviderConfig { id: "anthropic".into(), kind: "anthropic".into(), url: None, api_key: None, model: env("ANTHROPIC_MODEL") });
        }
        for (id, key_var, url, model) in KNOWN_OPENAI_COMPAT {
            if let Some(key) = env(key_var) {
                let upper = id.to_uppercase();
                providers.push(AskProviderConfig {
                    id: (*id).into(),
                    kind: "openai".into(),
                    url: Some(env(&format!("{upper}_BASE_URL")).unwrap_or_else(|| (*url).into())),
                    api_key: Some(key),
                    model: Some(env(&format!("{upper}_MODEL")).unwrap_or_else(|| (*model).into())),
                });
            }
        }
        if let Some(model) = env("OLLAMA_MODEL") {
            let host = env("OLLAMA_HOST").unwrap_or_else(|| "http://127.0.0.1:11434".into());
            let host = if host.starts_with("http") { host } else { format!("http://{host}") };
            providers.push(AskProviderConfig {
                id: "ollama".into(),
                kind: "openai".into(),
                url: Some(format!("{}/v1", host.trim_end_matches('/'))),
                api_key: None,
                model: Some(model),
            });
        }
        if let Some(url) = env("MMDB_ASK_URL") {
            providers.push(AskProviderConfig {
                id: "custom".into(),
                kind: "openai".into(),
                url: Some(url),
                api_key: env("MMDB_ASK_API_KEY"),
                model: env("MMDB_ASK_MODEL"),
            });
        }
        for p in &file.providers {
            if let Some(existing) = providers.iter_mut().find(|x| x.id == p.id) {
                *existing = p.clone();
            } else {
                providers.push(p.clone());
            }
        }
        let ask_default = env("MMDB_ASK_PROVIDER").or_else(|| file.default.clone());
        let mut cfg = Config {
            ask_providers: providers,
            ask_default,
            ask_effort: env("MMDB_ASK_EFFORT").unwrap_or_else(|| "medium".into()),
            ask_stream: env("MMDB_ASK_STREAM").map(|v| v != "0" && v != "false").unwrap_or(true),
            ask_enabled: true,
            embed,
        };
        if let Some(model) = env("MMDB_ASK_MODEL") {
            if env("MMDB_ASK_URL").is_none() {
                let id = cfg.default_id();
                if let Some(p) = cfg.ask_providers.iter_mut().find(|p| Some(p.id.as_str()) == id.as_deref()) {
                    p.model = Some(model);
                }
            }
        }
        cfg
    }

    fn default_id(&self) -> Option<String> {
        if let Some(d) = &self.ask_default {
            if self.ask_providers.iter().any(|p| &p.id == d) {
                return Some(d.clone());
            }
        }
        if self.ask_providers.iter().any(|p| p.id == "anthropic") {
            return Some("anthropic".into());
        }
        self.ask_providers.first().map(|p| p.id.clone())
    }
}

/// The provider the engine talks to: an embedder plus zero or more
/// language-model backends for `ask`.
pub struct Provider {
    embedder: Arc<dyn Embedder>,
    asks: Vec<Arc<dyn AskBackend>>,
    default_ask: Option<String>,
}

impl Provider {
    pub fn new(embedder: Arc<dyn Embedder>, ask: Option<AnthropicAsk>) -> Provider {
        let asks: Vec<Arc<dyn AskBackend>> = ask.into_iter().map(|a| Arc::new(a) as Arc<dyn AskBackend>).collect();
        let default_ask = asks.first().map(|a| a.id().to_string());
        Provider { embedder, asks, default_ask }
    }

    pub fn with_backends(embedder: Arc<dyn Embedder>, asks: Vec<Arc<dyn AskBackend>>, default_ask: Option<String>) -> Provider {
        let default_ask = default_ask.filter(|d| asks.iter().any(|a| a.id() == d)).or_else(|| asks.first().map(|a| a.id().to_string()));
        Provider { embedder, asks, default_ask }
    }

    fn default_backend(&self) -> Option<&Arc<dyn AskBackend>> {
        let id = self.default_ask.as_deref()?;
        self.asks.iter().find(|a| a.id() == id)
    }

    fn backend(&self, id: Option<&str>) -> Result<&Arc<dyn AskBackend>> {
        match id {
            Some(id) => self.asks.iter().find(|a| a.id() == id).ok_or_else(|| {
                let known: Vec<&str> = self.asks.iter().map(|a| a.id()).collect();
                EngineError::bad(format!("unknown ask provider '{id}'; configured: {known:?}"))
            }),
            None => self.default_backend().ok_or_else(|| EngineError::Unsupported("ask: no language-model provider is configured".into())),
        }
    }
}

impl AiProvider for Provider {
    fn name(&self) -> String {
        match self.default_backend() {
            Some(a) => format!("{}:{}", a.id(), a.model()),
            None => "none".into(),
        }
    }
    fn embed_name(&self) -> String {
        self.embedder.name()
    }
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.embedder.embed(texts)
    }
    fn embed_dims(&self) -> usize {
        self.embedder.dims()
    }
    fn ask_available(&self) -> bool {
        !self.asks.is_empty()
    }
    fn ask_providers(&self) -> Vec<Value> {
        self.asks
            .iter()
            .map(|a| {
                let mut m = Document::new();
                m.insert("id".into(), Value::Text(a.id().into()));
                m.insert("kind".into(), Value::Text(a.kind().into()));
                m.insert("model".into(), Value::Text(a.model().into()));
                m.insert("url".into(), a.url().map(|u| Value::Text(u.into())).unwrap_or(Value::Null));
                m.insert("default".into(), Value::Bool(self.default_ask.as_deref() == Some(a.id())));
                Value::Map(m)
            })
            .collect()
    }
    fn ask(&self, engine: &Engine, db: &str, question: &str, opts: &AskOptions) -> Result<AskResult> {
        if self.asks.is_empty() {
            return Err(EngineError::Unsupported(
                "ask needs a language-model provider: sign in with `ant auth login`, set ANTHROPIC_API_KEY, DEEPSEEK_API_KEY or OPENAI_API_KEY, or add a provider in the console (Agents and MCP)".into(),
            ));
        }
        self.backend(opts.provider.as_deref())?.ask(engine, db, question, opts)
    }
}

#[derive(Clone, Debug)]
pub struct Summary {
    /// `Some("<provider>:<model>")` when `ask` is available.
    pub ask: Option<String>,
    pub ask_error: Option<String>,
    /// Every configured provider as `id:model`.
    pub ask_providers: Vec<String>,
    pub embed: String,
    pub dims: usize,
}

/// Whether any credential source the SDK's `Client::from_env` can use looks
/// present: an API key or auth token, workload identity, or a saved
/// `ant auth login` profile. The SDK itself decides at request time.
pub fn credentials_present() -> bool {
    let set = |k: &str| std::env::var(k).map(|v| !v.trim().is_empty()).unwrap_or(false);
    if set("ANTHROPIC_API_KEY") || set("ANTHROPIC_AUTH_TOKEN") || set("ANTHROPIC_IDENTITY_TOKEN_FILE") || set("ANTHROPIC_IDENTITY_TOKEN") {
        return true;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let cfg = std::env::var("XDG_CONFIG_HOME").unwrap_or_else(|_| format!("{home}/.config"));
    let dir = std::path::Path::new(&cfg).join("anthropic").join("credentials");
    std::fs::read_dir(dir).map(|mut d| d.any(|e| e.map(|e| e.path().extension().map(|x| x == "json").unwrap_or(false)).unwrap_or(false))).unwrap_or(false)
}

pub fn build(cfg: &Config) -> (Provider, Summary) {
    let embedder: Arc<dyn Embedder> = match &cfg.embed {
        EmbedChoice::Local => Arc::new(LocalEmbedder::new()),
        EmbedChoice::Voyage { api_key, model } if !api_key.is_empty() => Arc::new(VoyageEmbedder::new(api_key.clone(), model.clone())),
        EmbedChoice::Voyage { .. } => Arc::new(LocalEmbedder::new()),
        EmbedChoice::OpenAi { url, api_key, model } => Arc::new(OpenAiCompatEmbedder::new(url.clone(), api_key.clone(), model.clone())),
    };
    let mut asks: Vec<Arc<dyn AskBackend>> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    if cfg.ask_enabled {
        for p in &cfg.ask_providers {
            match p.kind.as_str() {
                "anthropic" => {
                    if let Some(key) = p.resolved_key() {
                        match ::anthropic::Client::builder().api_key(key).build() {
                            Ok(client) => match AnthropicAsk::with_client(client, p.model.clone(), cfg.ask_stream, &cfg.ask_effort) {
                                Ok(a) => asks.push(Arc::new(a.with_id(p.id.clone()))),
                                Err(e) => errors.push(format!("{}: {e}", p.id)),
                            },
                            Err(e) => errors.push(format!("{}: {e}", p.id)),
                        }
                    } else if !credentials_present() {
                        errors.push(format!("{}: no Anthropic credentials: run `ant auth login` or set ANTHROPIC_API_KEY", p.id));
                    } else {
                        match AnthropicAsk::from_env(p.model.clone(), cfg.ask_stream, &cfg.ask_effort) {
                            Ok(a) => asks.push(Arc::new(a.with_id(p.id.clone()))),
                            Err(e) => errors.push(format!("{}: {e}", p.id)),
                        }
                    }
                }
                "openai" => {
                    let Some(url) = p.url.clone().filter(|u| !u.trim().is_empty()) else {
                        errors.push(format!("{}: url is required", p.id));
                        continue;
                    };
                    let Some(model) = p.model.clone().filter(|m| !m.trim().is_empty()) else {
                        errors.push(format!("{}: model is required", p.id));
                        continue;
                    };
                    asks.push(Arc::new(OpenAiCompatAsk::new(p.id.clone(), url, p.resolved_key(), model)));
                }
                other => errors.push(format!("{}: unknown provider kind '{other}' (anthropic|openai)", p.id)),
            }
        }
    }
    let default_ask = cfg.default_id();
    let provider = Provider::with_backends(embedder.clone(), asks, default_ask);
    let ask_error = if provider.asks.is_empty() {
        Some(if errors.is_empty() {
            "no language-model provider configured (ant auth login, ANTHROPIC_API_KEY, DEEPSEEK_API_KEY, OPENAI_API_KEY, ... or the console)".to_string()
        } else {
            errors.join("; ")
        })
    } else if errors.is_empty() {
        None
    } else {
        Some(errors.join("; "))
    };
    let summary = Summary {
        ask: provider.default_backend().map(|a| format!("{}:{}", a.id(), a.model())),
        ask_error,
        ask_providers: provider.asks.iter().map(|a| format!("{}:{}", a.id(), a.model())).collect(),
        embed: embedder.name(),
        dims: embedder.dims(),
    };
    (provider, summary)
}

/// Configure from the environment and the config file, and install into the engine.
pub fn install(engine: &Engine) -> Summary {
    install_with(engine, &Config::from_env())
}

pub fn install_with(engine: &Engine, cfg: &Config) -> Summary {
    let (provider, summary) = build(cfg);
    engine.set_ai(Some(Arc::new(provider)));
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_upsert_remove_and_default() {
        let mut f = AiFile::default();
        f.upsert(
            AskProviderConfig {
                id: "deepseek".into(),
                kind: "openai".into(),
                url: Some("https://api.deepseek.com/v1".into()),
                api_key: Some("k1".into()),
                model: Some("deepseek-chat".into()),
            },
            false,
        );
        assert_eq!(f.default.as_deref(), Some("deepseek"));
        // an update without a key keeps the stored key
        f.upsert(
            AskProviderConfig {
                id: "deepseek".into(),
                kind: "openai".into(),
                url: Some("https://api.deepseek.com/v1".into()),
                api_key: None,
                model: Some("deepseek-reasoner".into()),
            },
            false,
        );
        assert_eq!(f.providers[0].api_key.as_deref(), Some("k1"));
        assert_eq!(f.providers[0].model.as_deref(), Some("deepseek-reasoner"));
        f.upsert(
            AskProviderConfig {
                id: "ollama".into(),
                kind: "openai".into(),
                url: Some("http://127.0.0.1:11434/v1".into()),
                api_key: None,
                model: Some("llama3.1".into()),
            },
            true,
        );
        assert_eq!(f.default.as_deref(), Some("ollama"));
        let public = f.providers[0].public(false);
        assert!(public.as_map().unwrap().get("hasKey").unwrap().truthy());
        assert!(!mmdb_types::json::to_json(&public).to_string().contains("k1"));
        assert!(f.remove("ollama"));
        assert!(f.default.is_none());
        let cfg = Config::from_env_and_file(&f);
        assert!(cfg.ask_providers.iter().any(|p| p.id == "deepseek"));
        let (provider, summary) = build(&Config { ask_enabled: true, ..cfg });
        assert!(summary.ask_providers.iter().any(|s| s == "deepseek:deepseek-reasoner"));
        assert!(provider.ask_available());
        assert_eq!(provider.ask_providers().len(), summary.ask_providers.len());
    }

    #[test]
    fn env_key_indirection() {
        std::env::set_var("MMDB_TEST_KEY_X", "secret");
        let p = AskProviderConfig { id: "x".into(), kind: "openai".into(), url: None, api_key: Some("env:MMDB_TEST_KEY_X".into()), model: None };
        assert_eq!(p.resolved_key().as_deref(), Some("secret"));
    }
}
