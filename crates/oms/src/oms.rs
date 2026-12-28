use crate::error::OmsError;
use crate::order::{ClOrdId, FillEvent, Order, OrderRequest, OrderState};
use crate::risk::{KillSwitch, RiskConfig, RiskContext, RiskGate};
use lob_core::{Price, Qty, Side};

const EMPTY_ID: u64 = u64::MAX;

#[derive(Copy, Clone)]
enum Slot {
    Empty,
    Occupied(Order),
}

/// Fixed-capacity open-addressing hash set of recently retired `ClOrdId`s with
/// ring-buffer eviction and backward-shift deletion (strictly O(1), zero allocs,
/// zero tombstones).
struct TerminalIdRing {
    table: Box<[u64]>,
    ring: Box<[u64]>,
    cursor: usize,
    mask: usize,
}

impl TerminalIdRing {
    fn new(ring_capacity: usize) -> Self {
        let ring_cap = ring_capacity.max(16).next_power_of_two();
        let table_cap = ring_cap * 4;
        Self {
            table: vec![EMPTY_ID; table_cap].into_boxed_slice(),
            ring: vec![EMPTY_ID; ring_cap].into_boxed_slice(),
            cursor: 0,
            mask: table_cap - 1,
        }
    }

    #[inline]
    fn hash(id: u64) -> usize {
        // SplitMix64 finalizer for uniform probing across sequential IDs.
        let mut z = id.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) as usize
    }

    #[inline]
    fn contains(&self, id: u64) -> bool {
        if id == EMPTY_ID {
            return false;
        }
        let mut idx = Self::hash(id) & self.mask;
        loop {
            let entry = self.table[idx];
            if entry == EMPTY_ID {
                return false;
            }
            if entry == id {
                return true;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    fn insert_ring(&mut self, id: u64) {
        if id == EMPTY_ID {
            return;
        }
        let evicted = self.ring[self.cursor];
        if evicted != EMPTY_ID {
            self.remove_table(evicted);
        }
        self.ring[self.cursor] = id;
        self.cursor = (self.cursor + 1) & (self.ring.len() - 1);
        self.insert_table(id);
    }

    #[inline]
    fn insert_table(&mut self, id: u64) {
        let mut idx = Self::hash(id) & self.mask;
        loop {
            let entry = self.table[idx];
            if entry == EMPTY_ID || entry == id {
                self.table[idx] = id;
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    fn remove_table(&mut self, id: u64) {
        let mut idx = Self::hash(id) & self.mask;
        loop {
            let entry = self.table[idx];
            if entry == EMPTY_ID {
                return;
            }
            if entry == id {
                break;
            }
            idx = (idx + 1) & self.mask;
        }

        // Backward-shift deletion preserves probe chains without tombstones.
        let mut hole = idx;
        loop {
            idx = (idx + 1) & self.mask;
            let entry = self.table[idx];
            if entry == EMPTY_ID {
                self.table[hole] = EMPTY_ID;
                return;
            }
            let ideal = Self::hash(entry) & self.mask;
            let should_move = if hole < idx {
                ideal <= hole || ideal > idx
            } else {
                ideal <= hole && ideal > idx
            };
            if should_move {
                self.table[hole] = entry;
                hole = idx;
            }
        }
    }
}

/// Pre-allocated single-threaded Order Management System with inline Pre-Trade Risk Gate.
///
/// Zero heap allocations occur after `Oms::new()`. Active orders live in a fixed-size
/// open-addressing hash table; retired orders move to a bounded O(1) `TerminalIdRing`
/// preserving `ClOrdId` idempotency across active + recently retired orders.
pub struct Oms {
    slots: Box<[Slot]>,
    mask: usize,
    max_active: usize,
    active_count: usize,
    terminal_ids: TerminalIdRing,
    risk: RiskGate,
    net_position: i64,
    open_bid_qty: i64,
    open_ask_qty: i64,
    best_own_bid: Option<Price>,
    best_own_ask: Option<Price>,
    total_bought_qty: i64,
    total_sold_qty: i64,
    realized_notional: i128,
}

impl Oms {
    pub fn new(capacity: usize, risk_config: RiskConfig) -> Self {
        let cap = capacity.max(16).next_power_of_two();
        // Keep active load factor <= 0.5 for predictable single-probe lookups.
        let table_cap = cap * 2;
        Self {
            slots: vec![Slot::Empty; table_cap].into_boxed_slice(),
            mask: table_cap - 1,
            max_active: cap,
            active_count: 0,
            terminal_ids: TerminalIdRing::new(cap),
            risk: RiskGate::new(risk_config),
            net_position: 0,
            open_bid_qty: 0,
            open_ask_qty: 0,
            best_own_bid: None,
            best_own_ask: None,
            total_bought_qty: 0,
            total_sold_qty: 0,
            realized_notional: 0,
        }
    }

    #[inline]
    pub fn risk_config(&self) -> &RiskConfig {
        self.risk.config()
    }

    #[inline]
    pub fn active_count(&self) -> usize {
        self.active_count
    }

    #[inline]
    pub fn net_position(&self) -> i64 {
        self.net_position
    }

    #[inline]
    pub fn open_bid_qty(&self) -> i64 {
        self.open_bid_qty
    }

    #[inline]
    pub fn open_ask_qty(&self) -> i64 {
        self.open_ask_qty
    }

    #[inline]
    pub fn total_bought_qty(&self) -> i64 {
        self.total_bought_qty
    }

    #[inline]
    pub fn total_sold_qty(&self) -> i64 {
        self.total_sold_qty
    }

    #[inline]
    pub fn realized_notional(&self) -> i128 {
        self.realized_notional
    }

    #[inline]
    fn find_slot(&self, id: ClOrdId) -> Option<usize> {
        let mut idx = TerminalIdRing::hash(id.0) & self.mask;
        loop {
            match self.slots[idx] {
                Slot::Empty => return None,
                Slot::Occupied(order) if order.cl_ord_id == id => return Some(idx),
                Slot::Occupied(_) => {}
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    fn probe_or_insert_slot(&self, id: ClOrdId) -> Result<usize, usize> {
        let mut idx = TerminalIdRing::hash(id.0) & self.mask;
        loop {
            match self.slots[idx] {
                Slot::Empty => return Ok(idx),
                Slot::Occupied(order) if order.cl_ord_id == id => return Err(idx),
                Slot::Occupied(_) => {}
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    pub fn get_active(&self, cl_ord_id: ClOrdId) -> Option<&Order> {
        let idx = self.find_slot(cl_ord_id)?;
        match &self.slots[idx] {
            Slot::Occupied(order) => Some(order),
            _ => None,
        }
    }

    #[inline]
    pub fn best_own_bid(&self) -> Option<Price> {
        self.best_own_bid
    }

    #[inline]
    pub fn best_own_ask(&self) -> Option<Price> {
        self.best_own_ask
    }

    #[cold]
    fn recompute_best_own_bid(&mut self) {
        if self.open_bid_qty == 0 {
            self.best_own_bid = None;
            return;
        }
        let mut best: Option<Price> = None;
        for slot in &self.slots {
            if let Slot::Occupied(o) = slot
                && o.side == Side::Bid
                && best.is_none_or(|b| o.price.0 > b.0)
            {
                best = Some(o.price);
            }
        }
        self.best_own_bid = best;
    }

    #[cold]
    fn recompute_best_own_ask(&mut self) {
        if self.open_ask_qty == 0 {
            self.best_own_ask = None;
            return;
        }
        let mut best: Option<Price> = None;
        for slot in &self.slots {
            if let Slot::Occupied(o) = slot
                && o.side == Side::Ask
                && best.is_none_or(|a| o.price.0 < a.0)
            {
                best = Some(o.price);
            }
        }
        self.best_own_ask = best;
    }

    #[inline]
    pub fn iter_active(&self) -> impl Iterator<Item = &Order> {
        self.slots.iter().filter_map(|s| match s {
            Slot::Occupied(o) => Some(o),
            _ => None,
        })
    }

    #[inline]
    pub fn submit_order(
        &mut self,
        req: OrderRequest,
        mid_x2: Option<i64>,
        kill_switch: &KillSwitch,
        now_ns: u64,
    ) -> Result<(), OmsError> {
        let Ok(insert_idx) = self.probe_or_insert_slot(req.cl_ord_id) else {
            return Err(OmsError::DuplicateClOrdId(req.cl_ord_id));
        };
        if self.terminal_ids.contains(req.cl_ord_id.0) {
            return Err(OmsError::DuplicateClOrdId(req.cl_ord_id));
        }
        if self.active_count >= self.max_active {
            return Err(OmsError::OrderTableFull);
        }

        let (best_own_bid, best_own_ask) = match req.side {
            Side::Bid => (None, self.best_own_ask()),
            Side::Ask => (self.best_own_bid(), None),
        };
        let ctx = RiskContext {
            mid_x2,
            net_position: self.net_position,
            open_bid_qty: self.open_bid_qty,
            open_ask_qty: self.open_ask_qty,
            best_own_bid,
            best_own_ask,
        };
        self.risk.check(&req, &ctx, kill_switch, now_ns)?;

        self.slots[insert_idx] = Slot::Occupied(Order {
            cl_ord_id: req.cl_ord_id,
            symbol_id: req.symbol_id,
            side: req.side,
            price: req.price,
            qty: req.qty,
            filled_qty: Qty::ZERO,
            state: OrderState::PendingNew,
        });
        self.active_count += 1;
        match req.side {
            Side::Bid => {
                self.open_bid_qty += req.qty.0;
                if self.best_own_bid.is_none_or(|b| req.price.0 > b.0) {
                    self.best_own_bid = Some(req.price);
                }
            }
            Side::Ask => {
                self.open_ask_qty += req.qty.0;
                if self.best_own_ask.is_none_or(|a| req.price.0 < a.0) {
                    self.best_own_ask = Some(req.price);
                }
            }
        }
        Ok(())
    }

    #[inline]
    pub fn on_ack(&mut self, cl_ord_id: ClOrdId) -> Result<(), OmsError> {
        let idx = self
            .find_slot(cl_ord_id)
            .ok_or(OmsError::UnknownOrder(cl_ord_id))?;
        let Slot::Occupied(order) = &mut self.slots[idx] else {
            return Err(OmsError::UnknownOrder(cl_ord_id));
        };
        if order.state != OrderState::PendingNew {
            return Err(OmsError::InvalidTransition {
                from: order.state,
                to: OrderState::Open,
            });
        }
        order.state = OrderState::Open;
        Ok(())
    }

    #[inline]
    pub fn on_reject(&mut self, cl_ord_id: ClOrdId) -> Result<(), OmsError> {
        let idx = self
            .find_slot(cl_ord_id)
            .ok_or(OmsError::UnknownOrder(cl_ord_id))?;
        let Slot::Occupied(order) = self.slots[idx] else {
            return Err(OmsError::UnknownOrder(cl_ord_id));
        };
        if order.state != OrderState::PendingNew {
            return Err(OmsError::InvalidTransition {
                from: order.state,
                to: OrderState::Rejected,
            });
        }
        let (side, price, leaves) = (order.side, order.price, order.leaves_qty().0);
        self.release_open(side, leaves);
        self.retire_slot(idx, cl_ord_id);
        self.on_order_retired(side, price);
        Ok(())
    }

    #[inline]
    pub fn on_fill(
        &mut self,
        cl_ord_id: ClOrdId,
        fill_price: Price,
        fill_qty: Qty,
        ts_ns: u64,
        is_maker: bool,
    ) -> Result<FillEvent, OmsError> {
        let idx = self
            .find_slot(cl_ord_id)
            .ok_or(OmsError::UnknownOrder(cl_ord_id))?;
        let Slot::Occupied(order) = &mut self.slots[idx] else {
            return Err(OmsError::UnknownOrder(cl_ord_id));
        };
        if !matches!(
            order.state,
            OrderState::PendingNew | OrderState::Open | OrderState::PartialFill
        ) {
            return Err(OmsError::InvalidTransition {
                from: order.state,
                to: OrderState::PartialFill,
            });
        }
        let leaves = order.leaves_qty().0;
        if fill_qty.0 <= 0 || fill_qty.0 > leaves {
            return Err(OmsError::OverFill {
                leaves,
                fill: fill_qty.0,
            });
        }

        let (side, price) = (order.side, order.price);
        order.filled_qty = Qty(order.filled_qty.0 + fill_qty.0);
        let new_leaves = order.leaves_qty().0;
        if new_leaves == 0 {
            order.state = OrderState::Filled;
        } else {
            order.state = OrderState::PartialFill;
        }

        self.release_open(side, fill_qty.0);
        let notional = i128::from(fill_price.0).saturating_mul(i128::from(fill_qty.0));
        match side {
            Side::Bid => {
                self.net_position += fill_qty.0;
                self.total_bought_qty += fill_qty.0;
                self.realized_notional -= notional;
            }
            Side::Ask => {
                self.net_position -= fill_qty.0;
                self.total_sold_qty += fill_qty.0;
                self.realized_notional += notional;
            }
        }

        if new_leaves == 0 {
            self.retire_slot(idx, cl_ord_id);
            self.on_order_retired(side, price);
        }

        Ok(FillEvent {
            cl_ord_id,
            ts_ns,
            side,
            price: fill_price,
            qty: fill_qty,
            is_maker,
        })
    }

    #[inline]
    pub fn on_cancel(&mut self, cl_ord_id: ClOrdId) -> Result<(), OmsError> {
        let idx = self
            .find_slot(cl_ord_id)
            .ok_or(OmsError::UnknownOrder(cl_ord_id))?;
        let Slot::Occupied(order) = self.slots[idx] else {
            return Err(OmsError::UnknownOrder(cl_ord_id));
        };
        if !order.state.is_active() {
            return Err(OmsError::InvalidTransition {
                from: order.state,
                to: OrderState::Canceled,
            });
        }
        let (side, price, leaves) = (order.side, order.price, order.leaves_qty().0);
        self.release_open(side, leaves);
        self.retire_slot(idx, cl_ord_id);
        self.on_order_retired(side, price);
        Ok(())
    }

    #[inline]
    fn on_order_retired(&mut self, side: Side, price: Price) {
        match side {
            Side::Bid => {
                if self.open_bid_qty == 0 {
                    self.best_own_bid = None;
                } else if self.best_own_bid == Some(price) {
                    self.recompute_best_own_bid();
                }
            }
            Side::Ask => {
                if self.open_ask_qty == 0 {
                    self.best_own_ask = None;
                } else if self.best_own_ask == Some(price) {
                    self.recompute_best_own_ask();
                }
            }
        }
    }

    #[inline]
    fn release_open(&mut self, side: Side, qty: i64) {
        match side {
            Side::Bid => self.open_bid_qty -= qty,
            Side::Ask => self.open_ask_qty -= qty,
        }
    }

    #[inline]
    fn retire_slot(&mut self, mut hole: usize, cl_ord_id: ClOrdId) {
        // Backward-shift deletion preserves probe chains without tombstones so
        // `find_slot` and `find_insert_slot` always terminate in O(1) expected probes.
        let mut idx = hole;
        loop {
            idx = (idx + 1) & self.mask;
            let entry = self.slots[idx];
            let Slot::Occupied(order) = entry else {
                self.slots[hole] = Slot::Empty;
                break;
            };
            let ideal = TerminalIdRing::hash(order.cl_ord_id.0) & self.mask;
            let should_move = if hole < idx {
                ideal <= hole || ideal > idx
            } else {
                ideal <= hole && ideal > idx
            };
            if should_move {
                self.slots[hole] = entry;
                hole = idx;
            }
        }
        self.active_count -= 1;
        self.terminal_ids.insert_ring(cl_ord_id.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::RiskReject;
    use lob_core::SymbolId;

    fn req(id: u64, side: Side, price: i64, qty: i64) -> OrderRequest {
        OrderRequest {
            cl_ord_id: ClOrdId(id),
            symbol_id: SymbolId(1),
            side,
            price: Price(price),
            qty: Qty(qty),
        }
    }

    #[test]
    fn lifecycle_idempotency_and_conservation() {
        let cfg = RiskConfig {
            max_order_qty: 100,
            max_position: 150,
            max_order_notional: 100_000_000,
            max_position_notional: 200_000_000,
            max_mid_deviation_bps: 100,
            rate_limit_per_sec: 10,
            rate_limit_burst: 5,
        };
        let mut oms = Oms::new(32, cfg);
        let ks = KillSwitch::new();

        oms.submit_order(req(1, Side::Bid, 10_000, 50), Some(20_000), &ks, 1_000)
            .unwrap();
        assert_eq!(
            oms.submit_order(req(1, Side::Bid, 10_000, 50), Some(20_000), &ks, 1_000),
            Err(OmsError::DuplicateClOrdId(ClOrdId(1)))
        );
        oms.on_ack(ClOrdId(1)).unwrap();
        oms.on_fill(ClOrdId(1), Price(10_000), Qty(20), 2_000, true)
            .unwrap();
        assert_eq!(oms.get_active(ClOrdId(1)).unwrap().state, OrderState::PartialFill);
        assert_eq!(oms.open_bid_qty(), 30);
        assert_eq!(oms.net_position(), 20);

        oms.on_fill(ClOrdId(1), Price(10_000), Qty(30), 3_000, true)
            .unwrap();
        assert!(oms.get_active(ClOrdId(1)).is_none());
        assert_eq!(oms.open_bid_qty(), 0);
        assert_eq!(oms.net_position(), 50);
        // Retired ID stays idempotent.
        assert_eq!(
            oms.submit_order(req(1, Side::Bid, 10_000, 10), Some(20_000), &ks, 4_000),
            Err(OmsError::DuplicateClOrdId(ClOrdId(1)))
        );
    }

    #[test]
    fn enforces_all_risk_checks() {
        let cfg = RiskConfig {
            max_order_qty: 50,
            max_position: 80,
            max_order_notional: 600_000,
            max_position_notional: 900_000,
            max_mid_deviation_bps: 100, // 1%
            rate_limit_per_sec: 2,
            rate_limit_burst: 2,
        };
        let mut oms = Oms::new(32, cfg);
        let ks = KillSwitch::new();

        // Invalid qty/price.
        assert_eq!(
            oms.submit_order(req(1, Side::Bid, 10_000, 0), Some(20_000), &ks, 0),
            Err(OmsError::Risk(RiskReject::InvalidOrder))
        );
        // Max order qty.
        assert_eq!(
            oms.submit_order(req(2, Side::Bid, 10_000, 51), Some(20_000), &ks, 0),
            Err(OmsError::Risk(RiskReject::MaxOrderQtyExceeded))
        );
        // Fat finger (> 1% from mid=10_000).
        assert_eq!(
            oms.submit_order(req(3, Side::Bid, 10_200, 10), Some(20_000), &ks, 0),
            Err(OmsError::Risk(RiskReject::FatFingerCollar))
        );
        // Submit valid bid @ 10_000 qty 50 (token 1 of 2).
        oms.submit_order(req(4, Side::Bid, 10_000, 50), Some(20_000), &ks, 0)
            .unwrap();
        // Projected position 50 + 40 = 90 > 80.
        assert_eq!(
            oms.submit_order(req(5, Side::Bid, 10_000, 40), Some(20_000), &ks, 0),
            Err(OmsError::Risk(RiskReject::MaxPositionExceeded))
        );
        // Self-trade prevention: ask @ 10_000 crosses own bid @ 10_000.
        assert_eq!(
            oms.submit_order(req(6, Side::Ask, 10_000, 10), Some(20_000), &ks, 0),
            Err(OmsError::Risk(RiskReject::SelfTradePrevention))
        );
        // Valid ask @ 10_050 qty 10 (token 2 of 2).
        oms.submit_order(req(7, Side::Ask, 10_050, 10), Some(20_000), &ks, 0)
            .unwrap();
        // Rate limit exhausted at t=0.
        assert_eq!(
            oms.submit_order(req(8, Side::Ask, 10_060, 1), Some(20_000), &ks, 0),
            Err(OmsError::Risk(RiskReject::RateLimitExceeded))
        );
        // Refills after 500ms at 2/sec.
        oms.submit_order(req(9, Side::Ask, 10_060, 1), Some(20_000), &ks, 500_000_000)
            .unwrap();
        // KillSwitch halts immediately.
        ks.trip();
        assert_eq!(
            oms.submit_order(req(10, Side::Ask, 10_070, 1), Some(20_000), &ks, 2_000_000_000),
            Err(OmsError::Risk(RiskReject::KillSwitchActive))
        );
    }

    #[test]
    fn cached_best_own_prices_stay_exact_across_lifecycle() {
        let cfg = RiskConfig {
            max_order_qty: 100,
            max_position: 1_000,
            max_order_notional: 100_000_000,
            max_position_notional: 200_000_000,
            max_mid_deviation_bps: 500,
            rate_limit_per_sec: 1_000,
            rate_limit_burst: 100,
        };
        let mut oms = Oms::new(32, cfg);
        let ks = KillSwitch::new();
        assert_eq!(oms.best_own_bid(), None);
        assert_eq!(oms.best_own_ask(), None);

        // Two bids at 10_000, one at 9_990.
        oms.submit_order(req(1, Side::Bid, 9_990, 10), Some(20_010), &ks, 1_000)
            .unwrap();
        assert_eq!(oms.best_own_bid(), Some(Price(9_990)));
        oms.submit_order(req(2, Side::Bid, 10_000, 20), Some(20_010), &ks, 2_000)
            .unwrap();
        oms.submit_order(req(3, Side::Bid, 10_000, 10), Some(20_010), &ks, 3_000)
            .unwrap();
        assert_eq!(oms.best_own_bid(), Some(Price(10_000)));

        // Partial fill keeps best_own_bid unchanged.
        oms.on_ack(ClOrdId(2)).unwrap();
        oms.on_fill(ClOrdId(2), Price(10_000), Qty(5), 4_000, true)
            .unwrap();
        assert_eq!(oms.best_own_bid(), Some(Price(10_000)));

        // Full fill of one order at 10_000 still sees the second order at 10_000.
        oms.on_fill(ClOrdId(2), Price(10_000), Qty(15), 5_000, true)
            .unwrap();
        assert_eq!(oms.best_own_bid(), Some(Price(10_000)));

        // Rejecting the remaining 10_000 order falls back to 9_990.
        oms.on_reject(ClOrdId(3)).unwrap();
        assert_eq!(oms.best_own_bid(), Some(Price(9_990)));

        // Canceling the last bid clears it to None.
        oms.on_cancel(ClOrdId(1)).unwrap();
        assert_eq!(oms.best_own_bid(), None);

        // Ask side tightening + cancel + fill.
        oms.submit_order(req(4, Side::Ask, 10_020, 10), Some(20_010), &ks, 6_000)
            .unwrap();
        oms.submit_order(req(5, Side::Ask, 10_010, 10), Some(20_010), &ks, 7_000)
            .unwrap();
        assert_eq!(oms.best_own_ask(), Some(Price(10_010)));
        oms.on_cancel(ClOrdId(5)).unwrap();
        assert_eq!(oms.best_own_ask(), Some(Price(10_020)));
        oms.on_ack(ClOrdId(4)).unwrap();
        oms.on_fill(ClOrdId(4), Price(10_020), Qty(10), 8_000, true)
            .unwrap();
        assert_eq!(oms.best_own_ask(), None);
    }
}
