#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("kernel: {0}")]
    Kernel(#[from] mmdb_kernel::KernelError),
    #[error("type: {0}")]
    Type(#[from] mmdb_types::TypeError),
    #[error("collection not found: {0}")]
    NoCollection(String),
    #[error("collection already exists: {0}")]
    CollectionExists(String),
    #[error("index not found: {0}")]
    NoIndex(String),
    #[error("document not found")]
    NotFound,
    #[error("duplicate key for unique index {index}: {value}")]
    Duplicate { index: String, value: String },
    #[error("write conflict: {0}")]
    Conflict(String),
    #[error("snapshot too old")]
    SnapshotTooOld,
    #[error("validation failed: {0}")]
    Validation(String),
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("blob not found")]
    BlobNotFound,
    #[error("store is read-only (replica or follower)")]
    ReadOnly,
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, EngineError>;

impl EngineError {
    pub fn bad<S: Into<String>>(s: S) -> EngineError {
        EngineError::BadRequest(s.into())
    }
    /// HTTP-style status for the error class.
    pub fn status(&self) -> u16 {
        match self {
            EngineError::NoCollection(_) | EngineError::NoIndex(_) | EngineError::NotFound | EngineError::BlobNotFound => 404,
            EngineError::Duplicate { .. } | EngineError::Conflict(_) | EngineError::CollectionExists(_) => 409,
            EngineError::Validation(_) | EngineError::BadRequest(_) | EngineError::Type(_) => 400,
            EngineError::Unsupported(_) => 501,
            EngineError::SnapshotTooOld => 410,
            EngineError::ReadOnly => 503,
            _ => 500,
        }
    }
    pub fn code(&self) -> &'static str {
        match self {
            EngineError::Kernel(_) => "kernel",
            EngineError::Type(_) => "type",
            EngineError::NoCollection(_) => "no_collection",
            EngineError::CollectionExists(_) => "collection_exists",
            EngineError::NoIndex(_) => "no_index",
            EngineError::NotFound => "not_found",
            EngineError::Duplicate { .. } => "duplicate",
            EngineError::Conflict(_) => "conflict",
            EngineError::SnapshotTooOld => "snapshot_too_old",
            EngineError::Validation(_) => "validation",
            EngineError::BadRequest(_) => "bad_request",
            EngineError::Unsupported(_) => "unsupported",
            EngineError::BlobNotFound => "blob_not_found",
            EngineError::ReadOnly => "read_only",
            EngineError::Other(_) => "error",
        }
    }
}

impl From<std::io::Error> for EngineError {
    fn from(e: std::io::Error) -> Self {
        EngineError::Kernel(mmdb_kernel::KernelError::Io(e))
    }
}

impl From<serde_json::Error> for EngineError {
    fn from(e: serde_json::Error) -> Self {
        EngineError::BadRequest(format!("json: {e}"))
    }
}
