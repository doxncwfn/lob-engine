use crate::traits::{RawDepthSnapshot, RawTrade};
use lob_core::{
    EventKind, FLAG_BUYER_MAKER, FLAG_LAST_IN_BATCH, NormalizedEvent, Price, Qty, Side, SymbolId,
    Venue,
};

/// Converts a full `RawDepthSnapshot` into normalized `BookReset` + `SnapshotLevel`s +
/// `SnapshotEnd` events.
pub fn emit_snapshot_events(
    snapshot: &RawDepthSnapshot,
    symbol_id: SymbolId,
    venue: Venue,
    out: &mut Vec<NormalizedEvent>,
) {
    let seq = snapshot.last_update_id;
    let make = |kind, side, price, qty, flags| NormalizedEvent {
        ts_exchange_ns: 0,
        ts_recv_ns: snapshot.ts_recv_ns,
        seq,
        prev_seq: 0,
        price,
        qty,
        symbol_id,
        kind,
        side,
        venue,
        flags,
        _pad: [0u8; 8],
    };

    out.push(make(
        EventKind::BookReset,
        Side::Bid,
        Price(0),
        Qty::ZERO,
        0,
    ));
    for &(p, q) in &snapshot.bids {
        out.push(make(EventKind::SnapshotLevel, Side::Bid, p, q, 0));
    }
    for &(p, q) in &snapshot.asks {
        out.push(make(EventKind::SnapshotLevel, Side::Ask, p, q, 0));
    }
    out.push(make(
        EventKind::SnapshotEnd,
        Side::Bid,
        Price(0),
        Qty::ZERO,
        FLAG_LAST_IN_BATCH,
    ));
}

/// Helper converting a `RawTrade` into a `NormalizedEvent`.
pub fn trade_to_event(trade: &RawTrade, symbol_id: SymbolId, venue: Venue) -> NormalizedEvent {
    let (side, flags) = if trade.is_buyer_maker {
        (Side::Ask, FLAG_BUYER_MAKER)
    } else {
        (Side::Bid, 0)
    };
    NormalizedEvent {
        ts_exchange_ns: trade.ts_exchange_ns,
        ts_recv_ns: trade.ts_recv_ns,
        seq: trade.trade_id,
        prev_seq: 0,
        price: trade.price,
        qty: trade.qty,
        symbol_id,
        kind: EventKind::Trade,
        side,
        venue,
        flags,
        _pad: [0u8; 8],
    }
}
