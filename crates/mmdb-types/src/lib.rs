//! mmdb-types: the universal value type system, encodings and shapes.
//!
//! Everything in mmdb is a [`Value`]. This crate holds the value model, the
//! extended-JSON wire form, the MCV binary form, the memcomparable key
//! encoding, path access, shape inference and the hybrid logical clock.

pub mod geo;
pub mod hlc;
pub mod json;
pub mod key;
pub mod mcv;
pub mod path;
pub mod shape;
pub mod time;
pub mod value;

pub use geo::Geometry;
pub use hlc::{Hlc, Timestamp};
pub use path::Path;
pub use shape::{Shape, ShapeField};
pub use value::{Document, Ref, TypeTag, Value};

#[derive(Debug, thiserror::Error)]
pub enum TypeError {
    #[error("invalid encoding: {0}")]
    Encoding(String),
    #[error("invalid path: {0}")]
    Path(String),
    #[error("invalid timestamp: {0}")]
    Time(String),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, TypeError>;
