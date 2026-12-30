use lob_core::Side;
use std::collections::VecDeque;

/// Default post-fill markout horizons in nanoseconds: `+100ms`, `+1s`, `+5s`, `+30s`.
pub const DEFAULT_MARKOUT_HORIZONS_NS: [u64; 4] = [
    100_000_000,
    1_000_000_000,
    5_000_000_000,
    30_000_000_000,
];

/// Display labels matching [`DEFAULT_MARKOUT_HORIZONS_NS`].
pub const DEFAULT_MARKOUT_LABELS: [&str; 4] = ["+100ms", "+1s", "+5s", "+30s"];

/// Single simulated fill with post-fill forward mid-price markouts.
///
/// Sign conventions (where `s = +1` for `Bid` fill, `s = -1` for `Ask` fill):
/// - `Spread Capture = s * (mid_at_fill - fill_px)` (positive for passive maker fills)
/// - `Adverse Selection(h) = s * (mid_at_fill - mid_{t+h})` (positive = toxic flow against us)
/// - `Markout PnL(h) = s * (mid_{t+h} - fill_px) = Spread Capture - Adverse Selection(h)`
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct FillMarkoutRecord {
    pub ts_ns: u64,
    pub side: Side,
    pub fill_px: f64,
    pub mid_at_fill: f64,
    pub qty: f64,
    pub is_maker: bool,
    pub fee_bps: f64,
    pub mid_after: [Option<f64>; 4],
}

impl FillMarkoutRecord {
    #[inline]
    pub fn side_sign(&self) -> f64 {
        match self.side {
            Side::Bid => 1.0,
            Side::Ask => -1.0,
        }
    }

    #[inline]
    pub fn notional_at_mid(&self) -> f64 {
        self.mid_at_fill * self.qty
    }

    #[inline]
    pub fn spread_capture_usd(&self) -> f64 {
        self.side_sign() * (self.mid_at_fill - self.fill_px) * self.qty
    }

    #[inline]
    pub fn spread_capture_bps(&self) -> f64 {
        self.side_sign() * (self.mid_at_fill - self.fill_px) / self.mid_at_fill * 10_000.0
    }

    #[inline]
    pub fn adverse_selection_usd(&self, h: usize) -> Option<f64> {
        self.mid_after[h].map(|m| self.side_sign() * (self.mid_at_fill - m) * self.qty)
    }

    #[inline]
    pub fn adverse_selection_bps(&self, h: usize) -> Option<f64> {
        self.mid_after[h]
            .map(|m| self.side_sign() * (self.mid_at_fill - m) / self.mid_at_fill * 10_000.0)
    }

    #[inline]
    pub fn markout_pnl_usd(&self, h: usize) -> Option<f64> {
        self.mid_after[h].map(|m| self.side_sign() * (m - self.fill_px) * self.qty)
    }

    #[inline]
    pub fn markout_pnl_bps(&self, h: usize) -> Option<f64> {
        self.mid_after[h]
            .map(|m| self.side_sign() * (m - self.fill_px) / self.mid_at_fill * 10_000.0)
    }

    #[inline]
    pub fn fee_usd(&self) -> f64 {
        self.fill_px * self.qty * (self.fee_bps * 1e-4)
    }
}

/// Notional-weighted aggregate markout decomposition at a single horizon `h`.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct HorizonMarkoutStats {
    pub horizon_ns: u64,
    pub resolved_fills: u64,
    pub resolved_notional_usd: f64,
    pub spread_capture_usd: f64,
    pub spread_capture_bps: f64,
    pub adverse_selection_usd: f64,
    pub adverse_selection_bps: f64,
    pub markout_pnl_usd: f64,
    pub markout_pnl_bps: f64,
    pub fee_usd: f64,
    pub fee_bps: f64,
    pub net_markout_usd: f64,
    pub net_markout_bps: f64,
}

/// Aggregate markout stats across all fills in a bucket (`All`, `Maker`, or `Taker`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct MarkoutBucketSummary {
    pub fills: u64,
    pub total_notional_usd: f64,
    pub all_fills_spread_capture_usd: f64,
    pub all_fills_spread_capture_bps: f64,
    pub all_fills_fee_usd: f64,
    pub all_fills_fee_bps: f64,
    pub horizons: [HorizonMarkoutStats; 4],
}

/// Complete post-fill markout decomposition split by `All`, `Maker`, and `Taker`.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct MarkoutSummary {
    pub all: MarkoutBucketSummary,
    pub maker: MarkoutBucketSummary,
    pub taker: MarkoutBucketSummary,
}

/// Online FIFO post-fill markout tracker with zero look-ahead.
#[derive(Clone, Debug)]
pub struct MarkoutTracker {
    horizons_ns: [u64; 4],
    records: Vec<FillMarkoutRecord>,
    pending: [VecDeque<usize>; 4],
}

impl Default for MarkoutTracker {
    fn default() -> Self {
        Self::new(DEFAULT_MARKOUT_HORIZONS_NS)
    }
}

impl MarkoutTracker {
    pub fn new(horizons_ns: [u64; 4]) -> Self {
        Self {
            horizons_ns,
            records: Vec::new(),
            pending: [
                VecDeque::new(),
                VecDeque::new(),
                VecDeque::new(),
                VecDeque::new(),
            ],
        }
    }

    pub fn reset(&mut self) {
        self.records.clear();
        for q in &mut self.pending {
            q.clear();
        }
    }

    pub fn horizons_ns(&self) -> [u64; 4] {
        self.horizons_ns
    }

    pub fn records(&self) -> &[FillMarkoutRecord] {
        &self.records
    }

    /// Registers a simulated fill; forward mid-prices remain `None` until `ts_ns + h` arrives.
    #[allow(clippy::too_many_arguments)]
    pub fn on_fill(
        &mut self,
        ts_ns: u64,
        side: Side,
        fill_px: f64,
        mid_at_fill: f64,
        qty: f64,
        is_maker: bool,
        fee_bps: f64,
    ) {
        if qty <= 0.0
            || fill_px <= 0.0
            || mid_at_fill <= 0.0
            || !qty.is_finite()
            || !fill_px.is_finite()
            || !mid_at_fill.is_finite()
            || !fee_bps.is_finite()
        {
            return;
        }
        let idx = self.records.len();
        self.records.push(FillMarkoutRecord {
            ts_ns,
            side,
            fill_px,
            mid_at_fill,
            qty,
            is_maker,
            fee_bps,
            mid_after: [None; 4],
        });
        for q in &mut self.pending {
            q.push_back(idx);
        }
    }

    /// Advances the event-time clock and resolves any pending fills whose horizon elapsed.
    #[inline]
    pub fn on_mid(&mut self, ts_ns: u64, mid_usd: f64) {
        if mid_usd <= 0.0 || !mid_usd.is_finite() {
            return;
        }
        for (h, &horizon_ns) in self.horizons_ns.iter().enumerate() {
            while let Some(&idx) = self.pending[h].front() {
                if self.records[idx].ts_ns.saturating_add(horizon_ns) <= ts_ns {
                    self.pending[h].pop_front();
                    self.records[idx].mid_after[h] = Some(mid_usd);
                } else {
                    break;
                }
            }
        }
    }

    /// Aggregates notional-weighted markout statistics split by `All`, `Maker`, and `Taker`.
    pub fn summary(&self) -> MarkoutSummary {
        MarkoutSummary {
            all: self.summarize_bucket(|_| true),
            maker: self.summarize_bucket(|r| r.is_maker),
            taker: self.summarize_bucket(|r| !r.is_maker),
        }
    }

    fn summarize_bucket(&self, pred: impl Fn(&FillMarkoutRecord) -> bool) -> MarkoutBucketSummary {
        let mut out = MarkoutBucketSummary {
            horizons: self.horizons_ns.map(|horizon_ns| HorizonMarkoutStats {
                horizon_ns,
                ..HorizonMarkoutStats::default()
            }),
            ..MarkoutBucketSummary::default()
        };

        for rec in self.records.iter().filter(|r| pred(r)) {
            let notional = rec.notional_at_mid();
            let sc_usd = rec.spread_capture_usd();
            let fee_usd = rec.fee_usd();
            out.fills += 1;
            out.total_notional_usd += notional;
            out.all_fills_spread_capture_usd += sc_usd;
            out.all_fills_fee_usd += fee_usd;

            for (h, st) in out.horizons.iter_mut().enumerate() {
                if let (Some(as_usd), Some(mk_usd)) =
                    (rec.adverse_selection_usd(h), rec.markout_pnl_usd(h))
                {
                    st.resolved_fills += 1;
                    st.resolved_notional_usd += notional;
                    st.spread_capture_usd += sc_usd;
                    st.adverse_selection_usd += as_usd;
                    st.markout_pnl_usd += mk_usd;
                    st.fee_usd += fee_usd;
                    st.net_markout_usd += mk_usd - fee_usd;
                }
            }
        }

        if out.total_notional_usd > 0.0 {
            out.all_fills_spread_capture_bps =
                (out.all_fills_spread_capture_usd / out.total_notional_usd) * 10_000.0;
            out.all_fills_fee_bps = (out.all_fills_fee_usd / out.total_notional_usd) * 10_000.0;
        }
        for st in &mut out.horizons {
            if st.resolved_notional_usd > 0.0 {
                let scale = 10_000.0 / st.resolved_notional_usd;
                st.spread_capture_bps = st.spread_capture_usd * scale;
                st.adverse_selection_bps = st.adverse_selection_usd * scale;
                st.markout_pnl_bps = st.markout_pnl_usd * scale;
                st.fee_bps = st.fee_usd * scale;
                st.net_markout_bps = st.net_markout_usd * scale;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_markout_identity_per_fill_and_aggregate() {
        let mut tracker = MarkoutTracker::default();
        // Passive bid maker fill below mid (+1 USD spread capture per BTC).
        tracker.on_fill(1_000_000_000, Side::Bid, 94_999.0, 95_000.0, 0.2, true, 0.0);
        // Passive ask maker fill above mid (+1 USD spread capture per BTC).
        tracker.on_fill(1_050_000_000, Side::Ask, 95_001.0, 95_000.0, 0.3, true, -0.5);
        // Crossing taker bid fill above mid (-1 USD spread capture per BTC).
        tracker.on_fill(1_080_000_000, Side::Bid, 95_001.0, 95_000.0, 0.1, false, 4.0);

        // Advance past +100ms, +1s, +5s, +30s with varying mid moves (toxic + favorable).
        tracker.on_mid(1_200_000_000, 94_995.0);
        tracker.on_mid(2_200_000_000, 94_990.0);
        tracker.on_mid(6_200_000_000, 95_004.0);
        tracker.on_mid(31_200_000_000, 95_012.0);

        // Per-fill exact identity (USD & bps) across all horizons.
        for rec in tracker.records() {
            for h in 0..4 {
                let sc_usd = rec.spread_capture_usd();
                let as_usd = rec.adverse_selection_usd(h).unwrap();
                let mk_usd = rec.markout_pnl_usd(h).unwrap();
                assert!(
                    (mk_usd - (sc_usd - as_usd)).abs() < 1e-9,
                    "USD identity mismatch h={h}: mk={mk_usd} sc={sc_usd} as={as_usd}"
                );
                let sc_bps = rec.spread_capture_bps();
                let as_bps = rec.adverse_selection_bps(h).unwrap();
                let mk_bps = rec.markout_pnl_bps(h).unwrap();
                assert!(
                    (mk_bps - (sc_bps - as_bps)).abs() < 1e-9,
                    "bps identity mismatch h={h}: mk={mk_bps} sc={sc_bps} as={as_bps}"
                );
            }
        }

        // Aggregate identity across All, Maker, and Taker buckets.
        let sum = tracker.summary();
        for bucket in [sum.all, sum.maker, sum.taker] {
            for st in bucket.horizons {
                assert_eq!(st.resolved_fills, bucket.fills);
                assert!(
                    (st.markout_pnl_usd - (st.spread_capture_usd - st.adverse_selection_usd)).abs()
                        < 1e-9
                );
                assert!(
                    (st.markout_pnl_bps - (st.spread_capture_bps - st.adverse_selection_bps)).abs()
                        < 1e-9
                );
                assert!(
                    (st.net_markout_usd - (st.markout_pnl_usd - st.fee_usd)).abs() < 1e-9
                );
            }
        }
    }

    #[test]
    fn sign_conventions_and_no_look_ahead() {
        let mut tracker = MarkoutTracker::default();
        // Passive maker bid filled at 99,990 when mid is 100,000 -> +10 spread capture.
        tracker.on_fill(1_000_000_000, Side::Bid, 99_990.0, 100_000.0, 1.0, true, 0.0);
        // Aggressive taker bid filled at 100,010 when mid is 100,000 -> -10 spread capture.
        tracker.on_fill(1_000_000_000, Side::Bid, 100_010.0, 100_000.0, 1.0, false, 4.0);

        // Before +100ms elapses, nothing may resolve (zero look-ahead).
        tracker.on_mid(1_099_999_999, 99_900.0);
        for rec in tracker.records() {
            assert!(rec.mid_after.iter().all(|m| m.is_none()));
        }
        assert_eq!(tracker.summary().all.horizons[0].resolved_fills, 0);

        // At exactly +100ms, mid dropped from 100,000 to 99,950 (toxic for buyers).
        tracker.on_mid(1_100_000_000, 99_950.0);
        let sum = tracker.summary();
        let mk_100 = sum.maker.horizons[0];
        let tk_100 = sum.taker.horizons[0];
        assert_eq!(mk_100.resolved_fills, 1);
        assert!(mk_100.spread_capture_usd > 0.0);
        assert!(mk_100.adverse_selection_usd > 0.0);
        assert!((mk_100.markout_pnl_usd - (-40.0)).abs() < 1e-9);
        assert!(tk_100.spread_capture_usd < 0.0);
        assert!(tk_100.adverse_selection_usd > 0.0);
        assert!((tk_100.markout_pnl_usd - (-60.0)).abs() < 1e-9);

        // Longer horizons remain unresolved at stream end.
        assert_eq!(sum.all.horizons[1].resolved_fills, 0);
        assert_eq!(sum.all.horizons[2].resolved_fills, 0);
        assert_eq!(sum.all.horizons[3].resolved_fills, 0);
    }
}
