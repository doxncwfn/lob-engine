use crate::order_flow::{
    BubblePoint, FootprintBar, RawTradeSample, compute_visible_bubbles, compute_visible_footprints,
};
use super::{DEFAULT_VISIBLE_CANDLES, MAX_CANDLES, MAX_RAW_TRADES, MAX_VISIBLE_CANDLES, MIN_VISIBLE_CANDLES, RIGHT_MARGIN_SLOTS};
use std::collections::VecDeque;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum CandleTimeframe {
    S1,
    S5,
    M1,
}

impl CandleTimeframe {
    pub const fn label(self) -> &'static str {
        match self {
            Self::S1 => "1s",
            Self::S5 => "5s",
            Self::M1 => "1m",
        }
    }

    pub const fn bucket_ns(self) -> u64 {
        match self {
            Self::S1 => 1_000_000_000,
            Self::S5 => 5_000_000_000,
            Self::M1 => 60_000_000_000,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ChartMode {
    Candles,
    Footprint,
}

/// Fixed-point integer OHLCV trade candle with aggressor delta & rolling CVD.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Candle {
    pub bucket_start_ns: u64,
    pub open: i64,
    pub high: i64,
    pub low: i64,
    pub close: i64,
    pub volume: i64,
    pub buy_vol: i64,
    pub sell_vol: i64,
    pub cum_delta: i64,
    pub pv_sum: i128,
    pub trades: u32,
}

/// Toggleable chart indicator flags stored on `CandleAggregator`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct IndicatorFlags {
    pub vwap: bool,
    pub sma7: bool,
    pub ema14: bool,
    pub bb20: bool,
    pub ichimoku: bool,
    pub rsi14: bool,
    pub bubbles: bool,
    pub cvd: bool,
}

impl Default for IndicatorFlags {
    fn default() -> Self {
        Self {
            vwap: true,
            sma7: false,
            ema14: true,
            bb20: false,
            ichimoku: false,
            rsi14: true,
            bubbles: true,
            cvd: true,
        }
    }
}

/// Pure-integer rolling OHLCV candle aggregator fed by trade prints.
/// Retains up to `MAX_CANDLES` (`500`) buckets and `10_000` raw trades so switching between
/// `1s` / `5s` / `1m` rebuilds instantly, plus viewport pan/zoom state for TradingView-style
/// scrubbing without disturbing history while inspecting older candles.
pub struct CandleAggregator {
    pub timeframe: CandleTimeframe,
    pub chart_mode: ChartMode,
    pub footprint_bin_ticks: i64,
    pub candles: VecDeque<Candle>,
    pub visible_count: usize,
    pub pan_offset: usize,
    pub auto_follow: bool,
    pub vol_sqrt_scale: bool,
    pub fit_indicators: bool,
    pub indicators: IndicatorFlags,
    raw_trades: VecDeque<RawTradeSample>,
}

impl Default for CandleAggregator {
    fn default() -> Self {
        Self::new(CandleTimeframe::S1)
    }
}

impl CandleAggregator {
    pub fn new(timeframe: CandleTimeframe) -> Self {
        Self {
            timeframe,
            chart_mode: ChartMode::Candles,
            footprint_bin_ticks: 10,
            candles: VecDeque::with_capacity(MAX_CANDLES),
            visible_count: DEFAULT_VISIBLE_CANDLES,
            pan_offset: 0,
            auto_follow: true,
            vol_sqrt_scale: true,
            fit_indicators: false,
            indicators: IndicatorFlags::default(),
            raw_trades: VecDeque::with_capacity(MAX_RAW_TRADES),
        }
    }

    pub fn clear(&mut self) {
        self.candles.clear();
        self.raw_trades.clear();
        self.pan_offset = 0;
        self.auto_follow = true;
    }

    pub fn set_timeframe(&mut self, tf: CandleTimeframe) {
        if self.timeframe == tf {
            return;
        }
        self.timeframe = tf;
        self.candles.clear();
        self.pan_offset = 0;
        self.auto_follow = true;
        let bucket_ns = tf.bucket_ns();
        for t in &self.raw_trades {
            let _ = Self::apply_trade_to_vec(
                &mut self.candles,
                bucket_ns,
                t.ts_ns,
                t.price,
                t.qty,
                t.is_buy,
            );
        }
    }

    pub fn data_slots(&self) -> usize {
        if self.pan_offset == 0 {
            self.visible_count
                .saturating_sub(RIGHT_MARGIN_SLOTS)
                .max(1)
        } else {
            self.visible_count.max(1)
        }
    }

    pub fn max_pan_offset(&self) -> usize {
        self.candles.len().saturating_sub(self.visible_count)
    }

    pub fn clamp_pan(&mut self) {
        self.pan_offset = self.pan_offset.min(self.max_pan_offset());
        self.auto_follow = self.pan_offset == 0;
    }

    pub fn pan_older(&mut self, delta: usize) {
        self.pan_offset = self
            .pan_offset
            .saturating_add(delta)
            .min(self.max_pan_offset());
        self.auto_follow = self.pan_offset == 0;
    }

    pub fn pan_newer(&mut self, delta: usize) {
        self.pan_offset = self.pan_offset.saturating_sub(delta);
        self.auto_follow = self.pan_offset == 0;
    }

    pub fn jump_to_live(&mut self) {
        self.pan_offset = 0;
        self.auto_follow = true;
    }

    pub fn zoom_in(&mut self, step: usize) {
        self.visible_count = self
            .visible_count
            .saturating_sub(step)
            .max(MIN_VISIBLE_CANDLES);
        self.clamp_pan();
    }

    pub fn zoom_out(&mut self, step: usize) {
        self.visible_count = self
            .visible_count
            .saturating_add(step)
            .min(MAX_VISIBLE_CANDLES);
        self.clamp_pan();
    }

    /// Snapshot of candles currently visible inside the chart viewport.
    pub fn visible_candles(&self) -> Vec<Candle> {
        let len = self.candles.len();
        if len == 0 {
            return Vec::new();
        }
        let max_pan = self.max_pan_offset();
        let effective_pan = self.pan_offset.min(max_pan);
        let slots = if effective_pan == 0 {
            self.visible_count
                .saturating_sub(RIGHT_MARGIN_SLOTS)
                .max(1)
        } else {
            self.visible_count.max(1)
        };
        let end = len.saturating_sub(effective_pan);
        let start = end.saturating_sub(slots);
        self.candles.range(start..end).copied().collect()
    }

    /// Pure-integer cumulative VWAP (in ticks) across the currently visible candle slice.
    pub fn visible_vwap_ticks(&self) -> Vec<i64> {
        let slice = self.visible_candles();
        let mut out = Vec::with_capacity(slice.len());
        let mut cum_pv: i128 = 0;
        let mut cum_vol: i128 = 0;
        for c in slice {
            cum_pv = cum_pv.saturating_add(c.pv_sum);
            cum_vol = cum_vol.saturating_add(i128::from(c.volume));
            if cum_vol > 0 {
                out.push((cum_pv / cum_vol) as i64);
            } else {
                out.push(c.close);
            }
        }
        out
    }

    fn visible_window_bounds(&self) -> (usize, usize) {
        let len = self.candles.len();
        if len == 0 {
            return (0, 0);
        }
        let effective_pan = self.pan_offset.min(self.max_pan_offset());
        let slots = if effective_pan == 0 {
            self.visible_count
                .saturating_sub(RIGHT_MARGIN_SLOTS)
                .max(1)
        } else {
            self.visible_count.max(1)
        };
        let end = len.saturating_sub(effective_pan);
        let start = end.saturating_sub(slots);
        (start, end)
    }

    /// Pure-integer Simple Moving Average (`period`) aligned to `visible_candles()`.
    pub fn visible_sma_ticks(&self, period: usize) -> Vec<Option<i64>> {
        let (start, end) = self.visible_window_bounds();
        let mut out = Vec::with_capacity(end - start);
        let p = period.max(1);
        for i in start..end {
            if i + 1 < p {
                out.push(None);
                continue;
            }
            let sum: i128 = self
                .candles
                .range((i + 1 - p)..=i)
                .map(|c| i128::from(c.close))
                .sum();
            out.push(Some((sum / p as i128) as i64));
        }
        out
    }

    /// Pure-integer Exponential Moving Average (`period`) seeded on the first candle,
    /// aligned to `visible_candles()`.
    pub fn visible_ema_ticks(&self, period: usize) -> Vec<Option<i64>> {
        let (start, end) = self.visible_window_bounds();
        let mut out = Vec::with_capacity(end - start);
        if start == end {
            return out;
        }
        let denom = (period.max(1) + 1) as i128;
        let mut ema = i128::from(self.candles[0].close);
        for (i, c) in self.candles.iter().enumerate().take(end) {
            let close = i128::from(c.close);
            if i > 0 {
                ema += (2 * (close - ema)) / denom;
            }
            if i >= start {
                out.push(if i + 1 >= period {
                    Some(ema as i64)
                } else {
                    None
                });
            }
        }
        out
    }

    /// Pure-integer Bollinger Bands `(upper, lower)` for `(period, 2σ)` aligned to
    /// `visible_candles()`. Uses integer `isqrt` (zero `f64`).
    pub fn visible_bollinger_ticks(&self, period: usize) -> Vec<Option<(i64, i64)>> {
        let (start, end) = self.visible_window_bounds();
        let mut out = Vec::with_capacity(end - start);
        let p = period.max(1);
        for i in start..end {
            let w_len = (i + 1).min(p);
            let sum: i128 = self
                .candles
                .range((i + 1 - w_len)..=i)
                .map(|c| i128::from(c.close))
                .sum();
            let mean = sum / w_len as i128;
            let var_sum: u128 = self
                .candles
                .range((i + 1 - w_len)..=i)
                .map(|c| {
                    let d = i128::from(c.close) - mean;
                    (d * d) as u128
                })
                .sum();
            let std_dev = int_sqrt_u128(var_sum / w_len as u128) as i128;
            let upper = mean.saturating_add(2 * std_dev) as i64;
            let lower = mean.saturating_sub(2 * std_dev) as i64;
            out.push(Some((upper, lower)));
        }
        out
    }

    /// Pure-integer Ichimoku Cloud `(tenkan_9, kijun_26, span_a, span_b_52)` aligned to
    /// `visible_candles()`. Senkou Span A/B are displaced +26 bars forward (`src = i - 26`).
    pub fn visible_ichimoku_ticks(&self) -> Vec<IchimokuPoint> {
        let (start, end) = self.visible_window_bounds();
        let mut out = Vec::with_capacity(end - start);
        let midpoint_range = |lo: usize, hi: usize| -> i64 {
            let mut h = i64::MIN;
            let mut l = i64::MAX;
            for c in self.candles.range(lo..=hi) {
                h = h.max(c.high);
                l = l.min(c.low);
            }
            ((i128::from(h) + i128::from(l)) / 2) as i64
        };
        for i in start..end {
            let tenkan = (i + 1 >= 9).then(|| midpoint_range(i + 1 - 9, i));
            let kijun = (i + 1 >= 26).then(|| midpoint_range(i + 1 - 26, i));
            let (span_a, span_b) = if let Some(src) = i.checked_sub(26) {
                let t_src = (src + 1 >= 9).then(|| midpoint_range(src + 1 - 9, src));
                let k_src = (src + 1 >= 26).then(|| midpoint_range(src + 1 - 26, src));
                let sa = t_src
                    .zip(k_src)
                    .map(|(t, k)| ((i128::from(t) + i128::from(k)) / 2) as i64);
                let sb = (src + 1 >= 52).then(|| midpoint_range(src + 1 - 52, src));
                (sa, sb)
            } else {
                (None, None)
            };
            out.push(IchimokuPoint {
                tenkan,
                kijun,
                span_a,
                span_b,
            });
        }
        out
    }

    /// Projects up to `26.min(max_future)` Ichimoku cloud `(span_a, span_b)` pairs
    /// forward beyond the right edge of `visible_candles()`.
    pub fn future_ichimoku_cloud(&self, max_future: usize) -> Vec<(i64, i64)> {
        let (_start, end) = self.visible_window_bounds();
        let count = 26.min(max_future);
        if count == 0 || end < 26 {
            return Vec::new();
        }
        let midpoint_range = |lo: usize, hi: usize| -> i64 {
            let mut h = i64::MIN;
            let mut l = i64::MAX;
            for c in self.candles.range(lo..=hi) {
                h = h.max(c.high);
                l = l.min(c.low);
            }
            ((i128::from(h) + i128::from(l)) / 2) as i64
        };
        let mut out = Vec::with_capacity(count);
        for k in 0..count {
            let src = end.saturating_sub(26) + k;
            if src >= end {
                break;
            }
            let tenkan = midpoint_range(src.saturating_sub(8), src);
            let kijun = midpoint_range(src.saturating_sub(25), src);
            let span_a = ((i128::from(tenkan) + i128::from(kijun)) / 2) as i64;
            let span_b = midpoint_range(src.saturating_sub(51), src);
            out.push((span_a, span_b));
        }
        out
    }

    /// Pure-integer RSI (`0..=100`) using Wilder smoothing over closes, aligned to
    /// `visible_candles()`.
    pub fn visible_rsi(&self, period: usize) -> Vec<Option<i32>> {
        let (start, end) = self.visible_window_bounds();
        let mut out = Vec::with_capacity(end - start);
        if start == end || period == 0 {
            return out;
        }
        let p = period as i128;
        let mut avg_gain: i128 = 0;
        let mut avg_loss: i128 = 0;
        let mut gain_sum: i128 = 0;
        let mut loss_sum: i128 = 0;
        for i in 0..end {
            let rsi_val = if i == 0 {
                None
            } else {
                let diff = i128::from(self.candles[i].close) - i128::from(self.candles[i - 1].close);
                let gain = diff.max(0);
                let loss = (-diff).max(0);
                if i < period {
                    gain_sum += gain;
                    loss_sum += loss;
                    None
                } else if i == period {
                    gain_sum += gain;
                    loss_sum += loss;
                    avg_gain = gain_sum / p;
                    avg_loss = loss_sum / p;
                    Some(compute_rsi_int(avg_gain, avg_loss))
                } else {
                    avg_gain = (avg_gain * (p - 1) + gain) / p;
                    avg_loss = (avg_loss * (p - 1) + loss) / p;
                    Some(compute_rsi_int(avg_gain, avg_loss))
                }
            };
            if i >= start {
                out.push(rsi_val);
            }
        }
        out
    }

    pub fn visible_bubbles(&self) -> Vec<BubblePoint> {
        let slice = self.visible_candles();
        if slice.is_empty() {
            return Vec::new();
        }
        let buckets: Vec<u64> = slice.iter().map(|c| c.bucket_start_ns).collect();
        compute_visible_bubbles(
            &self.raw_trades,
            &buckets,
            self.timeframe.bucket_ns(),
            self.footprint_bin_ticks,
        )
    }

    /// `(bar_delta, cum_delta)` aligned to `visible_candles()`.
    pub fn visible_cvd(&self) -> Vec<(i64, i64)> {
        self.visible_candles()
            .iter()
            .map(|c| (c.buy_vol.saturating_sub(c.sell_vol), c.cum_delta))
            .collect()
    }

    /// Grouped-tick Footprint (Cluster) bars aligned to `visible_candles()`.
    pub fn visible_footprints(&self) -> Vec<FootprintBar> {
        let slice = self.visible_candles();
        let buckets: Vec<u64> = slice.iter().map(|c| c.bucket_start_ns).collect();
        compute_visible_footprints(
            &self.raw_trades,
            &buckets,
            self.timeframe.bucket_ns(),
            self.footprint_bin_ticks,
            3,
        )
    }

    pub fn on_trade(&mut self, ts_ns: u64, price_ticks: i64, qty_lots: i64, is_buy: bool) {
        if qty_lots <= 0 {
            return;
        }
        if self.raw_trades.len() >= MAX_RAW_TRADES {
            self.raw_trades.pop_front();
        }
        self.raw_trades.push_back(RawTradeSample {
            ts_ns,
            price: price_ticks,
            qty: qty_lots,
            is_buy,
        });
        let rolled = Self::apply_trade_to_vec(
            &mut self.candles,
            self.timeframe.bucket_ns(),
            ts_ns,
            price_ticks,
            qty_lots,
            is_buy,
        );
        // Keep the historical window pinned while the user inspects older candles.
        if rolled && !self.auto_follow {
            self.pan_offset = self
                .pan_offset
                .saturating_add(1)
                .min(self.max_pan_offset());
            self.auto_follow = self.pan_offset == 0;
        }
    }

    /// Returns `true` if a new candle bucket was appended.
    fn apply_trade_to_vec(
        candles: &mut VecDeque<Candle>,
        bucket_ns: u64,
        ts_ns: u64,
        price: i64,
        qty: i64,
        is_buy: bool,
    ) -> bool {
        let bucket = (ts_ns / bucket_ns) * bucket_ns;
        let pv = i128::from(price).saturating_mul(i128::from(qty));
        let signed_dq = if is_buy { qty } else { -qty };
        if let Some(last) = candles.back_mut() {
            if last.bucket_start_ns == bucket {
                last.high = last.high.max(price);
                last.low = last.low.min(price);
                last.close = price;
                last.volume = last.volume.saturating_add(qty);
                if is_buy {
                    last.buy_vol = last.buy_vol.saturating_add(qty);
                } else {
                    last.sell_vol = last.sell_vol.saturating_add(qty);
                }
                last.cum_delta = last.cum_delta.saturating_add(signed_dq);
                last.pv_sum = last.pv_sum.saturating_add(pv);
                last.trades = last.trades.saturating_add(1);
                return false;
            }
            if bucket < last.bucket_start_ns {
                return false;
            }
        }
        let prev_cum = candles.back().map(|c| c.cum_delta).unwrap_or(0);
        if candles.len() >= MAX_CANDLES {
            candles.pop_front();
        }
        candles.push_back(Candle {
            bucket_start_ns: bucket,
            open: price,
            high: price,
            low: price,
            close: price,
            volume: qty,
            buy_vol: if is_buy { qty } else { 0 },
            sell_vol: if is_buy { 0 } else { qty },
            cum_delta: prev_cum.saturating_add(signed_dq),
            pv_sum: pv,
            trades: 1,
        });
        true
    }
}

/// Pure-integer Ichimoku Cloud `(9, 26, 52)` sample in ticks.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct IchimokuPoint {
    pub tenkan: Option<i64>,
    pub kijun: Option<i64>,
    pub span_a: Option<i64>,
    pub span_b: Option<i64>,
}

/// Pure-integer percentage change in basis points (`(close - open) * 10_000 / open`).
pub fn candle_change_bps(c: &Candle) -> i64 {
    if c.open <= 0 {
        return 0;
    }
    ((i128::from(c.close) - i128::from(c.open)) * 10_000 / i128::from(c.open)) as i64
}

#[inline]
fn compute_rsi_int(avg_gain: i128, avg_loss: i128) -> i32 {
    if avg_loss == 0 {
        return if avg_gain == 0 { 50 } else { 100 };
    }
    if avg_gain == 0 {
        return 0;
    }
    let total = avg_gain + avg_loss;
    ((avg_gain * 100) / total).clamp(0, 100) as i32
}

/// Integer square root (`floor(sqrt(n))`) using Newton's method (zero `f64`).
#[inline]
fn int_sqrt_u128(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    let mut x = n;
    let mut y = x.div_ceil(2);
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x
}

/// Pure-integer timestamp formatter (`HH:MM:SS` UTC for unix timestamps, or `MM:SS` for
/// relative demo timestamps `< 24h`).
pub fn fmt_time_hms(ts_ns: u64) -> String {
    let total_secs = ts_ns / 1_000_000_000;
    if total_secs < 86_400 {
        let mm = (total_secs / 60) % 60;
        let ss = total_secs % 60;
        format!("{mm:02}:{ss:02}")
    } else {
        let day_secs = total_secs % 86_400;
        let hh = day_secs / 3_600;
        let mm = (day_secs % 3_600) / 60;
        let ss = day_secs % 60;
        format!("{hh:02}:{mm:02}:{ss:02}")
    }
}

