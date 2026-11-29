use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum BDiffError {
    #[error("I/O error on '{path}': {source}")]
    IoPath {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serialization error: {0}")]
    Serialization(#[from] bincode::Error),

    #[error("invalid bdiff format: {0}")]
    InvalidFormat(String),

    #[error("unsafe file state in '{path}' at offset {offset:#x}: {reason}")]
    UnsafeExtent {
        path: PathBuf,
        offset: u64,
        reason: String,
    },

    #[error("base file size mismatch: expected {expected} bytes, got {actual} bytes")]
    BaseSizeMismatch { expected: u64, actual: u64 },

    #[error("{kind} checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch {
        kind: &'static str,
        expected: String,
        actual: String,
    },

    #[error("target file '{0}' already exists (pass --force to overwrite)")]
    TargetExists(PathBuf),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),
}

pub type Result<T> = std::result::Result<T, BDiffError>;

pub fn io_ctx(path: impl Into<PathBuf>, source: std::io::Error) -> BDiffError {
    BDiffError::IoPath {
        path: path.into(),
        source,
    }
}
