use crate::bitset::TwoLevelBitset;
use crate::flat_book::DEFAULT_WINDOW_TICKS;
use crate::traits::BookLevel;
use lob_core::{Price, Qty, Side};
use std::collections::BTreeMap;
use std::ops::Bound;
use thiserror::Error;

/// Default maximum resting orders pre-allocated in `L3Book`.
pub const DEFAULT_L3_CAPACITY: usize = 65_536;

const NONE: u32 = u32::MAX;

/// Exchange/client unique resting order identifier.
/// Every `u64` value (including `u64::MAX`) is valid.
#[repr(transparent)]
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug, Default)]
pub struct OrderId(pub u64);

/// Immutable view of a resting L3 order.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct L3Order {
    pub order_id: OrderId,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
}

/// Result returned by `execute_order` / `execute_head`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct L3ExecResult {
    pub order_id: OrderId,
    pub side: Side,
    pub price: Price,
    pub executed_qty: Qty,
    pub remaining_qty: Qty,
    pub fully_filled: bool,
}

/// Errors returned by `L3Book` mutations.
#[derive(Debug, Clone, Eq, PartialEq, Error)]
pub enum L3Error {
    #[error("invalid quantity: {qty}")]
    InvalidQty { qty: i64 },

    #[error("duplicate order id: {}", .0.0)]
    DuplicateOrderId(OrderId),

    #[error("unknown order id: {}", .0.0)]
    UnknownOrder(OrderId),

    #[error("L3 order slab full (max={max})")]
    CapacityFull { max: usize },

    #[error("crossed book on {side:?} price {price:?} vs opposite best {opposite_best:?}")]
    CrossedBook {
        side: Side,
        price: Price,
        opposite_best: Price,
    },

    #[error("empty level on {side:?} price {price:?}")]
    EmptyLevel { side: Side, price: Price },

    #[error("over-execute: exec_qty={exec_qty} > order_qty={order_qty}")]
    OverExecute { exec_qty: i64, order_qty: i64 },
}

#[derive(Copy, Clone)]
struct MapEntry {
    order_id: u64,
    slab_idx: u32,
}

impl Default for MapEntry {
    fn default() -> Self {
        Self {
            order_id: 0,
            slab_idx: NONE,
        }
    }
}

/// Fixed-capacity open-addressing `OrderId -> slab_idx` map with backward-shift
/// deletion (strictly O(1) expected lookup/insert/delete, zero tombstones, zero allocs).
/// Uses `slab_idx == NONE` as empty sentinel so every `u64` is a valid `OrderId`.
struct OrderIdMap {
    entries: Box<[MapEntry]>,
    mask: usize,
}

impl OrderIdMap {
    fn new(max_orders: usize) -> Self {
        let cap = max_orders.max(16).next_power_of_two() * 2;
        Self {
            entries: vec![MapEntry::default(); cap].into_boxed_slice(),
            mask: cap - 1,
        }
    }

    #[inline]
    fn hash(id: u64) -> usize {
        let mut z = id.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) as usize
    }

    #[inline]
    fn get(&self, id: OrderId) -> Option<u32> {
        let mut idx = Self::hash(id.0) & self.mask;
        loop {
            let entry = self.entries[idx];
            if entry.slab_idx == NONE {
                return None;
            }
            if entry.order_id == id.0 {
                return Some(entry.slab_idx);
            }
            idx = (idx + 1) & self.mask;
        }
    }

    /// Returns `Ok(empty_slot)` if `id` is absent, or `Err(existing_slab_idx)` if present.
    #[inline]
    fn probe_or_insert(&self, id: OrderId) -> Result<usize, u32> {
        let mut idx = Self::hash(id.0) & self.mask;
        loop {
            let entry = self.entries[idx];
            if entry.slab_idx == NONE {
                return Ok(idx);
            }
            if entry.order_id == id.0 {
                return Err(entry.slab_idx);
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    fn write_slot(&mut self, slot: usize, id: OrderId, slab_idx: u32) {
        self.entries[slot] = MapEntry {
            order_id: id.0,
            slab_idx,
        };
    }

    /// Removes `id` using backward-shift deletion and returns its `slab_idx`.
    #[inline]
    fn remove(&mut self, id: OrderId) -> Option<u32> {
        let mut idx = Self::hash(id.0) & self.mask;
        let removed_slab;
        loop {
            let entry = self.entries[idx];
            if entry.slab_idx == NONE {
                return None;
            }
            if entry.order_id == id.0 {
                removed_slab = entry.slab_idx;
                break;
            }
            idx = (idx + 1) & self.mask;
        }

        let mut hole = idx;
        loop {
            idx = (idx + 1) & self.mask;
            let entry = self.entries[idx];
            if entry.slab_idx == NONE {
                self.entries[hole].slab_idx = NONE;
                return Some(removed_slab);
            }
            let ideal = Self::hash(entry.order_id) & self.mask;
            let should_move = if hole < idx {
                ideal <= hole || ideal > idx
            } else {
                ideal <= hole && ideal > idx
            };
            if should_move {
                self.entries[hole] = entry;
                hole = idx;
            }
        }
    }

    fn clear(&mut self) {
        self.entries.fill(MapEntry::default());
    }
}

#[derive(Copy, Clone)]
struct OrderNode {
    order_id: OrderId,
    price: Price,
    qty: Qty,
    side: Side,
    prev: u32,
    next: u32,
    active: bool,
}

impl Default for OrderNode {
    fn default() -> Self {
        Self {
            order_id: OrderId(0),
            price: Price(0),
            qty: Qty::ZERO,
            side: Side::Bid,
            prev: NONE,
            next: NONE,
            active: false,
        }
    }
}

/// Pre-allocated fixed-capacity intrusive slab with O(1) bump + free-list allocation.
struct OrderSlab {
    nodes: Box<[OrderNode]>,
    bump: u32,
    free_head: u32,
}

impl OrderSlab {
    fn new(max_orders: usize) -> Self {
        Self {
            nodes: vec![OrderNode::default(); max_orders].into_boxed_slice(),
            bump: 0,
            free_head: NONE,
        }
    }

    #[inline]
    fn alloc(&mut self, order_id: OrderId, side: Side, price: Price, qty: Qty) -> Option<u32> {
        let idx = if self.free_head != NONE {
            let i = self.free_head;
            self.free_head = self.nodes[i as usize].next;
            i
        } else if (self.bump as usize) < self.nodes.len() {
            let i = self.bump;
            self.bump += 1;
            i
        } else {
            return None;
        };
        self.nodes[idx as usize] = OrderNode {
            order_id,
            price,
            qty,
            side,
            prev: NONE,
            next: NONE,
            active: true,
        };
        Some(idx)
    }

    #[inline]
    fn free(&mut self, idx: u32) {
        let node = &mut self.nodes[idx as usize];
        node.active = false;
        node.prev = NONE;
        node.next = self.free_head;
        self.free_head = idx;
    }

    fn clear(&mut self) {
        self.bump = 0;
        self.free_head = NONE;
    }
}

#[derive(Copy, Clone, Debug)]
struct LevelHead {
    head: u32,
    tail: u32,
    total_qty: i64,
    order_count: u32,
}

impl Default for LevelHead {
    fn default() -> Self {
        Self {
            head: NONE,
            tail: NONE,
            total_qty: 0,
            order_count: 0,
        }
    }
}

impl LevelHead {
    #[inline]
    fn is_empty(&self) -> bool {
        self.order_count == 0
    }
}

/// Zero-allocation L3 order-by-order book with:
/// - Pre-allocated `OrderSlab` (intrusive doubly-linked FIFO queue per price level)
/// - Tombstone-free open-addressing `OrderIdMap` (`OrderId -> slab_idx`)
/// - Contiguous tick window + `TwoLevelBitset` + `#[cold]` `BTreeMap` overflow fallback
///
/// Zero `f64` and zero heap allocations on in-window hot paths.
pub struct L3Book {
    window_len: usize,
    base_tick: i64,
    anchored: bool,
    bid_levels: Box<[LevelHead]>,
    ask_levels: Box<[LevelHead]>,
    bid_bits: TwoLevelBitset,
    ask_bits: TwoLevelBitset,
    overflow_bids: BTreeMap<Price, LevelHead>,
    overflow_asks: BTreeMap<Price, LevelHead>,
    bid_depth: usize,
    ask_depth: usize,
    best_bid: Option<Price>,
    best_ask: Option<Price>,
    slab: OrderSlab,
    id_map: OrderIdMap,
    active_orders: usize,
    max_orders: usize,
}

impl Default for L3Book {
    fn default() -> Self {
        Self::new()
    }
}

impl L3Book {
    pub fn new() -> Self {
        Self::with_capacity_and_window(DEFAULT_L3_CAPACITY, DEFAULT_WINDOW_TICKS)
    }

    pub fn with_capacity_and_window(max_orders: usize, window_ticks: usize) -> Self {
        assert!(
            max_orders >= 1 && max_orders < NONE as usize,
            "max_orders must be in 1..{}, got {max_orders}",
            NONE as usize
        );
        assert!(
            window_ticks >= 4096 && window_ticks.is_power_of_two(),
            "window_ticks must be a power of two >= 4096, got {window_ticks}"
        );
        Self {
            window_len: window_ticks,
            base_tick: 0,
            anchored: false,
            bid_levels: vec![LevelHead::default(); window_ticks].into_boxed_slice(),
            ask_levels: vec![LevelHead::default(); window_ticks].into_boxed_slice(),
            bid_bits: TwoLevelBitset::new(window_ticks),
            ask_bits: TwoLevelBitset::new(window_ticks),
            overflow_bids: BTreeMap::new(),
            overflow_asks: BTreeMap::new(),
            bid_depth: 0,
            ask_depth: 0,
            best_bid: None,
            best_ask: None,
            slab: OrderSlab::new(max_orders),
            id_map: OrderIdMap::new(max_orders),
            active_orders: 0,
            max_orders,
        }
    }

    #[inline]
    pub fn max_orders(&self) -> usize {
        self.max_orders
    }

    #[inline]
    pub fn window_len(&self) -> usize {
        self.window_len
    }

    #[inline]
    pub fn active_orders(&self) -> usize {
        self.active_orders
    }

    #[inline]
    pub fn bid_depth(&self) -> usize {
        self.bid_depth
    }

    #[inline]
    pub fn ask_depth(&self) -> usize {
        self.ask_depth
    }

    #[inline]
    fn anchor_at(&mut self, center_tick: i64) {
        let half = (self.window_len / 2) as i64;
        self.base_tick = center_tick.saturating_sub(half);
        self.anchored = true;
    }

    #[inline]
    fn price_to_idx(&self, price: Price) -> Option<usize> {
        let rel = price.0.checked_sub(self.base_tick)?;
        if rel >= 0 && (rel as u64) < (self.window_len as u64) {
            Some(rel as usize)
        } else {
            None
        }
    }

    #[inline]
    fn check_cross(&self, side: Side, price: Price) -> Result<(), L3Error> {
        match side {
            Side::Bid => {
                if let Some(ask_px) = self.best_ask
                    && price.0 >= ask_px.0
                {
                    return Err(L3Error::CrossedBook {
                        side,
                        price,
                        opposite_best: ask_px,
                    });
                }
            }
            Side::Ask => {
                if let Some(bid_px) = self.best_bid
                    && price.0 <= bid_px.0
                {
                    return Err(L3Error::CrossedBook {
                        side,
                        price,
                        opposite_best: bid_px,
                    });
                }
            }
        }
        Ok(())
    }

    #[inline]
    fn get_level(&self, side: Side, price: Price) -> Option<LevelHead> {
        match self.price_to_idx(price) {
            Some(idx) => {
                let lvl = match side {
                    Side::Bid => self.bid_levels[idx],
                    Side::Ask => self.ask_levels[idx],
                };
                if lvl.is_empty() { None } else { Some(lvl) }
            }
            None => match side {
                Side::Bid => self.overflow_bids.get(&price).copied(),
                Side::Ask => self.overflow_asks.get(&price).copied(),
            },
        }
    }

    #[inline]
    fn link_tail_into(lvl: &mut LevelHead, nodes: &mut [OrderNode], slab_idx: u32) {
        let node = &mut nodes[slab_idx as usize];
        node.prev = lvl.tail;
        node.next = NONE;
        if lvl.tail != NONE {
            nodes[lvl.tail as usize].next = slab_idx;
        } else {
            lvl.head = slab_idx;
        }
        lvl.tail = slab_idx;
        lvl.order_count += 1;
        lvl.total_qty += node_qty(nodes, slab_idx);
    }

    #[inline]
    fn node_qty_inline(nodes: &[OrderNode], slab_idx: u32) -> i64 {
        nodes[slab_idx as usize].qty.0
    }

    #[inline]
    fn unlink_from(lvl: &mut LevelHead, nodes: &mut [OrderNode], slab_idx: u32) {
        let (prev, next, qty) = {
            let n = &nodes[slab_idx as usize];
            (n.prev, n.next, n.qty.0)
        };
        if prev != NONE {
            nodes[prev as usize].next = next;
        } else {
            lvl.head = next;
        }
        if next != NONE {
            nodes[next as usize].prev = prev;
        } else {
            lvl.tail = prev;
        }
        nodes[slab_idx as usize].prev = NONE;
        nodes[slab_idx as usize].next = NONE;
        lvl.order_count -= 1;
        lvl.total_qty -= qty;
    }

    #[cold]
    fn attach_order_overflow(&mut self, side: Side, price: Price, slab_idx: u32) {
        match side {
            Side::Bid => {
                let entry = self.overflow_bids.entry(price).or_insert_with(|| {
                    self.bid_depth += 1;
                    LevelHead::default()
                });
                Self::link_tail_into(entry, &mut self.slab.nodes, slab_idx);
            }
            Side::Ask => {
                let entry = self.overflow_asks.entry(price).or_insert_with(|| {
                    self.ask_depth += 1;
                    LevelHead::default()
                });
                Self::link_tail_into(entry, &mut self.slab.nodes, slab_idx);
            }
        }
    }

    #[inline]
    fn attach_order(&mut self, side: Side, price: Price, slab_idx: u32) {
        match self.price_to_idx(price) {
            Some(idx) => match side {
                Side::Bid => {
                    let lvl = &mut self.bid_levels[idx];
                    if lvl.is_empty() {
                        self.bid_bits.set(idx);
                        self.bid_depth += 1;
                    }
                    Self::link_tail_into(lvl, &mut self.slab.nodes, slab_idx);
                }
                Side::Ask => {
                    let lvl = &mut self.ask_levels[idx];
                    if lvl.is_empty() {
                        self.ask_bits.set(idx);
                        self.ask_depth += 1;
                    }
                    Self::link_tail_into(lvl, &mut self.slab.nodes, slab_idx);
                }
            },
            None => self.attach_order_overflow(side, price, slab_idx),
        }
        match side {
            Side::Bid => {
                if self.best_bid.is_none_or(|b| price.0 > b.0) {
                    self.best_bid = Some(price);
                }
            }
            Side::Ask => {
                if self.best_ask.is_none_or(|a| price.0 < a.0) {
                    self.best_ask = Some(price);
                }
            }
        }
    }

    #[cold]
    fn detach_order_overflow(&mut self, side: Side, price: Price, slab_idx: u32) -> bool {
        match side {
            Side::Bid => {
                let Some(lvl) = self.overflow_bids.get_mut(&price) else {
                    return false;
                };
                Self::unlink_from(lvl, &mut self.slab.nodes, slab_idx);
                if lvl.is_empty() {
                    self.overflow_bids.remove(&price);
                    self.bid_depth -= 1;
                    true
                } else {
                    false
                }
            }
            Side::Ask => {
                let Some(lvl) = self.overflow_asks.get_mut(&price) else {
                    return false;
                };
                Self::unlink_from(lvl, &mut self.slab.nodes, slab_idx);
                if lvl.is_empty() {
                    self.overflow_asks.remove(&price);
                    self.ask_depth -= 1;
                    true
                } else {
                    false
                }
            }
        }
    }

    #[inline]
    fn detach_order(&mut self, side: Side, price: Price, slab_idx: u32) {
        let emptied = match self.price_to_idx(price) {
            Some(idx) => match side {
                Side::Bid => {
                    let lvl = &mut self.bid_levels[idx];
                    Self::unlink_from(lvl, &mut self.slab.nodes, slab_idx);
                    if lvl.is_empty() {
                        self.bid_bits.clear(idx);
                        self.bid_depth -= 1;
                        true
                    } else {
                        false
                    }
                }
                Side::Ask => {
                    let lvl = &mut self.ask_levels[idx];
                    Self::unlink_from(lvl, &mut self.slab.nodes, slab_idx);
                    if lvl.is_empty() {
                        self.ask_bits.clear(idx);
                        self.ask_depth -= 1;
                        true
                    } else {
                        false
                    }
                }
            },
            None => self.detach_order_overflow(side, price, slab_idx),
        };
        if emptied {
            match side {
                Side::Bid if self.best_bid == Some(price) => {
                    self.best_bid = self.next_worse_bid(price);
                }
                Side::Ask if self.best_ask == Some(price) => {
                    self.best_ask = self.next_worse_ask(price);
                }
                _ => {}
            }
        }
    }

    #[inline]
    fn next_worse_bid(&self, anchor: Price) -> Option<Price> {
        let rel = i128::from(anchor.0) - i128::from(self.base_tick);
        let win_cand = if rel <= 0 {
            None
        } else {
            let before = if rel >= self.window_len as i128 {
                self.window_len
            } else {
                rel as usize
            };
            self.bid_bits
                .prev_set(before)
                .map(|idx| Price(self.base_tick + idx as i64))
        };
        let ov_cand = if self.overflow_bids.is_empty() {
            None
        } else {
            self.overflow_bids
                .range((Bound::Unbounded, Bound::Excluded(anchor)))
                .next_back()
                .map(|(&p, _)| p)
        };
        match (win_cand, ov_cand) {
            (Some(w), Some(o)) => Some(if w.0 >= o.0 { w } else { o }),
            (Some(w), None) => Some(w),
            (None, Some(o)) => Some(o),
            (None, None) => None,
        }
    }

    #[inline]
    fn next_worse_ask(&self, anchor: Price) -> Option<Price> {
        let rel = i128::from(anchor.0) - i128::from(self.base_tick);
        let win_cand = if rel >= self.window_len as i128 {
            None
        } else {
            let after_idx = if rel < 0 {
                if !self.ask_levels[0].is_empty() {
                    Some(0)
                } else {
                    self.ask_bits.next_set(0)
                }
            } else {
                self.ask_bits.next_set(rel as usize)
            };
            after_idx.map(|idx| Price(self.base_tick + idx as i64))
        };
        let ov_cand = if self.overflow_asks.is_empty() {
            None
        } else {
            self.overflow_asks
                .range((Bound::Excluded(anchor), Bound::Unbounded))
                .next()
                .map(|(&p, _)| p)
        };
        match (win_cand, ov_cand) {
            (Some(w), Some(o)) => Some(if w.0 <= o.0 { w } else { o }),
            (Some(w), None) => Some(w),
            (None, Some(o)) => Some(o),
            (None, None) => None,
        }
    }

    #[inline]
    fn adjust_level_qty(&mut self, side: Side, price: Price, delta: i64) {
        match self.price_to_idx(price) {
            Some(idx) => match side {
                Side::Bid => self.bid_levels[idx].total_qty += delta,
                Side::Ask => self.ask_levels[idx].total_qty += delta,
            },
            None => self.adjust_level_qty_overflow(side, price, delta),
        }
    }

    #[cold]
    fn adjust_level_qty_overflow(&mut self, side: Side, price: Price, delta: i64) {
        let map = match side {
            Side::Bid => &mut self.overflow_bids,
            Side::Ask => &mut self.overflow_asks,
        };
        if let Some(lvl) = map.get_mut(&price) {
            lvl.total_qty += delta;
        }
    }

    #[inline]
    fn move_to_tail(&mut self, side: Side, price: Price, slab_idx: u32) {
        if self.slab.nodes[slab_idx as usize].next == NONE {
            return;
        }
        match self.price_to_idx(price) {
            Some(idx) => match side {
                Side::Bid => {
                    let lvl = &mut self.bid_levels[idx];
                    Self::unlink_from(lvl, &mut self.slab.nodes, slab_idx);
                    Self::link_tail_into(lvl, &mut self.slab.nodes, slab_idx);
                }
                Side::Ask => {
                    let lvl = &mut self.ask_levels[idx];
                    Self::unlink_from(lvl, &mut self.slab.nodes, slab_idx);
                    Self::link_tail_into(lvl, &mut self.slab.nodes, slab_idx);
                }
            },
            None => self.move_to_tail_overflow(side, price, slab_idx),
        }
    }

    #[cold]
    fn move_to_tail_overflow(&mut self, side: Side, price: Price, slab_idx: u32) {
        let map = match side {
            Side::Bid => &mut self.overflow_bids,
            Side::Ask => &mut self.overflow_asks,
        };
        if let Some(lvl) = map.get_mut(&price) {
            Self::unlink_from(lvl, &mut self.slab.nodes, slab_idx);
            Self::link_tail_into(lvl, &mut self.slab.nodes, slab_idx);
        }
    }

    /// Adds a new resting order to the tail of its price level's FIFO queue.
    #[inline]
    pub fn add_order(
        &mut self,
        order_id: OrderId,
        side: Side,
        price: Price,
        qty: Qty,
    ) -> Result<(), L3Error> {
        if !qty.is_positive() {
            return Err(L3Error::InvalidQty { qty: qty.0 });
        }
        if self.active_orders >= self.max_orders {
            return Err(L3Error::CapacityFull {
                max: self.max_orders,
            });
        }
        let Ok(map_slot) = self.id_map.probe_or_insert(order_id) else {
            return Err(L3Error::DuplicateOrderId(order_id));
        };
        self.check_cross(side, price)?;
        if !self.anchored {
            self.anchor_at(price.0);
        }
        let slab_idx = self
            .slab
            .alloc(order_id, side, price, qty)
            .ok_or(L3Error::CapacityFull {
                max: self.max_orders,
            })?;
        self.id_map.write_slot(map_slot, order_id, slab_idx);
        self.attach_order(side, price, slab_idx);
        self.active_orders += 1;
        Ok(())
    }

    /// Cancels a resting order by ID, unlinking it from its level queue in O(1).
    #[inline]
    pub fn cancel_order(&mut self, order_id: OrderId) -> Result<L3Order, L3Error> {
        let slab_idx = self
            .id_map
            .remove(order_id)
            .ok_or(L3Error::UnknownOrder(order_id))?;
        let node = self.slab.nodes[slab_idx as usize];
        self.detach_order(node.side, node.price, slab_idx);
        self.slab.free(slab_idx);
        self.active_orders -= 1;
        Ok(L3Order {
            order_id: node.order_id,
            side: node.side,
            price: node.price,
            qty: node.qty,
        })
    }

    /// Modifies a resting order's price and/or quantity.
    /// - Same price & `new_qty <= old_qty`: preserves FIFO queue priority.
    /// - Same price & `new_qty > old_qty`: moves order to queue tail (loses priority).
    /// - Reprice: checks cross atomically first, then moves to tail of new level.
    #[inline]
    pub fn modify_order(
        &mut self,
        order_id: OrderId,
        new_price: Price,
        new_qty: Qty,
    ) -> Result<(), L3Error> {
        if !new_qty.is_positive() {
            return Err(L3Error::InvalidQty { qty: new_qty.0 });
        }
        let slab_idx = self
            .id_map
            .get(order_id)
            .ok_or(L3Error::UnknownOrder(order_id))?;
        let (side, old_price, old_qty) = {
            let n = &self.slab.nodes[slab_idx as usize];
            (n.side, n.price, n.qty)
        };
        if new_price == old_price {
            let delta = new_qty.0 - old_qty.0;
            if delta <= 0 {
                // Reduce (or no-op): keep FIFO priority in-place.
                self.slab.nodes[slab_idx as usize].qty = new_qty;
                self.adjust_level_qty(side, old_price, delta);
            } else {
                // Increase: update qty and move to tail (loses priority).
                self.move_to_tail(side, old_price, slab_idx);
                self.slab.nodes[slab_idx as usize].qty = new_qty;
                self.adjust_level_qty(side, old_price, delta);
            }
            return Ok(());
        }

        // Reprice: validate cross atomically before mutating state.
        self.check_cross(side, new_price)?;
        self.detach_order(side, old_price, slab_idx);
        let node = &mut self.slab.nodes[slab_idx as usize];
        node.price = new_price;
        node.qty = new_qty;
        self.attach_order(side, new_price, slab_idx);
        Ok(())
    }

    /// Executes a partial or full fill against a resting order by ID.
    /// Partial fills preserve FIFO queue priority; full fills remove the order.
    #[inline]
    pub fn execute_order(
        &mut self,
        order_id: OrderId,
        exec_qty: Qty,
    ) -> Result<L3ExecResult, L3Error> {
        if !exec_qty.is_positive() {
            return Err(L3Error::InvalidQty { qty: exec_qty.0 });
        }
        let slab_idx = self
            .id_map
            .get(order_id)
            .ok_or(L3Error::UnknownOrder(order_id))?;
        let (side, price, order_qty) = {
            let n = &self.slab.nodes[slab_idx as usize];
            (n.side, n.price, n.qty)
        };
        if exec_qty.0 > order_qty.0 {
            return Err(L3Error::OverExecute {
                exec_qty: exec_qty.0,
                order_qty: order_qty.0,
            });
        }
        let remaining = Qty(order_qty.0 - exec_qty.0);
        if remaining.is_zero() {
            self.id_map.remove(order_id);
            self.detach_order(side, price, slab_idx);
            self.slab.free(slab_idx);
            self.active_orders -= 1;
            Ok(L3ExecResult {
                order_id,
                side,
                price,
                executed_qty: exec_qty,
                remaining_qty: Qty::ZERO,
                fully_filled: true,
            })
        } else {
            self.slab.nodes[slab_idx as usize].qty = remaining;
            self.adjust_level_qty(side, price, -exec_qty.0);
            Ok(L3ExecResult {
                order_id,
                side,
                price,
                executed_qty: exec_qty,
                remaining_qty: remaining,
                fully_filled: false,
            })
        }
    }

    /// Executes a partial or full fill strictly against the FIFO queue head of `(side, price)`.
    #[inline]
    pub fn execute_head(
        &mut self,
        side: Side,
        price: Price,
        exec_qty: Qty,
    ) -> Result<L3ExecResult, L3Error> {
        let lvl = self
            .get_level(side, price)
            .ok_or(L3Error::EmptyLevel { side, price })?;
        let head_id = self.slab.nodes[lvl.head as usize].order_id;
        self.execute_order(head_id, exec_qty)
    }

    #[inline]
    pub fn best_bid(&self) -> Option<BookLevel> {
        let price = self.best_bid?;
        let qty = self.qty_at(Side::Bid, price);
        Some(BookLevel { price, qty })
    }

    #[inline]
    pub fn best_ask(&self) -> Option<BookLevel> {
        let price = self.best_ask?;
        let qty = self.qty_at(Side::Ask, price);
        Some(BookLevel { price, qty })
    }

    #[inline]
    pub fn qty_at(&self, side: Side, price: Price) -> Qty {
        self.get_level(side, price)
            .map(|l| Qty(l.total_qty))
            .unwrap_or(Qty::ZERO)
    }

    #[inline]
    pub fn order_count_at(&self, side: Side, price: Price) -> u32 {
        self.get_level(side, price)
            .map(|l| l.order_count)
            .unwrap_or(0)
    }

    #[inline]
    pub fn get_order(&self, order_id: OrderId) -> Option<L3Order> {
        let slab_idx = self.id_map.get(order_id)?;
        let n = &self.slab.nodes[slab_idx as usize];
        Some(L3Order {
            order_id: n.order_id,
            side: n.side,
            price: n.price,
            qty: n.qty,
        })
    }

    /// Exact sum of resting quantities strictly ahead of `order_id` in its level's FIFO queue.
    #[inline]
    pub fn qty_ahead(&self, order_id: OrderId) -> Option<Qty> {
        let slab_idx = self.id_map.get(order_id)?;
        let mut cur = self.slab.nodes[slab_idx as usize].prev;
        let mut ahead = 0i64;
        while cur != NONE {
            let n = &self.slab.nodes[cur as usize];
            ahead += n.qty.0;
            cur = n.prev;
        }
        Some(Qty(ahead))
    }

    /// Writes up to `out.len()` best-to-worst occupied price levels into `out` (zero alloc).
    pub fn top_prices(&self, side: Side, out: &mut [Price]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let mut cur = match side {
            Side::Bid => self.best_bid,
            Side::Ask => self.best_ask,
        };
        let mut count = 0usize;
        while let Some(px) = cur {
            if count >= out.len() {
                break;
            }
            out[count] = px;
            count += 1;
            cur = match side {
                Side::Bid => self.next_worse_bid(px),
                Side::Ask => self.next_worse_ask(px),
            };
        }
        count
    }

    /// Copies up to `out.len()` orders at `(side, price)` in exact FIFO head-to-tail order.
    pub fn level_orders(&self, side: Side, price: Price, out: &mut [(OrderId, Qty)]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let Some(lvl) = self.get_level(side, price) else {
            return 0;
        };
        let mut cur = lvl.head;
        let mut count = 0usize;
        while cur != NONE && count < out.len() {
            let n = &self.slab.nodes[cur as usize];
            out[count] = (n.order_id, n.qty);
            count += 1;
            cur = n.next;
        }
        count
    }

    /// Resets the book without reallocating backing storage.
    pub fn clear(&mut self) {
        for idx in self.bid_bits.iter_set() {
            self.bid_levels[idx] = LevelHead::default();
        }
        for idx in self.ask_bits.iter_set() {
            self.ask_levels[idx] = LevelHead::default();
        }
        self.bid_bits.clear_all();
        self.ask_bits.clear_all();
        self.overflow_bids.clear();
        self.overflow_asks.clear();
        self.bid_depth = 0;
        self.ask_depth = 0;
        self.best_bid = None;
        self.best_ask = None;
        self.slab.clear();
        self.id_map.clear();
        self.active_orders = 0;
        self.anchored = false;
    }
}

#[inline]
fn node_qty(nodes: &[OrderNode], slab_idx: u32) -> i64 {
    L3Book::node_qty_inline(nodes, slab_idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_priority_reduce_increase_reprice_and_qty_ahead() {
        let mut book = L3Book::with_capacity_and_window(64, 4096);
        book.add_order(OrderId(1), Side::Bid, Price(10_000), Qty(10))
            .unwrap();
        book.add_order(OrderId(2), Side::Bid, Price(10_000), Qty(20))
            .unwrap();
        book.add_order(OrderId(3), Side::Bid, Price(10_000), Qty(30))
            .unwrap();

        assert_eq!(book.qty_ahead(OrderId(1)), Some(Qty(0)));
        assert_eq!(book.qty_ahead(OrderId(2)), Some(Qty(10)));
        assert_eq!(book.qty_ahead(OrderId(3)), Some(Qty(30)));
        assert_eq!(book.best_bid(), Some(BookLevel { price: Price(10_000), qty: Qty(60) }));

        // Reduce order 2 -> keeps priority between 1 and 3.
        book.modify_order(OrderId(2), Price(10_000), Qty(15))
            .unwrap();
        assert_eq!(book.qty_ahead(OrderId(2)), Some(Qty(10)));
        assert_eq!(book.qty_ahead(OrderId(3)), Some(Qty(25)));

        // Increase order 1 -> moves to tail behind 2 and 3.
        book.modify_order(OrderId(1), Price(10_000), Qty(12))
            .unwrap();
        let mut buf = [(OrderId(0), Qty::ZERO); 4];
        let n = book.level_orders(Side::Bid, Price(10_000), &mut buf);
        assert_eq!(
            &buf[..n],
            &[
                (OrderId(2), Qty(15)),
                (OrderId(3), Qty(30)),
                (OrderId(1), Qty(12)),
            ]
        );
        assert_eq!(book.qty_ahead(OrderId(1)), Some(Qty(45)));

        // Execute head partially (order 2: 15 -> 10).
        let r = book.execute_head(Side::Bid, Price(10_000), Qty(5)).unwrap();
        assert!(!r.fully_filled);
        assert_eq!(r.order_id, OrderId(2));
        assert_eq!(r.remaining_qty, Qty(10));
        assert_eq!(book.qty_ahead(OrderId(3)), Some(Qty(10)));

        // Reprice order 3 up -> becomes new best bid.
        book.modify_order(OrderId(3), Price(10_001), Qty(30))
            .unwrap();
        assert_eq!(
            book.best_bid(),
            Some(BookLevel {
                price: Price(10_001),
                qty: Qty(30)
            })
        );
        assert_eq!(book.qty_ahead(OrderId(3)), Some(Qty(0)));
        assert_eq!(book.qty_at(Side::Bid, Price(10_000)), Qty(22));
    }

    #[test]
    fn u64_max_order_id_cross_reject_and_overflow_levels() {
        let mut book = L3Book::with_capacity_and_window(32, 4096);
        let max_id = OrderId(u64::MAX);
        book.add_order(max_id, Side::Bid, Price(100_000), Qty(5))
            .unwrap();
        assert_eq!(book.get_order(max_id).unwrap().qty, Qty(5));

        // Cross rejected atomically.
        assert!(matches!(
            book.add_order(OrderId(2), Side::Ask, Price(100_000), Qty(3)),
            Err(L3Error::CrossedBook { .. })
        ));
        assert_eq!(book.active_orders(), 1);

        // Overflow bid & ask far outside 4096 window.
        book.add_order(OrderId(3), Side::Bid, Price(50_000), Qty(7))
            .unwrap();
        book.add_order(OrderId(4), Side::Ask, Price(150_000), Qty(9))
            .unwrap();
        assert_eq!(book.bid_depth(), 2);
        assert_eq!(book.ask_depth(), 1);
        assert_eq!(book.best_bid().unwrap().price, Price(100_000));
        assert_eq!(book.best_ask().unwrap().price, Price(150_000));

        // Cancel in-window best bid -> falls back to overflow bid 50_000.
        let c = book.cancel_order(max_id).unwrap();
        assert_eq!(c.order_id, max_id);
        assert_eq!(book.best_bid(), Some(BookLevel { price: Price(50_000), qty: Qty(7) }));

        // Invalid modify / over-execute / clear.
        assert_eq!(
            book.modify_order(OrderId(3), Price(50_000), Qty(0)),
            Err(L3Error::InvalidQty { qty: 0 })
        );
        assert_eq!(
            book.execute_order(OrderId(3), Qty(8)),
            Err(L3Error::OverExecute {
                exec_qty: 8,
                order_qty: 7
            })
        );
        book.clear();
        assert_eq!(book.active_orders(), 0);
        assert_eq!(book.best_bid(), None);
        assert_eq!(book.best_ask(), None);
        assert_eq!(book.bid_depth(), 0);
        assert_eq!(book.ask_depth(), 0);
    }
}
