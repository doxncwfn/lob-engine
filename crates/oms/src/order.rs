use lob_core::{Price, Qty, Side, SymbolId};

/// Caller-supplied idempotent client order identifier.
#[repr(transparent)]
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug, Default)]
pub struct ClOrdId(pub u64);

/// Explicit order lifecycle finite state machine.
///
/// Allowed transitions:
/// - `PendingNew -> Open | PartialFill | Filled | Canceled | Rejected`
/// - `Open -> PartialFill | Filled | Canceled`
/// - `PartialFill -> PartialFill | Filled | Canceled`
#[repr(u8)]
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum OrderState {
    PendingNew = 0,
    Open = 1,
    PartialFill = 2,
    Filled = 3,
    Canceled = 4,
    Rejected = 5,
}

impl OrderState {
    #[inline]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Filled | Self::Canceled | Self::Rejected)
    }

    #[inline]
    pub const fn is_active(self) -> bool {
        !self.is_terminal()
    }
}

/// New limit order submission request.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct OrderRequest {
    pub cl_ord_id: ClOrdId,
    pub symbol_id: SymbolId,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
}

/// Tracked order state stored in the pre-allocated OMS table.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Order {
    pub cl_ord_id: ClOrdId,
    pub symbol_id: SymbolId,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
    pub filled_qty: Qty,
    pub state: OrderState,
}

impl Order {
    #[inline]
    pub const fn leaves_qty(&self) -> Qty {
        Qty(self.qty.0 - self.filled_qty.0)
    }
}

/// Deterministic execution fill record.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct FillEvent {
    pub cl_ord_id: ClOrdId,
    pub ts_ns: u64,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
    pub is_maker: bool,
}
