use lob_core::{Price, Qty, Side};
use std::collections::{BTreeMap, VecDeque};

pub const MAX_VP_LEVELS: usize = 2_048;
pub const MAX_VISIBLE_BUBBLES: usize = 240;

/// Aggressor-tagged trade sample retained for bubbles, CVD, and footprint aggregation.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct RawTradeSample {
    pub ts_ns: u64,
    pub price: i64,
    pub qty: i64,
    pub is_buy: bool,
}

/// Aggregated trade bubble positioned at `(slot, price)`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct BubblePoint {
    pub slot: usize,
    pub price: i64,
    pub qty: i64,
    pub is_buy: bool,
    pub is_outlier: bool,
}

/// Aggregates visible trades into bounded `(slot, price_bin, is_buy)` bubbles matched
/// exactly to `buckets` (`visible_candles()` start timestamps) and flags sweeps `>= 3×`
/// median bubble size as outliers (zero `f64`).
pub fn compute_visible_bubbles(
    trades: &VecDeque<RawTradeSample>,
    buckets: &[u64],
    bucket_ns: u64,
    price_bin_ticks: i64,
) -> Vec<BubblePoint> {
    if buckets.is_empty() || bucket_ns == 0 || trades.is_empty() {
        return Vec::new();
    }
    let first_bucket = buckets[0];
    let last_bucket = *buckets.last().unwrap();
    let end_ts = last_bucket.saturating_add(bucket_ns);
    let bin = price_bin_ticks.max(1);
    let start_idx = trades.partition_point(|t| t.ts_ns < first_bucket);
    let mut agg: BTreeMap<(usize, i64, bool), i64> = BTreeMap::new();
    for t in trades.range(start_idx..) {
        if t.ts_ns >= end_ts {
            break;
        }
        let b_start = (t.ts_ns / bucket_ns) * bucket_ns;
        let Ok(slot) = buckets.binary_search(&b_start) else {
            continue;
        };
        let price_bin = (t.price / bin) * bin;
        let entry = agg.entry((slot, price_bin, t.is_buy)).or_insert(0);
        *entry = entry.saturating_add(t.qty);
    }
    if agg.is_empty() {
        return Vec::new();
    }

    let mut pts: Vec<BubblePoint> = agg
        .into_iter()
        .map(|((slot, price, is_buy), qty)| BubblePoint {
            slot,
            price,
            qty,
            is_buy,
            is_outlier: false,
        })
        .collect();

    if pts.len() > MAX_VISIBLE_BUBBLES {
        pts.sort_by_key(|a| std::cmp::Reverse(a.qty));
        pts.truncate(MAX_VISIBLE_BUBBLES);
    }

    let mut qtys: Vec<i64> = pts.iter().map(|p| p.qty).collect();
    qtys.sort_unstable();
    let median = qtys[qtys.len() / 2];
    let threshold = median.saturating_mul(3).max(1);
    for p in &mut pts {
        p.is_outlier = p.qty >= threshold;
    }
    pts
}

/// Bounded session traded volume-at-price (VP) tracker with live POC.
#[derive(Default)]
pub struct SessionVolumeProfile {
    levels: BTreeMap<i64, (i64, i64)>, // price -> (bid_vol/sell_agg, ask_vol/buy_agg)
    max_total: i64,
    poc_price: Option<i64>,
    pub total_buy: i64,
    pub total_sell: i64,
}

impl SessionVolumeProfile {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.levels.clear();
        self.max_total = 0;
        self.poc_price = None;
        self.total_buy = 0;
        self.total_sell = 0;
    }

    pub fn on_trade(&mut self, price: i64, qty: i64, is_buy: bool) {
        if qty <= 0 {
            return;
        }
        if self.levels.len() >= MAX_VP_LEVELS && !self.levels.contains_key(&price) {
            let farthest = self
                .levels
                .keys()
                .next()
                .copied()
                .zip(self.levels.keys().next_back().copied())
                .map(|(lo, hi)| {
                    if (i128::from(price) - i128::from(lo)).abs()
                        >= (i128::from(hi) - i128::from(price)).abs()
                    {
                        lo
                    } else {
                        hi
                    }
                });
            if let Some(k) = farthest {
                self.levels.remove(&k);
                if self.poc_price == Some(k) {
                    self.recompute_poc();
                }
            }
        }
        let entry = self.levels.entry(price).or_insert((0, 0));
        if is_buy {
            entry.1 = entry.1.saturating_add(qty);
            self.total_buy = self.total_buy.saturating_add(qty);
        } else {
            entry.0 = entry.0.saturating_add(qty);
            self.total_sell = self.total_sell.saturating_add(qty);
        }
        let total = entry.0.saturating_add(entry.1);
        if total > self.max_total {
            self.max_total = total;
            self.poc_price = Some(price);
        }
    }

    fn recompute_poc(&mut self) {
        self.max_total = 0;
        self.poc_price = None;
        for (&px, &(s, b)) in &self.levels {
            let tot = s.saturating_add(b);
            if tot > self.max_total {
                self.max_total = tot;
                self.poc_price = Some(px);
            }
        }
    }

    #[inline]
    pub fn vol_at(&self, price: i64) -> (i64, i64) {
        self.levels.get(&price).copied().unwrap_or((0, 0))
    }

    #[inline]
    pub fn total_at(&self, price: i64) -> i64 {
        let (s, b) = self.vol_at(price);
        s.saturating_add(b)
    }

    #[inline]
    pub fn max_total(&self) -> i64 {
        self.max_total
    }

    #[inline]
    pub fn poc_price(&self) -> Option<i64> {
        self.poc_price
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.levels.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.levels.is_empty()
    }
}

/// Pure-integer (`i128`) average-cost Realized & Mark-to-Mid Unrealized P&L tracker.
/// Zero `f64`; handles opens, adds, partial closes, and flips across zero identically.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct PositionPnlTracker {
    pub net_qty: i64,
    pub open_cost_notional: i128,
    pub realized_pnl: i128,
}

impl PositionPnlTracker {
    pub const fn new() -> Self {
        Self {
            net_qty: 0,
            open_cost_notional: 0,
            realized_pnl: 0,
        }
    }

    pub fn reset(&mut self) {
        self.net_qty = 0;
        self.open_cost_notional = 0;
        self.realized_pnl = 0;
    }

    pub fn on_fill(&mut self, side: Side, fill_price: Price, fill_qty: Qty) {
        if fill_qty.0 <= 0 {
            return;
        }
        let dq = match side {
            Side::Bid => fill_qty.0,
            Side::Ask => -fill_qty.0,
        };
        let px = i128::from(fill_price.0);

        if self.net_qty == 0 || (self.net_qty > 0) == (dq > 0) {
            self.open_cost_notional = self
                .open_cost_notional
                .saturating_add(i128::from(dq).saturating_mul(px));
            self.net_qty = self.net_qty.saturating_add(dq);
            return;
        }

        let net_abs = i128::from(self.net_qty.abs());
        let dq_abs = dq.abs();
        let close_abs = dq_abs.min(self.net_qty.abs());
        let close_notional_at_cost = (self.open_cost_notional * i128::from(close_abs)) / net_abs;
        let fill_close_notional = i128::from(close_abs).saturating_mul(px);

        if self.net_qty > 0 {
            // Closing long with sell fill.
            self.realized_pnl = self
                .realized_pnl
                .saturating_add(fill_close_notional - close_notional_at_cost);
        } else {
            // Closing short with buy fill (`open_cost_notional` is negative for shorts).
            self.realized_pnl = self
                .realized_pnl
                .saturating_add((-close_notional_at_cost) - fill_close_notional);
        }
        self.open_cost_notional -= close_notional_at_cost;

        let new_net = self.net_qty.saturating_add(dq);
        let rem = dq_abs - close_abs;
        if rem > 0 {
            let rem_signed = if dq > 0 { rem } else { -rem };
            self.open_cost_notional = i128::from(rem_signed).saturating_mul(px);
        } else if new_net == 0 {
            self.open_cost_notional = 0;
        }
        self.net_qty = new_net;
    }

    #[inline]
    pub fn realized_pnl(&self) -> i128 {
        self.realized_pnl
    }

    #[inline]
    pub fn unrealized_pnl(&self, mid_x2: Option<i64>) -> i128 {
        if self.net_qty == 0 {
            return 0;
        }
        let Some(mx2) = mid_x2 else {
            return 0;
        };
        let mark_notional = (i128::from(self.net_qty) * i128::from(mx2)) / 2;
        mark_notional - self.open_cost_notional
    }
}

/// Single price-bin cell inside a Footprint (Cluster) bar.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct ClusterCell {
    pub price_bin: i64,
    pub bid_vol: i64, // sell-aggressor hitting bid
    pub ask_vol: i64, // buy-aggressor lifting ask
    pub buy_imb: bool,
    pub sell_imb: bool,
}

/// Aggregated Footprint (Cluster) bar derived from exact aggressor-tagged trades.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct FootprintBar {
    pub bucket_start_ns: u64,
    pub cells: Vec<ClusterCell>,
    pub total_vol: i64,
    pub delta: i64,
    pub poc_bin: i64,
}

/// Computes grouped-tick Footprint bars aligned to `visible_bucket_starts` with exact
/// bid/ask volume split, bar delta, POC, and diagonal imbalance flags (`ratio`: e.g. `3`).
pub fn compute_visible_footprints(
    trades: &VecDeque<RawTradeSample>,
    visible_bucket_starts: &[u64],
    bucket_ns: u64,
    bin_ticks: i64,
    imb_ratio: i64,
) -> Vec<FootprintBar> {
    if visible_bucket_starts.is_empty() || bucket_ns == 0 {
        return Vec::new();
    }
    let bin = bin_ticks.max(1);
    let ratio = imb_ratio.max(2);
    let first_b = visible_bucket_starts[0];
    let last_b = *visible_bucket_starts.last().unwrap();

    let mut per_bar: BTreeMap<u64, BTreeMap<i64, (i64, i64)>> = BTreeMap::new();
    for t in trades {
        let b = (t.ts_ns / bucket_ns) * bucket_ns;
        if b < first_b || b > last_b {
            continue;
        }
        let price_bin = (t.price / bin) * bin;
        let cell = per_bar
            .entry(b)
            .or_default()
            .entry(price_bin)
            .or_insert((0, 0));
        if t.is_buy {
            cell.1 = cell.1.saturating_add(t.qty);
        } else {
            cell.0 = cell.0.saturating_add(t.qty);
        }
    }

    let mut out = Vec::with_capacity(visible_bucket_starts.len());
    for &b in visible_bucket_starts {
        let Some(map) = per_bar.get(&b) else {
            out.push(FootprintBar {
                bucket_start_ns: b,
                cells: Vec::new(),
                total_vol: 0,
                delta: 0,
                poc_bin: 0,
            });
            continue;
        };
        let mut total_vol = 0i64;
        let mut delta = 0i64;
        let mut poc_bin = 0i64;
        let mut poc_vol = -1i64;
        let mut cells = Vec::with_capacity(map.len());
        for (&price_bin, &(bid_vol, ask_vol)) in map {
            let tv = bid_vol.saturating_add(ask_vol);
            total_vol = total_vol.saturating_add(tv);
            delta = delta.saturating_add(ask_vol.saturating_sub(bid_vol));
            if tv > poc_vol {
                poc_vol = tv;
                poc_bin = price_bin;
            }
            // Diagonal imbalances: ask[p] vs bid[p - bin], bid[p] vs ask[p + bin].
            let lower_bid = map.get(&(price_bin - bin)).map(|x| x.0).unwrap_or(0);
            let upper_ask = map.get(&(price_bin + bin)).map(|x| x.1).unwrap_or(0);
            let buy_imb = ask_vol > 0 && ask_vol >= lower_bid.saturating_mul(ratio);
            let sell_imb = bid_vol > 0 && bid_vol >= upper_ask.saturating_mul(ratio);
            cells.push(ClusterCell {
                price_bin,
                bid_vol,
                ask_vol,
                buy_imb,
                sell_imb,
            });
        }
        out.push(FootprintBar {
            bucket_start_ns: b,
            cells,
            total_vol,
            delta,
            poc_bin,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pnl_tracker_handles_open_partial_close_and_flip_conservation() {
        let mut pnl = PositionPnlTracker::new();
        // Open long 10 @ 100.
        pnl.on_fill(Side::Bid, Price(100), Qty(10));
        assert_eq!(pnl.net_qty, 10);
        assert_eq!(pnl.realized_pnl(), 0);
        assert_eq!(pnl.unrealized_pnl(Some(210)), 50); // mid=105 -> +5 * 10

        // Partial close 4 @ 110 -> realized +40, remaining 6 @ 100.
        pnl.on_fill(Side::Ask, Price(110), Qty(4));
        assert_eq!(pnl.net_qty, 6);
        assert_eq!(pnl.realized_pnl(), 40);
        assert_eq!(pnl.unrealized_pnl(Some(210)), 30);

        // Flip to short 4 via sell 10 @ 120 -> close 6 (+120) + open short 4 @ 120.
        pnl.on_fill(Side::Ask, Price(120), Qty(10));
        assert_eq!(pnl.net_qty, -4);
        assert_eq!(pnl.realized_pnl(), 160);
        assert_eq!(pnl.unrealized_pnl(Some(230)), 20); // mid=115 -> short gain +5 * 4

        // Cover short 4 @ 110 -> realized +40 => total 200.
        pnl.on_fill(Side::Bid, Price(110), Qty(4));
        assert_eq!(pnl.net_qty, 0);
        assert_eq!(pnl.realized_pnl(), 200);
        assert_eq!(pnl.unrealized_pnl(Some(999)), 0);
    }

    #[test]
    fn footprint_clusters_compute_delta_poc_and_diagonal_imbalances() {
        let mut trades = VecDeque::new();
        trades.push_back(RawTradeSample {
            ts_ns: 1_000_000_000,
            price: 100,
            qty: 10,
            is_buy: false,
        });
        trades.push_back(RawTradeSample {
            ts_ns: 1_100_000_000,
            price: 110,
            qty: 50,
            is_buy: true,
        });
        let bars = compute_visible_footprints(&trades, &[1_000_000_000], 1_000_000_000, 10, 3);
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].total_vol, 60);
        assert_eq!(bars[0].delta, 40);
        assert_eq!(bars[0].poc_bin, 110);
        // ask[110]=50 >= 3 * bid[100]=10 -> buy_imb = true.
        let c110 = bars[0].cells.iter().find(|c| c.price_bin == 110).unwrap();
        assert!(c110.buy_imb);
    }

    #[test]
    fn bubbles_aggregate_slots_and_flag_outliers() {
        let mut trades = VecDeque::new();
        for (i, q) in [(0u64, 5i64), (1, 5), (2, 6), (3, 100)].into_iter() {
            trades.push_back(RawTradeSample {
                ts_ns: (i + 1) * 1_000_000_000,
                price: 1000,
                qty: q,
                is_buy: true,
            });
        }
        let buckets = [1_000_000_000u64, 2_000_000_000, 3_000_000_000, 4_000_000_000];
        let pts = compute_visible_bubbles(&trades, &buckets, 1_000_000_000, 10);
        assert_eq!(pts.len(), 4);
        assert!(pts.iter().find(|p| p.qty == 100).unwrap().is_outlier);
        assert!(!pts.iter().find(|p| p.qty == 5).unwrap().is_outlier);

        // Verify sparse buckets (gap seconds without trades) still map to exact candle slot index.
        let sparse_buckets = [1_000_000_000u64, 4_000_000_000];
        let sparse_pts = compute_visible_bubbles(&trades, &sparse_buckets, 1_000_000_000, 10);
        assert_eq!(sparse_pts.len(), 2);
        assert_eq!(sparse_pts.iter().find(|p| p.qty == 100).unwrap().slot, 1);
    }

    #[test]
    fn session_vp_caps_memory_and_tracks_poc() {
        let mut vp = SessionVolumeProfile::new();
        for p in 0..(MAX_VP_LEVELS as i64 + 50) {
            vp.on_trade(p, 1, true);
        }
        assert!(vp.len() <= MAX_VP_LEVELS);
        vp.on_trade(500, 50, false);
        assert_eq!(vp.poc_price(), Some(500));
        assert_eq!(vp.total_at(500), 51);
    }
}
