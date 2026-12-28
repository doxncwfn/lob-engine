use crate::types::{Price, Side};
use thiserror::Error;

/// Errors returned by order book mutations, sequence validation, and ring buffer transport.
#[derive(Debug, Clone, Eq, PartialEq, Error)]
pub enum BookError {
    #[error("negative quantity: {qty}")]
    NegativeQty { qty: i64 },

    #[error("crossed book on {side:?} price {price:?} vs opposite best {opposite_best:?}")]
    CrossedBook {
        side: Side,
        price: Price,
        opposite_best: Price,
    },

    #[error("invalid snapshot: {reason}")]
    InvalidSnapshot { reason: &'static str },

    #[error("sequence gap: expected pu={expected_pu}, got pu={got_pu} (u={u})")]
    SequenceGap { expected_pu: u64, got_pu: u64, u: u64 },

    #[error("ring buffer is full")]
    RingBufferFull,
}
