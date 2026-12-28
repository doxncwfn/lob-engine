use crate::traits::BookLevel;
use lob_core::{Price, Qty, SCALE_PPM, Side};

const SCALE_PPM_128: i128 = SCALE_PPM as i128;

#[inline]
pub fn compute_mid_x2(bid: BookLevel, ask: BookLevel) -> Option<i64> {
    bid.price.0.checked_add(ask.price.0)
}

#[inline]
pub fn compute_spread_ticks(bid: BookLevel, ask: BookLevel) -> Option<i64> {
    ask.price.0.checked_sub(bid.price.0)
}

/// Computes `((ask * bid_qty + bid * ask_qty) * SCALE_PPM) / (bid_qty + ask_qty)`
/// written as `bid * SCALE_PPM + ((ask - bid) * bid_qty * SCALE_PPM) / (bid_qty + ask_qty)`
/// to minimize intermediate magnitude while staying 100% integer fixed-point.
#[inline]
pub fn compute_microprice_scaled(bid: BookLevel, ask: BookLevel) -> Option<i64> {
    let bid_p = i128::from(bid.price.0);
    let ask_p = i128::from(ask.price.0);
    let bid_q = i128::from(bid.qty.0);
    let ask_q = i128::from(ask.qty.0);
    let denom = bid_q.checked_add(ask_q)?;
    if denom <= 0 {
        return None;
    }
    let base = bid_p.checked_mul(SCALE_PPM_128)?;
    let diff = ask_p.checked_sub(bid_p)?;
    let frac = diff.checked_mul(bid_q)?.checked_mul(SCALE_PPM_128)? / denom;
    i64::try_from(base.checked_add(frac)?).ok()
}

/// Computes top-K order book imbalance in `[-1_000_000, +1_000_000]`.
#[inline]
pub fn compute_obi_ppm(bid_sum: i128, ask_sum: i128) -> i32 {
    let denom = bid_sum + ask_sum;
    if denom == 0 {
        return 0;
    }
    let num = (bid_sum - ask_sum) * SCALE_PPM_128;
    (num / denom) as i32
}

#[inline]
fn is_better(side: Side, a: Price, b: Price) -> bool {
    match side {
        Side::Bid => a.0 > b.0,
        Side::Ask => a.0 < b.0,
    }
}

/// Stack-allocated incremental top-K level tracker.
///
/// Maintains the `K` best price levels sorted best-to-worst along with their exact
/// summed quantity (`i128`) so `best()`, `top_k_obi_ppm()`, and `top_k_levels()`
/// run in O(1) without scanning the backing book.
#[derive(Copy, Clone, Debug)]
pub struct TopKTracker<const K: usize> {
    levels: [BookLevel; K],
    len: usize,
    qty_sum: i128,
}

impl<const K: usize> Default for TopKTracker<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const K: usize> TopKTracker<K> {
    #[inline]
    pub const fn new() -> Self {
        const { assert!(K > 0, "TopKTracker K must be > 0") };
        Self {
            levels: [BookLevel {
                price: Price(0),
                qty: Qty(0),
            }; K],
            len: 0,
            qty_sum: 0,
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
        self.qty_sum = 0;
    }

    #[inline]
    pub fn best(&self) -> Option<BookLevel> {
        if self.len == 0 {
            None
        } else {
            Some(self.levels[0])
        }
    }

    #[inline]
    pub fn qty_sum(&self) -> i128 {
        self.qty_sum
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn copy_into(&self, out: &mut [BookLevel]) -> usize {
        let n = self.len.min(out.len());
        out[..n].copy_from_slice(&self.levels[..n]);
        n
    }

    /// Incrementally updates top-K state after the backing store has already applied
    /// `(side, price, new_qty)`.
    ///
    /// When a level inside a full top-K cache is deleted, `next_worse(anchor)` is called
    /// exactly once to fetch the single best level strictly worse than `anchor`.
    #[inline]
    pub fn on_update<F>(&mut self, side: Side, price: Price, new_qty: Qty, next_worse: F)
    where
        F: FnOnce(Price) -> Option<BookLevel>,
    {
        if new_qty.is_zero() {
            if self.len == 0 || is_better(side, self.levels[self.len - 1].price, price) {
                return;
            }
            if let Some(idx) = self.levels[..self.len].iter().position(|l| l.price == price) {
                self.qty_sum -= i128::from(self.levels[idx].qty.0);
                self.levels.copy_within((idx + 1)..self.len, idx);
                self.len -= 1;
                if self.len == K - 1 {
                    let anchor = if self.len > 0 {
                        self.levels[self.len - 1].price
                    } else {
                        price
                    };
                    if let Some(replacement) = next_worse(anchor) {
                        self.levels[self.len] = replacement;
                        self.qty_sum += i128::from(replacement.qty.0);
                        self.len += 1;
                    }
                }
            }
            return;
        }

        // Fast-path reject: cache is full and price is strictly worse than the K-th level.
        if self.len == K && is_better(side, self.levels[K - 1].price, price) {
            return;
        }

        let mut ins = self.len;
        for i in 0..self.len {
            let lvl = self.levels[i];
            if lvl.price == price {
                self.qty_sum += i128::from(new_qty.0) - i128::from(lvl.qty.0);
                self.levels[i].qty = new_qty;
                return;
            }
            if is_better(side, price, lvl.price) {
                ins = i;
                break;
            }
        }

        if self.len == K {
            self.qty_sum -= i128::from(self.levels[K - 1].qty.0);
            self.levels.copy_within(ins..(K - 1), ins + 1);
            self.levels[ins] = BookLevel {
                price,
                qty: new_qty,
            };
            self.qty_sum += i128::from(new_qty.0);
        } else {
            self.levels.copy_within(ins..self.len, ins + 1);
            self.levels[ins] = BookLevel {
                price,
                qty: new_qty,
            };
            self.len += 1;
            self.qty_sum += i128::from(new_qty.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_math() {
        let bid = BookLevel {
            price: Price(100),
            qty: Qty(30),
        };
        let ask = BookLevel {
            price: Price(101),
            qty: Qty(10),
        };
        assert_eq!(compute_mid_x2(bid, ask), Some(201));
        assert_eq!(compute_spread_ticks(bid, ask), Some(1));
        // microprice = 100 + (1 * 30 / 40) = 100.75 -> 100_750_000
        assert_eq!(compute_microprice_scaled(bid, ask), Some(100_750_000));
        assert_eq!(compute_obi_ppm(30, 10), 500_000);
        assert_eq!(compute_obi_ppm(10, 30), -500_000);
        assert_eq!(compute_obi_ppm(0, 0), 0);
    }

    #[test]
    fn top_k_single_level_refill() {
        let mut t: TopKTracker<1> = TopKTracker::new();
        t.on_update(Side::Bid, Price(100), Qty(5), |_| None);
        assert_eq!(
            t.best(),
            Some(BookLevel {
                price: Price(100),
                qty: Qty(5)
            })
        );
        t.on_update(Side::Bid, Price(100), Qty(0), |anchor| {
            assert_eq!(anchor, Price(100));
            Some(BookLevel {
                price: Price(99),
                qty: Qty(7),
            })
        });
        assert_eq!(
            t.best(),
            Some(BookLevel {
                price: Price(99),
                qty: Qty(7)
            })
        );
        assert_eq!(t.qty_sum(), 7);
    }
}
