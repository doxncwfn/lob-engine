use crate::queue_sim::QueueFillSim;
use lob_book::{BookLevel, L2Book};
use lob_core::{EventKind, NormalizedEvent, Price, Qty, Side, SymbolId};
use lob_oms::{ClOrdId, FillEvent, KillSwitch, Oms, OrderRequest};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Configurable deterministic feed and order-entry latency injection (`Δ_md`, `Δ_ord`).
#[derive(Copy, Clone, Default, Debug, Eq, PartialEq)]
pub struct ReplayConfig {
    pub md_latency_ns: u64,
    pub order_latency_ns: u64,
}

/// Strategy action emitted synchronously in response to a normalized event.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StrategyAction {
    Submit(OrderRequest),
    Cancel(ClOrdId),
}

/// Strategy interface invoked during deterministic tick replay.
pub trait ReplayStrategy {
    fn on_book_event(
        &mut self,
        ev: &NormalizedEvent,
        book: &dyn L2Book,
        oms: &Oms,
        now_ns: u64,
        actions: &mut Vec<StrategyAction>,
    );
}

/// Simple deterministic quoting strategy for replay validation & CLI demos (zero `f64`).
pub struct SimpleMakerStrategy {
    pub symbol_id: SymbolId,
    pub quote_qty: Qty,
    pub obi_threshold_ppm: i32,
    next_id: u64,
    active_bid: Option<(ClOrdId, Price)>,
    active_ask: Option<(ClOrdId, Price)>,
}

impl SimpleMakerStrategy {
    pub fn new(symbol_id: SymbolId, quote_qty: Qty, obi_threshold_ppm: i32) -> Self {
        Self {
            symbol_id,
            quote_qty,
            obi_threshold_ppm,
            next_id: 1,
            active_bid: None,
            active_ask: None,
        }
    }

    fn alloc_id(&mut self) -> ClOrdId {
        let id = ClOrdId(self.next_id);
        self.next_id += 1;
        id
    }
}

impl ReplayStrategy for SimpleMakerStrategy {
    fn on_book_event(
        &mut self,
        ev: &NormalizedEvent,
        book: &dyn L2Book,
        oms: &Oms,
        _now_ns: u64,
        actions: &mut Vec<StrategyAction>,
    ) {
        if !matches!(ev.kind, EventKind::BookDelta | EventKind::SnapshotEnd)
            || (ev.kind == EventKind::BookDelta && !ev.is_last_in_batch())
        {
            return;
        }
        let (Some(bb), Some(ba)) = (book.best_bid(), book.best_ask()) else {
            return;
        };
        let obi = book.top_k_obi_ppm();

        // Clear references to orders already filled/canceled.
        if let Some((id, _)) = self.active_bid
            && oms.get_active(id).is_none()
        {
            self.active_bid = None;
        }
        if let Some((id, _)) = self.active_ask
            && oms.get_active(id).is_none()
        {
            self.active_ask = None;
        }

        if obi >= self.obi_threshold_ppm {
            if let Some((id, px)) = self.active_bid
                && px != bb.price
            {
                actions.push(StrategyAction::Cancel(id));
                self.active_bid = None;
            }
            if self.active_bid.is_none() {
                let id = self.alloc_id();
                actions.push(StrategyAction::Submit(OrderRequest {
                    cl_ord_id: id,
                    symbol_id: self.symbol_id,
                    side: Side::Bid,
                    price: bb.price,
                    qty: self.quote_qty,
                }));
                self.active_bid = Some((id, bb.price));
            }
        } else if obi <= -self.obi_threshold_ppm {
            if let Some((id, px)) = self.active_ask
                && px != ba.price
            {
                actions.push(StrategyAction::Cancel(id));
                self.active_ask = None;
            }
            if self.active_ask.is_none() {
                let id = self.alloc_id();
                actions.push(StrategyAction::Submit(OrderRequest {
                    cl_ord_id: id,
                    symbol_id: self.symbol_id,
                    side: Side::Ask,
                    price: ba.price,
                    qty: self.quote_qty,
                }));
                self.active_ask = Some((id, ba.price));
            }
        }
    }
}

/// Deterministic replay output including SHA-256 digests of fills and final book/OMS state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReplayResult {
    pub events_processed: u64,
    pub orders_submitted: u64,
    pub orders_rejected: u64,
    pub fills: Vec<FillEvent>,
    pub fills_hash: [u8; 32],
    pub book_hash: [u8; 32],
    pub net_position: i64,
    pub total_bought_qty: i64,
    pub total_sold_qty: i64,
    pub realized_notional: i128,
}

#[derive(Eq, PartialEq)]
enum ScheduledPayload {
    MarketData(NormalizedEvent),
    OrderArrive(OrderRequest),
    CancelArrive(ClOrdId),
}

struct ScheduledEvent {
    ts_ns: u64,
    seq: u64,
    payload: ScheduledPayload,
}

impl Eq for ScheduledEvent {}
impl PartialEq for ScheduledEvent {
    fn eq(&self, other: &Self) -> bool {
        self.ts_ns == other.ts_ns && self.seq == other.seq
    }
}
impl Ord for ScheduledEvent {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.ts_ns, self.seq).cmp(&(other.ts_ns, other.seq))
    }
}
impl PartialOrd for ScheduledEvent {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Bit-exact deterministic replay engine interleaving latency-delayed market data and
/// order arrivals over a single priority queue.
pub struct ReplayEngine;

impl ReplayEngine {
    pub fn run<B: L2Book, S: ReplayStrategy>(
        events: &[NormalizedEvent],
        book: &mut B,
        oms: &mut Oms,
        kill_switch: &KillSwitch,
        strategy: &mut S,
        config: ReplayConfig,
    ) -> ReplayResult {
        let mut queue: BinaryHeap<Reverse<ScheduledEvent>> =
            BinaryHeap::with_capacity(events.len().min(4096));
        let mut next_seq: u64 = 0;

        for ev in events {
            let delivery_ts = ev.ts_recv_ns.saturating_add(config.md_latency_ns);
            queue.push(Reverse(ScheduledEvent {
                ts_ns: delivery_ts,
                seq: next_seq,
                payload: ScheduledPayload::MarketData(*ev),
            }));
            next_seq += 1;
        }

        let mut pending_bids: Vec<(Price, Qty)> = Vec::with_capacity(2048);
        let mut pending_asks: Vec<(Price, Qty)> = Vec::with_capacity(2048);
        let mut sim = QueueFillSim::with_capacity(64);
        let mut all_fills: Vec<FillEvent> = Vec::new();
        let mut step_fills: Vec<FillEvent> = Vec::new();
        let mut actions: Vec<StrategyAction> = Vec::new();

        let mut events_processed = 0u64;
        let mut orders_submitted = 0u64;
        let mut orders_rejected = 0u64;

        while let Some(Reverse(item)) = queue.pop() {
            let now_ns = item.ts_ns;
            match item.payload {
                ScheduledPayload::MarketData(ev) => {
                    events_processed += 1;
                    match ev.kind {
                        EventKind::BookReset => {
                            pending_bids.clear();
                            pending_asks.clear();
                            book.clear();
                        }
                        EventKind::SnapshotLevel => match ev.side {
                            Side::Bid => pending_bids.push((ev.price, ev.qty)),
                            Side::Ask => pending_asks.push((ev.price, ev.qty)),
                        },
                        EventKind::SnapshotEnd => {
                            if book
                                .apply_snapshot(&pending_bids, &pending_asks, ev.seq)
                                .is_err()
                            {
                                book.clear();
                            }
                            pending_bids.clear();
                            pending_asks.clear();
                        }
                        EventKind::BookDelta => {
                            sim.on_book_delta(ev.side, ev.price, ev.qty);
                            match ev.side {
                                Side::Bid => pending_bids.push((ev.price, ev.qty)),
                                Side::Ask => pending_asks.push((ev.price, ev.qty)),
                            }
                            if ev.is_last_in_batch() {
                                if book.apply_batch(&pending_bids, &pending_asks).is_ok() {
                                    book.set_last_update_id(ev.seq);
                                } else {
                                    book.clear();
                                }
                                pending_bids.clear();
                                pending_asks.clear();
                            }
                        }
                        EventKind::Trade => {
                            step_fills.clear();
                            sim.on_trade(ev.price, ev.qty, now_ns, &mut step_fills);
                            for fill in &step_fills {
                                if let Ok(f) = oms.on_fill(
                                    fill.cl_ord_id,
                                    fill.price,
                                    fill.qty,
                                    fill.ts_ns,
                                    fill.is_maker,
                                ) {
                                    all_fills.push(f);
                                }
                            }
                        }
                        EventKind::Heartbeat => {}
                    }

                    actions.clear();
                    strategy.on_book_event(&ev, book, oms, now_ns, &mut actions);
                    for action in &actions {
                        match *action {
                            StrategyAction::Submit(req) => {
                                if oms
                                    .submit_order(req, book.mid_price_x2(), kill_switch, now_ns)
                                    .is_ok()
                                {
                                    orders_submitted += 1;
                                    let arrive_ts = now_ns.saturating_add(config.order_latency_ns);
                                    queue.push(Reverse(ScheduledEvent {
                                        ts_ns: arrive_ts,
                                        seq: next_seq,
                                        payload: ScheduledPayload::OrderArrive(req),
                                    }));
                                    next_seq += 1;
                                } else {
                                    orders_rejected += 1;
                                }
                            }
                            StrategyAction::Cancel(id) => {
                                let arrive_ts = now_ns.saturating_add(config.order_latency_ns);
                                queue.push(Reverse(ScheduledEvent {
                                    ts_ns: arrive_ts,
                                    seq: next_seq,
                                    payload: ScheduledPayload::CancelArrive(id),
                                }));
                                next_seq += 1;
                            }
                        }
                    }
                }
                ScheduledPayload::OrderArrive(req) => {
                    if oms.on_ack(req.cl_ord_id).is_ok() {
                        step_fills.clear();
                        sim.on_order_arrived(&req, book, now_ns, &mut step_fills);
                        for fill in &step_fills {
                            if let Ok(f) = oms.on_fill(
                                fill.cl_ord_id,
                                fill.price,
                                fill.qty,
                                fill.ts_ns,
                                fill.is_maker,
                            ) {
                                all_fills.push(f);
                            }
                        }
                    }
                }
                ScheduledPayload::CancelArrive(id) => {
                    sim.cancel_order(id);
                    let _ = oms.on_cancel(id);
                }
            }
        }

        let fills_hash = hash_fills(&all_fills);
        let book_hash = hash_book_and_oms(book, oms);

        ReplayResult {
            events_processed,
            orders_submitted,
            orders_rejected,
            fills: all_fills,
            fills_hash,
            book_hash,
            net_position: oms.net_position(),
            total_bought_qty: oms.total_bought_qty(),
            total_sold_qty: oms.total_sold_qty(),
            realized_notional: oms.realized_notional(),
        }
    }
}

fn hash_fills(fills: &[FillEvent]) -> [u8; 32] {
    let mut h = Sha256::new();
    for f in fills {
        h.update(f.cl_ord_id.0.to_le_bytes());
        h.update(f.ts_ns.to_le_bytes());
        h.update([f.side as u8]);
        h.update(f.price.0.to_le_bytes());
        h.update(f.qty.0.to_le_bytes());
        h.update([u8::from(f.is_maker)]);
    }
    h.finalize().into()
}

fn hash_book_and_oms<B: L2Book>(book: &B, oms: &Oms) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(book.last_update_id().to_le_bytes());
    h.update((book.bid_depth() as u64).to_le_bytes());
    h.update((book.ask_depth() as u64).to_le_bytes());
    h.update(book.mid_price_x2().unwrap_or(i64::MIN).to_le_bytes());
    h.update(book.microprice_scaled().unwrap_or(i64::MIN).to_le_bytes());
    h.update(book.top_k_obi_ppm().to_le_bytes());

    let mut levels = [BookLevel::default(); 5];
    for side in [Side::Bid, Side::Ask] {
        let n = book.top_k_levels(side, &mut levels);
        h.update((n as u64).to_le_bytes());
        for lvl in &levels[..n] {
            h.update(lvl.price.0.to_le_bytes());
            h.update(lvl.qty.0.to_le_bytes());
        }
    }

    h.update(oms.net_position().to_le_bytes());
    h.update(oms.total_bought_qty().to_le_bytes());
    h.update(oms.total_sold_qty().to_le_bytes());
    h.update(oms.realized_notional().to_le_bytes());
    h.finalize().into()
}
