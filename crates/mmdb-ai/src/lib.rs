//! mmdb-ai: AI providers for the mmdb engine.
//!
//! * Embeddings: a local hashing embedder (offline), Voyage AI, or any
//!   OpenAI-compatible `/embeddings` endpoint.
//! * `ask`: natural-language questions answered by Claude through the
//!   official `anthropic` SDK, with a tool loop over mmdb requests.
//!
//! Install into an engine with [`install`] (configuration from environment
//! variables) or [`install_with`].
//!
//! Environment variables:
//! - `ANTHROPIC_API_KEY` (or the `ant auth login` sign-in) enables `ask`;
//!   `MMDB_ASK_MODEL` overrides the model (default `claude-opus-5-6`);
//!   `MMDB_ASK_EFFORT` low|medium|high|xhigh|max (default medium);
//!   `MMDB_ASK_STREAM=0` disables streaming.
//! - `MMDB_EMBED_PROVIDER` local|voyage|openai (default: voyage if
//!   `VOYAGE_API_KEY` is set, openai if `MMDB_EMBED_URL` is set, else local);
//!   `VOYAGE_API_KEY`, `MMDB_EMBED_URL`, `MMDB_EMBED_API_KEY`, `MMDB_EMBED_MODEL`.

pub mod ask;
pub mod embed;

use std::sync::Arc;

use mmdb_core::ai::{AiProvider, AskOptions, AskResult};
use mmdb_core::{Engine, EngineError, Result};

pub use ask::AnthropicAsk;
pub use embed::{Embedder, LocalEmbedder, OpenAiCompatEmbedder, VoyageEmbedder};

#[derive(Clone, Debug)]
pub enum EmbedChoice {
    Local,
    Voyage { api_key: String, model: Option<String> },
    OpenAi { url: String, api_key: Option<String>, model: Option<String> },
}

#[derive(Clone, Debug)]
pub struct Config {
    pub ask_model: Option<String>,
    pub ask_effort: String,
    pub ask_stream: bool,
    /// Try to enable `ask` (needs Anthropic credentials).
    pub ask_enabled: bool,
    pub embed: EmbedChoice,
}

impl Config {
    pub fn from_env() -> Config {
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
        Config {
            ask_model: env("MMDB_ASK_MODEL"),
            ask_effort: env("MMDB_ASK_EFFORT").unwrap_or_else(|| "medium".into()),
            ask_stream: env("MMDB_ASK_STREAM").map(|v| v != "0" && v != "false").unwrap_or(true),
            ask_enabled: true,
            embed,
        }
    }
}

/// The provider the engine talks to: an embedder plus, when credentials
/// exist, Claude for `ask`.
pub struct Provider {
    embedder: Arc<dyn Embedder>,
    ask: Option<AnthropicAsk>,
}

impl Provider {
    pub fn new(embedder: Arc<dyn Embedder>, ask: Option<AnthropicAsk>) -> Provider {
        Provider { embedder, ask }
    }
}

impl AiProvider for Provider {
    fn name(&self) -> String {
        match &self.ask {
            Some(a) => format!("anthropic:{}", a.model()),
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
        self.ask.is_some()
    }
    fn ask(&self, engine: &Engine, db: &str, question: &str, opts: &AskOptions) -> Result<AskResult> {
        match &self.ask {
            Some(a) => a.ask(engine, db, question, opts),
            None => Err(EngineError::Unsupported("ask needs Anthropic credentials: run `ant auth login` or set ANTHROPIC_API_KEY, then restart".into())),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Summary {
    /// `Some(model)` when `ask` is available.
    pub ask: Option<String>,
    pub ask_error: Option<String>,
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
    std::path::Path::new(&cfg).join("anthropic").join("credentials").is_dir()
}

pub fn build(cfg: &Config) -> (Provider, Summary) {
    let embedder: Arc<dyn Embedder> = match &cfg.embed {
        EmbedChoice::Local => Arc::new(LocalEmbedder::new()),
        EmbedChoice::Voyage { api_key, model } if !api_key.is_empty() => Arc::new(VoyageEmbedder::new(api_key.clone(), model.clone())),
        EmbedChoice::Voyage { .. } => Arc::new(LocalEmbedder::new()),
        EmbedChoice::OpenAi { url, api_key, model } => Arc::new(OpenAiCompatEmbedder::new(url.clone(), api_key.clone(), model.clone())),
    };
    let (ask, ask_error) = if cfg.ask_enabled && !credentials_present() {
        (None, Some("no Anthropic credentials: run `ant auth login` or set ANTHROPIC_API_KEY".to_string()))
    } else if cfg.ask_enabled {
        match AnthropicAsk::from_env(cfg.ask_model.clone(), cfg.ask_stream, &cfg.ask_effort) {
            Ok(a) => (Some(a), None),
            Err(e) => (None, Some(e.to_string())),
        }
    } else {
        (None, None)
    };
    let summary = Summary { ask: ask.as_ref().map(|a| a.model().to_string()), ask_error, embed: embedder.name(), dims: embedder.dims() };
    (Provider::new(embedder, ask), summary)
}

/// Configure from the environment and install into the engine.
pub fn install(engine: &Engine) -> Summary {
    install_with(engine, &Config::from_env())
}

pub fn install_with(engine: &Engine, cfg: &Config) -> Summary {
    let (provider, summary) = build(cfg);
    engine.set_ai(Some(Arc::new(provider)));
    summary
}
