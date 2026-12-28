use crate::types::{Price, Qty, Side, SymbolId, Venue};

/// Normalized market data event type.
#[repr(u8)]
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum EventKind {
    BookDelta = 0,
    SnapshotLevel = 1,
    SnapshotEnd = 2,
    Trade = 3,
    BookReset = 4,
    Heartbeat = 5,
}

/// Marks the final event in an exchange depth update batch.
pub const FLAG_LAST_IN_BATCH: u8 = 1 << 0;
/// For trade events, set when the buyer is the maker (sell-aggressor).
pub const FLAG_BUYER_MAKER: u8 = 1 << 1;

/// Cache-line-aligned, zero-pointer normalized market event suitable for SPSC ring buffers
/// and zero-copy binary serialization.
#[repr(C, align(64))]
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct NormalizedEvent {
    pub ts_exchange_ns: u64,
    pub ts_recv_ns: u64,
    pub seq: u64,
    pub prev_seq: u64,
    pub price: Price,
    pub qty: Qty,
    pub symbol_id: SymbolId,
    pub kind: EventKind,
    pub side: Side,
    pub venue: Venue,
    pub flags: u8,
    pub _pad: [u8; 8],
}

const _: () = assert!(core::mem::size_of::<NormalizedEvent>() == 64);
const _: () = assert!(core::mem::align_of::<NormalizedEvent>() == 64);

impl NormalizedEvent {
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub const fn book_delta(
        ts_exchange_ns: u64,
        ts_recv_ns: u64,
        seq: u64,
        prev_seq: u64,
        symbol_id: SymbolId,
        venue: Venue,
        side: Side,
        price: Price,
        qty: Qty,
        flags: u8,
    ) -> Self {
        Self {
            ts_exchange_ns,
            ts_recv_ns,
            seq,
            prev_seq,
            price,
            qty,
            symbol_id,
            kind: EventKind::BookDelta,
            side,
            venue,
            flags,
            _pad: [0u8; 8],
        }
    }

    #[inline]
    pub const fn is_last_in_batch(&self) -> bool {
        (self.flags & FLAG_LAST_IN_BATCH) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_event_layout() {
        assert_eq!(core::mem::size_of::<NormalizedEvent>(), 64);
        assert_eq!(core::mem::align_of::<NormalizedEvent>(), 64);

        let ev = NormalizedEvent::book_delta(
            1,
            2,
            10,
            9,
            SymbolId(7),
            Venue::BinanceUsdm,
            Side::Bid,
            Price(100_000),
            Qty(42),
            FLAG_LAST_IN_BATCH,
        );
        assert!(ev.is_last_in_batch());
        assert_eq!(ev.kind, EventKind::BookDelta);
    }
}
