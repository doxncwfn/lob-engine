use crate::traits::{RawDepthDelta, RawDepthSnapshot, RawTrade};
use lob_core::{
    EventKind, FLAG_BUYER_MAKER, FLAG_LAST_IN_BATCH, NormalizedEvent, Price, Qty, Side, SymbolId,
    Venue,
};
use std::collections::VecDeque;

const DEFAULT_MAX_BUFFER: usize = 4_096;

/// Binance USD-M Futures order book synchronization state.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum SyncState {
    Buffering,
    AwaitFirstAligned { last_update_id: u64 },
    Synced { prev_u: u64 },
}

/// Control directive returned to the I/O runner after each FSM transition.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum FsmAction {
    Continue,
    NeedResync,
}

/// Exact Binance USD-M Futures depth sync state machine:
/// 1. Buffer WS `depthUpdate` deltas while awaiting REST snapshot.
/// 2. Discard buffered deltas with `u < lastUpdateId`.
/// 3. Require the first aligned delta to satisfy `U <= lastUpdateId && u >= lastUpdateId`.
/// 4. Validate every subsequent delta with `pu == prev_u && u > prev_u`.
/// 5. On any gap, duplicate/regression, stale snapshot, or buffer overflow, emit
///    `BookReset`, wipe buffer, return to `Buffering`, and request `NeedResync`.
pub struct BinanceSyncFsm {
    symbol_id: SymbolId,
    venue: Venue,
    state: SyncState,
    buffer: VecDeque<RawDepthDelta>,
    max_buffer: usize,
}

impl BinanceSyncFsm {
    pub fn new(symbol_id: SymbolId) -> Self {
        Self::with_max_buffer(symbol_id, DEFAULT_MAX_BUFFER)
    }

    pub fn with_max_buffer(symbol_id: SymbolId, max_buffer: usize) -> Self {
        Self {
            symbol_id,
            venue: Venue::BinanceUsdm,
            state: SyncState::Buffering,
            buffer: VecDeque::with_capacity(max_buffer.min(256)),
            max_buffer,
        }
    }

    #[inline]
    pub fn state(&self) -> SyncState {
        self.state
    }

    #[inline]
    pub fn buffered_len(&self) -> usize {
        self.buffer.len()
    }

    pub fn reset(&mut self, ts_recv_ns: u64, seq: u64, out: &mut Vec<NormalizedEvent>) {
        self.buffer.clear();
        self.state = SyncState::Buffering;
        out.push(self.make_event(
            EventKind::BookReset,
            0,
            ts_recv_ns,
            seq,
            0,
            Side::Bid,
            Price(0),
            Qty::ZERO,
            0,
        ));
    }

    pub fn on_snapshot(
        &mut self,
        snapshot: RawDepthSnapshot,
        out: &mut Vec<NormalizedEvent>,
    ) -> FsmAction {
        let last_id = snapshot.last_update_id;

        // Discard buffered deltas strictly older than the snapshot.
        while let Some(front) = self.buffer.front() {
            if front.final_u < last_id {
                self.buffer.pop_front();
            } else {
                break;
            }
        }

        // Reject stale snapshot before emitting snapshot levels over the ring buffer.
        if let Some(front) = self.buffer.front()
            && !(front.first_u <= last_id && front.final_u >= last_id)
        {
            self.reset(snapshot.ts_recv_ns, last_id, out);
            return FsmAction::NeedResync;
        }

        self.emit_snapshot(&snapshot, out);

        let Some(first) = self.buffer.pop_front() else {
            self.state = SyncState::AwaitFirstAligned {
                last_update_id: last_id,
            };
            return FsmAction::Continue;
        };

        self.emit_delta(&first, out);
        let mut prev_u = first.final_u;
        self.state = SyncState::Synced { prev_u };

        while let Some(delta) = self.buffer.pop_front() {
            if delta.prev_u == prev_u && delta.final_u > prev_u {
                self.emit_delta(&delta, out);
                prev_u = delta.final_u;
                self.state = SyncState::Synced { prev_u };
            } else {
                self.reset(delta.ts_recv_ns, delta.final_u, out);
                return FsmAction::NeedResync;
            }
        }

        FsmAction::Continue
    }

    pub fn on_delta(
        &mut self,
        delta: RawDepthDelta,
        out: &mut Vec<NormalizedEvent>,
    ) -> FsmAction {
        match self.state {
            SyncState::Buffering => {
                if self.buffer.len() >= self.max_buffer {
                    let ts = delta.ts_recv_ns;
                    let seq = delta.final_u;
                    self.reset(ts, seq, out);
                    return FsmAction::NeedResync;
                }
                self.buffer.push_back(delta);
                FsmAction::Continue
            }
            SyncState::AwaitFirstAligned { last_update_id } => {
                if delta.final_u < last_update_id {
                    return FsmAction::Continue;
                }
                if delta.first_u <= last_update_id && delta.final_u >= last_update_id {
                    self.emit_delta(&delta, out);
                    self.state = SyncState::Synced {
                        prev_u: delta.final_u,
                    };
                    FsmAction::Continue
                } else {
                    self.reset(delta.ts_recv_ns, delta.final_u, out);
                    FsmAction::NeedResync
                }
            }
            SyncState::Synced { prev_u } => {
                if delta.prev_u == prev_u && delta.final_u > prev_u {
                    self.emit_delta(&delta, out);
                    self.state = SyncState::Synced {
                        prev_u: delta.final_u,
                    };
                    FsmAction::Continue
                } else {
                    self.reset(delta.ts_recv_ns, delta.final_u, out);
                    FsmAction::NeedResync
                }
            }
        }
    }

    pub fn on_trade(&self, trade: &RawTrade, out: &mut Vec<NormalizedEvent>) {
        if !matches!(self.state, SyncState::Synced { .. }) {
            return;
        }
        let (side, flags) = if trade.is_buyer_maker {
            (Side::Ask, FLAG_BUYER_MAKER)
        } else {
            (Side::Bid, 0)
        };
        out.push(self.make_event(
            EventKind::Trade,
            trade.ts_exchange_ns,
            trade.ts_recv_ns,
            trade.trade_id,
            0,
            side,
            trade.price,
            trade.qty,
            flags,
        ));
    }

    fn emit_snapshot(&self, snapshot: &RawDepthSnapshot, out: &mut Vec<NormalizedEvent>) {
        let last_id = snapshot.last_update_id;
        out.push(self.make_event(
            EventKind::BookReset,
            0,
            snapshot.ts_recv_ns,
            last_id,
            0,
            Side::Bid,
            Price(0),
            Qty::ZERO,
            0,
        ));
        for &(price, qty) in &snapshot.bids {
            out.push(self.make_event(
                EventKind::SnapshotLevel,
                0,
                snapshot.ts_recv_ns,
                last_id,
                0,
                Side::Bid,
                price,
                qty,
                0,
            ));
        }
        for &(price, qty) in &snapshot.asks {
            out.push(self.make_event(
                EventKind::SnapshotLevel,
                0,
                snapshot.ts_recv_ns,
                last_id,
                0,
                Side::Ask,
                price,
                qty,
                0,
            ));
        }
        out.push(self.make_event(
            EventKind::SnapshotEnd,
            0,
            snapshot.ts_recv_ns,
            last_id,
            0,
            Side::Bid,
            Price(0),
            Qty::ZERO,
            FLAG_LAST_IN_BATCH,
        ));
    }

    fn emit_delta(&self, delta: &RawDepthDelta, out: &mut Vec<NormalizedEvent>) {
        let total = delta.bids.len() + delta.asks.len();
        if total == 0 {
            return;
        }
        let mut idx = 0usize;
        for &(price, qty) in &delta.bids {
            idx += 1;
            let flags = if idx == total { FLAG_LAST_IN_BATCH } else { 0 };
            out.push(self.make_event(
                EventKind::BookDelta,
                delta.ts_exchange_ns,
                delta.ts_recv_ns,
                delta.final_u,
                delta.prev_u,
                Side::Bid,
                price,
                qty,
                flags,
            ));
        }
        for &(price, qty) in &delta.asks {
            idx += 1;
            let flags = if idx == total { FLAG_LAST_IN_BATCH } else { 0 };
            out.push(self.make_event(
                EventKind::BookDelta,
                delta.ts_exchange_ns,
                delta.ts_recv_ns,
                delta.final_u,
                delta.prev_u,
                Side::Ask,
                price,
                qty,
                flags,
            ));
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn make_event(
        &self,
        kind: EventKind,
        ts_exchange_ns: u64,
        ts_recv_ns: u64,
        seq: u64,
        prev_seq: u64,
        side: Side,
        price: Price,
        qty: Qty,
        flags: u8,
    ) -> NormalizedEvent {
        NormalizedEvent {
            ts_exchange_ns,
            ts_recv_ns,
            seq,
            prev_seq,
            price,
            qty,
            symbol_id: self.symbol_id,
            kind,
            side,
            venue: self.venue,
            flags,
            _pad: [0u8; 8],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta(u0: u64, u1: u64, pu: u64, bids: Vec<(i64, i64)>) -> RawDepthDelta {
        RawDepthDelta {
            ts_exchange_ns: 1,
            ts_recv_ns: 2,
            first_u: u0,
            final_u: u1,
            prev_u: pu,
            bids: bids.into_iter().map(|(p, q)| (Price(p), Qty(q))).collect(),
            asks: Vec::new(),
        }
    }

    fn snap(last_id: u64) -> RawDepthSnapshot {
        RawDepthSnapshot {
            ts_recv_ns: 10,
            last_update_id: last_id,
            bids: vec![(Price(100), Qty(10))],
            asks: vec![(Price(101), Qty(10))],
        }
    }

    #[test]
    fn discards_old_aligns_first_and_validates_pu_chain() {
        let mut fsm = BinanceSyncFsm::new(SymbolId(1));
        let mut out = Vec::new();

        assert_eq!(fsm.on_delta(delta(90, 99, 89, vec![(99, 1)]), &mut out), FsmAction::Continue);
        assert_eq!(fsm.on_delta(delta(100, 105, 99, vec![(100, 20)]), &mut out), FsmAction::Continue);
        assert_eq!(fsm.on_delta(delta(106, 110, 105, vec![(98, 5)]), &mut out), FsmAction::Continue);
        assert!(out.is_empty());

        assert_eq!(fsm.on_snapshot(snap(102), &mut out), FsmAction::Continue);
        assert_eq!(fsm.state(), SyncState::Synced { prev_u: 110 });
        assert_eq!(out[0].kind, EventKind::BookReset);
        assert!(out.iter().any(|e| e.kind == EventKind::SnapshotEnd && e.seq == 102));
        // Old delta u=99 must be discarded.
        assert!(!out.iter().any(|e| e.kind == EventKind::BookDelta && e.seq == 99));
        // Aligned delta u=105 and chained delta u=110 must both be emitted.
        assert!(out.iter().any(|e| e.kind == EventKind::BookDelta && e.seq == 105));
        assert!(out.iter().any(|e| e.kind == EventKind::BookDelta && e.seq == 110));
    }

    #[test]
    fn gap_and_regression_trigger_reset_and_resync() {
        let mut fsm = BinanceSyncFsm::new(SymbolId(1));
        let mut out = Vec::new();
        assert_eq!(fsm.on_snapshot(snap(100), &mut out), FsmAction::Continue);
        assert_eq!(fsm.state(), SyncState::AwaitFirstAligned { last_update_id: 100 });

        assert_eq!(fsm.on_delta(delta(98, 102, 97, vec![(100, 12)]), &mut out), FsmAction::Continue);
        assert_eq!(fsm.state(), SyncState::Synced { prev_u: 102 });

        // Empty frame with valid pu still advances prev_u without panicking.
        assert_eq!(fsm.on_delta(delta(103, 103, 102, vec![]), &mut out), FsmAction::Continue);
        assert_eq!(fsm.state(), SyncState::Synced { prev_u: 103 });

        // Gap: pu=104 != prev_u=103.
        out.clear();
        assert_eq!(fsm.on_delta(delta(105, 106, 104, vec![(100, 5)]), &mut out), FsmAction::NeedResync);
        assert_eq!(fsm.state(), SyncState::Buffering);
        assert_eq!(out.last().unwrap().kind, EventKind::BookReset);

        // Regression u <= prev_u.
        out.clear();
        assert_eq!(fsm.on_snapshot(snap(200), &mut out), FsmAction::Continue);
        assert_eq!(fsm.on_delta(delta(200, 205, 199, vec![]), &mut out), FsmAction::Continue);
        out.clear();
        assert_eq!(fsm.on_delta(delta(205, 205, 205, vec![]), &mut out), FsmAction::NeedResync);
        assert_eq!(fsm.state(), SyncState::Buffering);
    }

    #[test]
    fn stale_snapshot_rejected_without_emitting_levels() {
        let mut fsm = BinanceSyncFsm::new(SymbolId(1));
        let mut out = Vec::new();
        fsm.on_delta(delta(200, 205, 199, vec![(100, 1)]), &mut out);
        assert_eq!(fsm.on_snapshot(snap(150), &mut out), FsmAction::NeedResync);
        assert_eq!(fsm.state(), SyncState::Buffering);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, EventKind::BookReset);
    }
}
