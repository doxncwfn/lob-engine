use thiserror::Error;

/// Errors returned by binary log serialization/deserialization and replay execution.
#[derive(Debug, Error)]
pub enum ReplayError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid replay file header magic")]
    BadMagic,

    #[error("corrupt replay payload: {0}")]
    CorruptPayload(String),

    #[error("unknown enum discriminant in replay record: {field}={value}")]
    InvalidDiscriminant { field: &'static str, value: u8 },
}
