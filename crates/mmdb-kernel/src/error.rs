#[derive(Debug, thiserror::Error)]
pub enum KernelError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("corruption: {0}")]
    Corruption(String),
    #[error("store is locked by another process")]
    Locked,
    #[error("blob not found")]
    BlobNotFound,
    #[error("store closed")]
    Closed,
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, KernelError>;

impl From<serde_json::Error> for KernelError {
    fn from(e: serde_json::Error) -> Self {
        KernelError::Corruption(format!("manifest json: {e}"))
    }
}
