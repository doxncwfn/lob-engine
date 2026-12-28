use crate::order::{ClOrdId, OrderState};
use thiserror::Error;

/// Inline pre-trade risk rejection reasons.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Error)]
pub enum RiskReject {
    #[error("kill switch is active")]
    KillSwitchActive,

    #[error("invalid order parameters (price and qty must be > 0)")]
    InvalidOrder,

    #[error("order qty exceeds max_order_qty")]
    MaxOrderQtyExceeded,

    #[error("projected position exceeds max_position")]
    MaxPositionExceeded,

    #[error("order or projected position exceeds max notional")]
    MaxNotionalExceeded,

    #[error("order price breaches fat-finger mid deviation collar")]
    FatFingerCollar,

    #[error("order would self-trade against resting own order")]
    SelfTradePrevention,

    #[error("order rate limit exceeded")]
    RateLimitExceeded,
}

/// Errors returned by OMS lifecycle operations.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Error)]
pub enum OmsError {
    #[error(transparent)]
    Risk(#[from] RiskReject),

    #[error("duplicate client order id: {0:?}")]
    DuplicateClOrdId(ClOrdId),

    #[error("unknown order id: {0:?}")]
    UnknownOrder(ClOrdId),

    #[error("invalid order state transition: {from:?} -> {to:?}")]
    InvalidTransition { from: OrderState, to: OrderState },

    #[error("fill qty {fill} exceeds leaves qty {leaves}")]
    OverFill { leaves: i64, fill: i64 },

    #[error("active order table is full")]
    OrderTableFull,
}
