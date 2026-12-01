use std::io;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("UDF: {0}")]
    Udf(String),
    #[error("WIM: {0}")]
    Wim(String),
    #[error("drive: {0}")]
    Drive(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("verification failed: {0}")]
    Verify(String),
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
