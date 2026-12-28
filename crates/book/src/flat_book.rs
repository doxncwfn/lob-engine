use crate::bitset::TwoLevelBitset;
use crate::metrics::{
    TopKTracker, compute_microprice_scaled, compute_mid_x2, compute_obi_ppm, compute_spread_ticks,
};
use crate::traits::{BookLevel, L2Book};
use lob_core::{BookError, Price, Qty, Side};
use std::collections::BTreeMap;
use std::ops::Bound;

/// Default flat-array window size (`32_768` ticks = `256 KB` per side).
pub const DEFAULT_WINDOW_TICKS: usize = 32_768;
const ROLLBACK_INIT_CAP: usize = 256;

/// High-speed L2 order book using a pre-allocated contiguous tick window with a 2-level
/// occupancy bitset and `BTreeMap` overflow fallback for out-of-window prices.
///
/// Zero heap allocations occur on in-window `apply_delta` / `apply_batch` / query paths.
pub struct FlatBook<const K: usize = 5> {
    window_len: usize,
    base_tick: i64,
    anchored: bool,
    bid_qtys: Box<[Qty]>,
    ask_qtys: Box<[Qty]>,
    bid_bits: TwoLevelBitset,
    ask_bits: TwoLevelBitset,
    overflow_bids: BTreeMap<Price, Qty>,
    overflow_asks: BTreeMap<Price, Qty>,
    bid_depth: usize,
    ask_depth: usize,
    bid_top: TopKTracker<K>,
    ask_top: TopKTracker<K>,
    last_update_id: u64,
    batch_rollback: Vec<(Side, Price, Qty)>,
}

impl<const K: usize> Default for FlatBook<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const K: usize> FlatBook<K> {
    pub fn new() -> Self {
        Self::with_window(DEFAULT_WINDOW_TICKS)
    }

    pub fn with_window(window_ticks: usize) -> Self {
        assert!(
            window_ticks >= 4096 && window_ticks.is_power_of_two(),
            "window_ticks must be a power of two >= 4096, got {window_ticks}"
        );
        Self {
            window_len: window_ticks,
            base_tick: 0,
            anchored: false,
            bid_qtys: vec![Qty::ZERO; window_ticks].into_boxed_slice(),
            ask_qtys: vec![Qty::ZERO; window_ticks].into_boxed_slice(),
            bid_bits: TwoLevelBitset::new(window_ticks),
            ask_bits: TwoLevelBitset::new(window_ticks),
            overflow_bids: BTreeMap::new(),
            overflow_asks: BTreeMap::new(),
            bid_depth: 0,
            ask_depth: 0,
            bid_top: TopKTracker::new(),
            ask_top: TopKTracker::new(),
            last_update_id: 0,
            batch_rollback: Vec::with_capacity(ROLLBACK_INIT_CAP),
        }
    }

    #[inline]
    pub fn window_len(&self) -> usize {
        self.window_len
    }

    #[inline]
    pub fn base_tick(&self) -> i64 {
        self.base_tick
    }

    #[inline]
    pub fn is_anchored(&self) -> bool {
        self.anchored
    }

    #[inline]
    fn compute_base_for_center(&self, center_tick: i64) -> i64 {
        let half = (self.window_len / 2) as i64;
        center_tick.saturating_sub(half)
    }

    #[inline]
    fn anchor_at(&mut self, center_tick: i64) {
        self.base_tick = self.compute_base_for_center(center_tick);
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
    fn idx_to_price(&self, idx: usize) -> Price {
        Price(self.base_tick + idx as i64)
    }

    #[inline]
    fn next_worse_bid(
        base_tick: i64,
        window_len: usize,
        bid_qtys: &[Qty],
        bid_bits: &TwoLevelBitset,
        overflow_bids: &BTreeMap<Price, Qty>,
        anchor: Price,
    ) -> Option<BookLevel> {
        let rel = i128::from(anchor.0) - i128::from(base_tick);
        let win_cand = if rel <= 0 {
            None
        } else {
            let before = if rel >= window_len as i128 {
                window_len
            } else {
                rel as usize
            };
            bid_bits.prev_set(before).map(|idx| BookLevel {
                price: Price(base_tick + idx as i64),
                qty: bid_qtys[idx],
            })
        };
        let ov_cand = if overflow_bids.is_empty() {
            None
        } else {
            overflow_bids
                .range((Bound::Unbounded, Bound::Excluded(anchor)))
                .next_back()
                .map(|(&p, &q)| BookLevel { price: p, qty: q })
        };
        match (win_cand, ov_cand) {
            (Some(w), Some(o)) => Some(if w.price.0 >= o.price.0 { w } else { o }),
            (Some(w), None) => Some(w),
            (None, Some(o)) => Some(o),
            (None, None) => None,
        }
    }

    #[inline]
    fn next_worse_ask(
        base_tick: i64,
        window_len: usize,
        ask_qtys: &[Qty],
        ask_bits: &TwoLevelBitset,
        overflow_asks: &BTreeMap<Price, Qty>,
        anchor: Price,
    ) -> Option<BookLevel> {
        let rel = i128::from(anchor.0) - i128::from(base_tick);
        let win_cand = if rel >= window_len as i128 {
            None
        } else {
            let after_idx = if rel < 0 {
                if !ask_qtys[0].is_zero() {
                    Some(0)
                } else {
                    ask_bits.next_set(0)
                }
            } else {
                ask_bits.next_set(rel as usize)
            };
            after_idx.map(|idx| BookLevel {
                price: Price(base_tick + idx as i64),
                qty: ask_qtys[idx],
            })
        };
        let ov_cand = if overflow_asks.is_empty() {
            None
        } else {
            overflow_asks
                .range((Bound::Excluded(anchor), Bound::Unbounded))
                .next()
                .map(|(&p, &q)| BookLevel { price: p, qty: q })
        };
        match (win_cand, ov_cand) {
            (Some(w), Some(o)) => Some(if w.price.0 <= o.price.0 { w } else { o }),
            (Some(w), None) => Some(w),
            (None, Some(o)) => Some(o),
            (None, None) => None,
        }
    }

    #[cold]
    fn raw_apply_overflow(&mut self, side: Side, price: Price, qty: Qty) -> Qty {
        match side {
            Side::Bid => {
                if qty.is_zero() {
                    match self.overflow_bids.remove(&price) {
                        Some(old) => {
                            self.bid_depth -= 1;
                            old
                        }
                        None => Qty::ZERO,
                    }
                } else {
                    match self.overflow_bids.insert(price, qty) {
                        Some(old) => old,
                        None => {
                            self.bid_depth += 1;
                            Qty::ZERO
                        }
                    }
                }
            }
            Side::Ask => {
                if qty.is_zero() {
                    match self.overflow_asks.remove(&price) {
                        Some(old) => {
                            self.ask_depth -= 1;
                            old
                        }
                        None => Qty::ZERO,
                    }
                } else {
                    match self.overflow_asks.insert(price, qty) {
                        Some(old) => old,
                        None => {
                            self.ask_depth += 1;
                            Qty::ZERO
                        }
                    }
                }
            }
        }
    }

    #[inline]
    fn raw_apply(&mut self, side: Side, price: Price, qty: Qty) -> Qty {
        let base_tick = self.base_tick;
        let window_len = self.window_len;
        let idx_opt = self.price_to_idx(price);
        match side {
            Side::Bid => {
                let prev = match idx_opt {
                    Some(idx) => {
                        let slot = &mut self.bid_qtys[idx];
                        let old = *slot;
                        if qty.is_zero() {
                            if !old.is_zero() {
                                *slot = Qty::ZERO;
                                self.bid_bits.clear(idx);
                                self.bid_depth -= 1;
                            }
                        } else {
                            if old.is_zero() {
                                self.bid_bits.set(idx);
                                self.bid_depth += 1;
                            }
                            *slot = qty;
                        }
                        old
                    }
                    None => self.raw_apply_overflow(Side::Bid, price, qty),
                };
                let bid_qtys = &self.bid_qtys;
                let bid_bits = &self.bid_bits;
                let overflow_bids = &self.overflow_bids;
                self.bid_top.on_update(side, price, qty, |anchor| {
                    Self::next_worse_bid(
                        base_tick,
                        window_len,
                        bid_qtys,
                        bid_bits,
                        overflow_bids,
                        anchor,
                    )
                });
                prev
            }
            Side::Ask => {
                let prev = match idx_opt {
                    Some(idx) => {
                        let slot = &mut self.ask_qtys[idx];
                        let old = *slot;
                        if qty.is_zero() {
                            if !old.is_zero() {
                                *slot = Qty::ZERO;
                                self.ask_bits.clear(idx);
                                self.ask_depth -= 1;
                            }
                        } else {
                            if old.is_zero() {
                                self.ask_bits.set(idx);
                                self.ask_depth += 1;
                            }
                            *slot = qty;
                        }
                        old
                    }
                    None => self.raw_apply_overflow(Side::Ask, price, qty),
                };
                let ask_qtys = &self.ask_qtys;
                let ask_bits = &self.ask_bits;
                let overflow_asks = &self.overflow_asks;
                self.ask_top.on_update(side, price, qty, |anchor| {
                    Self::next_worse_ask(
                        base_tick,
                        window_len,
                        ask_qtys,
                        ask_bits,
                        overflow_asks,
                        anchor,
                    )
                });
                prev
            }
        }
    }

    #[inline]
    fn check_cross_single(&self, side: Side, price: Price) -> Result<(), BookError> {
        match side {
            Side::Bid => {
                if let Some(ask) = self.ask_top.best()
                    && price.0 >= ask.price.0
                {
                    return Err(BookError::CrossedBook {
                        side,
                        price,
                        opposite_best: ask.price,
                    });
                }
            }
            Side::Ask => {
                if let Some(bid) = self.bid_top.best()
                    && price.0 <= bid.price.0
                {
                    return Err(BookError::CrossedBook {
                        side,
                        price,
                        opposite_best: bid.price,
                    });
                }
            }
        }
        Ok(())
    }

    #[inline]
    fn check_book_crossed(&self) -> Result<(), BookError> {
        if let (Some(bid), Some(ask)) = (self.bid_top.best(), self.ask_top.best())
            && bid.price.0 >= ask.price.0
        {
            return Err(BookError::CrossedBook {
                side: Side::Bid,
                price: bid.price,
                opposite_best: ask.price,
            });
        }
        Ok(())
    }

    /// Re-centers the flat tick window around `new_center` without reallocating the
    /// fixed window arrays or bitsets. Levels moving out of range spill to overflow,
    /// and overflow levels moving inside the window are promoted to the flat array.
    pub fn recenter(&mut self, new_center: Price) {
        let new_base = self.compute_base_for_center(new_center.0);
        if self.anchored && new_base == self.base_tick {
            return;
        }
        let prev_seq = self.last_update_id;

        let mut bids = Vec::with_capacity(self.bid_depth);
        for idx in self.bid_bits.iter_set() {
            bids.push((self.idx_to_price(idx), self.bid_qtys[idx]));
        }
        for (&p, &q) in &self.overflow_bids {
            bids.push((p, q));
        }

        let mut asks = Vec::with_capacity(self.ask_depth);
        for idx in self.ask_bits.iter_set() {
            asks.push((self.idx_to_price(idx), self.ask_qtys[idx]));
        }
        for (&p, &q) in &self.overflow_asks {
            asks.push((p, q));
        }

        self.clear();
        self.base_tick = new_base;
        self.anchored = true;
        self.last_update_id = prev_seq;

        for (p, q) in bids {
            self.raw_apply(Side::Bid, p, q);
        }
        for (p, q) in asks {
            self.raw_apply(Side::Ask, p, q);
        }
    }

    fn compute_snapshot_center(bids: &[(Price, Qty)], asks: &[(Price, Qty)]) -> Option<i64> {
        let max_bid = bids
            .iter()
            .filter(|(_, q)| q.is_positive())
            .map(|(p, _)| p.0)
            .max();
        let min_ask = asks
            .iter()
            .filter(|(_, q)| q.is_positive())
            .map(|(p, _)| p.0)
            .min();
        match (max_bid, min_ask) {
            (Some(b), Some(a)) => Some(((i128::from(b) + i128::from(a)) / 2) as i64),
            (Some(b), None) => Some(b),
            (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }
}

impl<const K: usize> L2Book for FlatBook<K> {
    fn clear(&mut self) {
        for idx in self.bid_bits.iter_set() {
            self.bid_qtys[idx] = Qty::ZERO;
        }
        for idx in self.ask_bits.iter_set() {
            self.ask_qtys[idx] = Qty::ZERO;
        }
        self.bid_bits.clear_all();
        self.ask_bits.clear_all();
        self.overflow_bids.clear();
        self.overflow_asks.clear();
        self.bid_depth = 0;
        self.ask_depth = 0;
        self.bid_top.clear();
        self.ask_top.clear();
        self.last_update_id = 0;
        self.anchored = false;
    }

    fn apply_snapshot(
        &mut self,
        bids: &[(Price, Qty)],
        asks: &[(Price, Qty)],
        last_update_id: u64,
    ) -> Result<(), BookError> {
        for &(_, qty) in bids.iter().chain(asks.iter()) {
            if qty.is_negative() {
                return Err(BookError::NegativeQty { qty: qty.0 });
            }
        }
        self.clear();
        if let Some(center) = Self::compute_snapshot_center(bids, asks) {
            self.anchor_at(center);
        }
        for &(price, qty) in bids {
            self.raw_apply(Side::Bid, price, qty);
        }
        for &(price, qty) in asks {
            self.raw_apply(Side::Ask, price, qty);
        }
        if let Err(err) = self.check_book_crossed() {
            self.clear();
            return Err(err);
        }
        self.last_update_id = last_update_id;
        Ok(())
    }

    #[inline]
    fn apply_delta(&mut self, side: Side, price: Price, qty: Qty) -> Result<(), BookError> {
        if qty.is_negative() {
            return Err(BookError::NegativeQty { qty: qty.0 });
        }
        if qty.is_positive() {
            self.check_cross_single(side, price)?;
            if !self.anchored {
                self.anchor_at(price.0);
            }
        }
        self.raw_apply(side, price, qty);
        Ok(())
    }

    fn apply_batch(
        &mut self,
        bids: &[(Price, Qty)],
        asks: &[(Price, Qty)],
    ) -> Result<(), BookError> {
        if !self.anchored
            && let Some(center) = Self::compute_snapshot_center(bids, asks)
        {
            self.anchor_at(center);
        }
        self.batch_rollback.clear();
        for &(price, qty) in bids {
            if qty.is_negative() {
                while let Some((side, p, prev)) = self.batch_rollback.pop() {
                    self.raw_apply(side, p, prev);
                }
                return Err(BookError::NegativeQty { qty: qty.0 });
            }
            let prev = self.raw_apply(Side::Bid, price, qty);
            self.batch_rollback.push((Side::Bid, price, prev));
        }
        for &(price, qty) in asks {
            if qty.is_negative() {
                while let Some((side, p, prev)) = self.batch_rollback.pop() {
                    self.raw_apply(side, p, prev);
                }
                return Err(BookError::NegativeQty { qty: qty.0 });
            }
            let prev = self.raw_apply(Side::Ask, price, qty);
            self.batch_rollback.push((Side::Ask, price, prev));
        }
        if let Err(err) = self.check_book_crossed() {
            while let Some((side, price, prev)) = self.batch_rollback.pop() {
                self.raw_apply(side, price, prev);
            }
            return Err(err);
        }
        self.batch_rollback.clear();
        Ok(())
    }

    #[inline]
    fn best_bid(&self) -> Option<BookLevel> {
        self.bid_top.best()
    }

    #[inline]
    fn best_ask(&self) -> Option<BookLevel> {
        self.ask_top.best()
    }

    #[inline]
    fn qty_at(&self, side: Side, price: Price) -> Qty {
        match self.price_to_idx(price) {
            Some(idx) => match side {
                Side::Bid => self.bid_qtys[idx],
                Side::Ask => self.ask_qtys[idx],
            },
            None => match side {
                Side::Bid => self.overflow_bids.get(&price).copied().unwrap_or(Qty::ZERO),
                Side::Ask => self.overflow_asks.get(&price).copied().unwrap_or(Qty::ZERO),
            },
        }
    }

    #[inline]
    fn bid_depth(&self) -> usize {
        self.bid_depth
    }

    #[inline]
    fn ask_depth(&self) -> usize {
        self.ask_depth
    }

    #[inline]
    fn mid_price_x2(&self) -> Option<i64> {
        compute_mid_x2(self.best_bid()?, self.best_ask()?)
    }

    #[inline]
    fn spread_ticks(&self) -> Option<i64> {
        compute_spread_ticks(self.best_bid()?, self.best_ask()?)
    }

    #[inline]
    fn microprice_scaled(&self) -> Option<i64> {
        compute_microprice_scaled(self.best_bid()?, self.best_ask()?)
    }

    #[inline]
    fn top_k_obi_ppm(&self) -> i32 {
        compute_obi_ppm(self.bid_top.qty_sum(), self.ask_top.qty_sum())
    }

    #[inline]
    fn top_k_levels(&self, side: Side, out: &mut [BookLevel]) -> usize {
        match side {
            Side::Bid => self.bid_top.copy_into(out),
            Side::Ask => self.ask_top.copy_into(out),
        }
    }

    fn depth_levels(&self, side: Side, out: &mut [BookLevel]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let mut count = self.top_k_levels(side, out);
        if count < K || count == out.len() {
            return count;
        }
        let mut anchor = out[count - 1].price;
        while count < out.len() {
            let next = match side {
                Side::Bid => Self::next_worse_bid(
                    self.base_tick,
                    self.window_len,
                    &self.bid_qtys,
                    &self.bid_bits,
                    &self.overflow_bids,
                    anchor,
                ),
                Side::Ask => Self::next_worse_ask(
                    self.base_tick,
                    self.window_len,
                    &self.ask_qtys,
                    &self.ask_bits,
                    &self.overflow_asks,
                    anchor,
                ),
            };
            let Some(lvl) = next else {
                break;
            };
            out[count] = lvl;
            anchor = lvl.price;
            count += 1;
        }
        count
    }

    #[inline]
    fn last_update_id(&self) -> u64 {
        self.last_update_id
    }

    #[inline]
    fn set_last_update_id(&mut self, id: u64) {
        self.last_update_id = id;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::btree_book::BTreeBook;

    #[test]
    fn flat_book_next_worse_ask_at_index_zero() {
        // Specifically verify index 0 ask level is returned when anchor < base_tick.
        let mut flat = FlatBook::<2>::with_window(4096);
        let mut bt = BTreeBook::<2>::new();
        flat.anchor_at(2048); // base_tick = 0
        let ask_zero = Price(0);
        let ask_ov = Price(-10);

        for (s, p, q) in [
            (Side::Ask, ask_ov, Qty(5)),
            (Side::Ask, ask_zero, Qty(8)),
            (Side::Ask, Price(5), Qty(12)),
        ] {
            flat.apply_delta(s, p, q).unwrap();
            bt.apply_delta(s, p, q).unwrap();
        }
        assert_eq!(flat.best_ask(), bt.best_ask());

        flat.apply_delta(Side::Ask, ask_ov, Qty::ZERO).unwrap();
        bt.apply_delta(Side::Ask, ask_ov, Qty::ZERO).unwrap();
        assert_eq!(flat.best_ask(), bt.best_ask());
        assert_eq!(flat.top_k_obi_ppm(), bt.top_k_obi_ppm());

        let mut fb = [BookLevel::default(); 2];
        let mut bb = [BookLevel::default(); 2];
        assert_eq!(
            flat.top_k_levels(Side::Ask, &mut fb),
            bt.top_k_levels(Side::Ask, &mut bb)
        );
        assert_eq!(fb, bb);
    }

    #[test]
    fn flat_book_recenter_preserves_state_and_promotes_overflow() {
        let mut flat = FlatBook::<5>::with_window(4096);
        let mut bt = BTreeBook::<5>::new();

        let bids = vec![
            (Price(100), Qty(10)),
            (Price(99), Qty(20)),
            (Price(5000), Qty(30)),
            (Price(-5000), Qty(40)),
        ];
        let asks = vec![
            (Price(5001), Qty(15)),
            (Price(5002), Qty(25)),
            (Price(20_000), Qty(35)),
        ];
        flat.apply_snapshot(&bids, &asks, 77).unwrap();
        bt.apply_snapshot(&bids, &asks, 77).unwrap();

        flat.recenter(Price(100));
        assert_eq!(flat.last_update_id(), 77);
        assert_eq!(flat.best_bid(), bt.best_bid());
        assert_eq!(flat.best_ask(), bt.best_ask());
        assert_eq!(flat.microprice_scaled(), bt.microprice_scaled());
        assert_eq!(flat.top_k_obi_ppm(), bt.top_k_obi_ppm());
        assert_eq!(flat.bid_depth(), bt.bid_depth());
        assert_eq!(flat.ask_depth(), bt.ask_depth());

        flat.recenter(Price(20_000));
        assert_eq!(flat.best_bid(), bt.best_bid());
        assert_eq!(flat.best_ask(), bt.best_ask());
        assert_eq!(flat.qty_at(Side::Bid, Price(-5000)), Qty(40));
        assert_eq!(flat.qty_at(Side::Ask, Price(20_000)), Qty(35));
    }

    #[test]
    fn depth_levels_matches_btree_past_top_k_and_overflow() {
        let mut flat = FlatBook::<5>::with_window(4096);
        let mut bt = BTreeBook::<5>::new();
        let mut bids = Vec::new();
        let mut asks = Vec::new();
        for i in 1..=18i64 {
            bids.push((Price(100_000 - i * 10), Qty(100 + i)));
            asks.push((Price(100_000 + i * 10), Qty(200 + i)));
        }
        // Add overflow levels worse than the window bounds.
        bids.push((Price(50_000), Qty(777)));
        asks.push((Price(150_000), Qty(888)));
        flat.apply_snapshot(&bids, &asks, 1).unwrap();
        bt.apply_snapshot(&bids, &asks, 1).unwrap();

        let mut f_buf = [BookLevel::default(); 20];
        let mut b_buf = [BookLevel::default(); 20];
        for side in [Side::Bid, Side::Ask] {
            let nf = flat.depth_levels(side, &mut f_buf);
            let nb = bt.depth_levels(side, &mut b_buf);
            assert_eq!(nf, nb);
            assert_eq!(nf, 19);
            assert_eq!(&f_buf[..nf], &b_buf[..nb]);
        }
    }
}
