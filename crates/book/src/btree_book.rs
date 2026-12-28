use crate::metrics::{
    TopKTracker, compute_microprice_scaled, compute_mid_x2, compute_obi_ppm, compute_spread_ticks,
};
use crate::traits::{BookLevel, L2Book};
use lob_core::{BookError, Price, Qty, Side};
use std::collections::BTreeMap;
use std::ops::Bound;

const ROLLBACK_INIT_CAP: usize = 256;

/// Reference L2 order book backed by `BTreeMap<Price, Qty>`.
pub struct BTreeBook<const K: usize = 5> {
    bids: BTreeMap<Price, Qty>,
    asks: BTreeMap<Price, Qty>,
    bid_top: TopKTracker<K>,
    ask_top: TopKTracker<K>,
    last_update_id: u64,
    batch_rollback: Vec<(Side, Price, Qty)>,
}

impl<const K: usize> Default for BTreeBook<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const K: usize> BTreeBook<K> {
    pub fn new() -> Self {
        Self {
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            bid_top: TopKTracker::new(),
            ask_top: TopKTracker::new(),
            last_update_id: 0,
            batch_rollback: Vec::with_capacity(ROLLBACK_INIT_CAP),
        }
    }

    pub fn iter_side(&self, side: Side) -> impl Iterator<Item = (Price, Qty)> + '_ {
        let map = match side {
            Side::Bid => &self.bids,
            Side::Ask => &self.asks,
        };
        map.iter().map(|(&p, &q)| (p, q))
    }

    #[inline]
    fn raw_apply(&mut self, side: Side, price: Price, qty: Qty) -> Qty {
        match side {
            Side::Bid => {
                let prev = if qty.is_zero() {
                    self.bids.remove(&price).unwrap_or(Qty::ZERO)
                } else {
                    self.bids.insert(price, qty).unwrap_or(Qty::ZERO)
                };
                let bids = &self.bids;
                self.bid_top.on_update(side, price, qty, |anchor| {
                    bids.range((Bound::Unbounded, Bound::Excluded(anchor)))
                        .next_back()
                        .map(|(&p, &q)| BookLevel { price: p, qty: q })
                });
                prev
            }
            Side::Ask => {
                let prev = if qty.is_zero() {
                    self.asks.remove(&price).unwrap_or(Qty::ZERO)
                } else {
                    self.asks.insert(price, qty).unwrap_or(Qty::ZERO)
                };
                let asks = &self.asks;
                self.ask_top.on_update(side, price, qty, |anchor| {
                    asks.range((Bound::Excluded(anchor), Bound::Unbounded))
                        .next()
                        .map(|(&p, &q)| BookLevel { price: p, qty: q })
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
}

impl<const K: usize> L2Book for BTreeBook<K> {
    fn clear(&mut self) {
        self.bids.clear();
        self.asks.clear();
        self.bid_top.clear();
        self.ask_top.clear();
        self.last_update_id = 0;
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
        }
        self.raw_apply(side, price, qty);
        Ok(())
    }

    fn apply_batch(
        &mut self,
        bids: &[(Price, Qty)],
        asks: &[(Price, Qty)],
    ) -> Result<(), BookError> {
        for &(_, qty) in bids.iter().chain(asks.iter()) {
            if qty.is_negative() {
                return Err(BookError::NegativeQty { qty: qty.0 });
            }
        }
        self.batch_rollback.clear();
        for &(price, qty) in bids {
            let prev = self.raw_apply(Side::Bid, price, qty);
            self.batch_rollback.push((Side::Bid, price, prev));
        }
        for &(price, qty) in asks {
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
        match side {
            Side::Bid => self.bids.get(&price).copied().unwrap_or(Qty::ZERO),
            Side::Ask => self.asks.get(&price).copied().unwrap_or(Qty::ZERO),
        }
    }

    #[inline]
    fn bid_depth(&self) -> usize {
        self.bids.len()
    }

    #[inline]
    fn ask_depth(&self) -> usize {
        self.asks.len()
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
        let mut count = 0usize;
        match side {
            Side::Bid => {
                for (&price, &qty) in self.bids.iter().rev() {
                    out[count] = BookLevel { price, qty };
                    count += 1;
                    if count == out.len() {
                        break;
                    }
                }
            }
            Side::Ask => {
                for (&price, &qty) in &self.asks {
                    out[count] = BookLevel { price, qty };
                    count += 1;
                    if count == out.len() {
                        break;
                    }
                }
            }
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
