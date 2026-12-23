//! mmdb-core: the database engine.
//!
//! Collections, documents, transactions, indexes, the pipeline language,
//! search, graph traversal, time travel, change streams, live pipelines,
//! mergeable (CRDT) collections and sync. Everything a client can do goes
//! through [`Engine`], usually via [`Engine::execute`] with a request
//! document.
#![allow(clippy::type_complexity)]

pub mod ai;
pub mod catalog;
pub mod changes;
pub mod crdt;
pub mod engine;
pub mod error;
pub mod expr;
pub mod filter;
pub mod geo_index;
pub mod hnsw;
pub mod index;
pub mod keys;
pub mod live;
pub mod pipeline;
pub mod planner;
pub mod request;
pub mod schema;
pub mod sync;
pub mod text;
pub mod txn;
pub mod update;
pub mod wasm;

pub use engine::{Engine, EngineOptions};
pub use error::{EngineError, Result};
pub use mmdb_types::{doc, Document, Value};
