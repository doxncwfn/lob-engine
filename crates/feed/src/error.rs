use lob_core::BookError;
use thiserror::Error;

/// Errors returned by feed parsing, decimal conversion, transport, and sync logic.
#[derive(Debug, Error)]
pub enum FeedError {
    #[error("invalid decimal string: {0}")]
    InvalidDecimal(String),

    #[error("decimal precision loss for value '{value}' at scale {decimals}")]
    PrecisionLoss { value: String, decimals: u8 },

    #[error("json parse error: {0}")]
    JsonParse(String),

    #[error("websocket error: {0}")]
    WebSocket(String),

    #[error("http error: {0}")]
    Http(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("downstream channel closed")]
    ChannelClosed,

    #[error(transparent)]
    Book(#[from] BookError),
}
