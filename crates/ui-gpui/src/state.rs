use lob_book::{BTreeBook, BookLevel, FlatBook, L2Book, L3Book, OrderId};
use lob_core::{EventKind, NormalizedEvent, Price, Qty, Side, SymbolId};
use lob_feed::{
    BinanceSyncFsm, BinanceUsdmAdapter, FsmAction, HyperliquidAdapter, InstrumentSpec,
    ParsedWsMessage, RawDepthDelta, RawDepthSnapshot, SyncState, VenueAdapter, apply_itch_event,
    apply_live_l3_event, parse_coinbase_full, parse_itch_message, scan_binance_frame,
};
use lob_oms::{
    ClOrdId, ExchangeFill, ExchangeOpenOrder, ExchangeSnapshot, ExecutionReconciler, KillSwitch,
    Oms, OrderRequest, ReconcileReport, RiskConfig,
};
use lob_replay::{
    ReplayConfig, ReplayEngine, ReplayResult, RkyvZstdReader, SimpleMakerStrategy,
};
use std::collections::VecDeque;
use std::io::Cursor;

pub const SAMPLE_CAPTURE_BYTES: &[u8] = include_bytes!("../assets/sample_capture.lobe");
pub const LADDER_DEPTH: usize = 15;
pub const MAX_SPARKLINE: usize = 60;
pub const MAX_CANDLES: usize = 500;
pub const MIN_VISIBLE_CANDLES: usize = 20;
pub const MAX_VISIBLE_CANDLES: usize = 150;
pub const DEFAULT_VISIBLE_CANDLES: usize = 60;
pub const RIGHT_MARGIN_SLOTS: usize = 4;
pub const MAX_RECENT_TRADES: usize = 24;
const MAX_RAW_TRADES: usize = 10_000;
const MAX_TAPE_LEN: usize = 24;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TradePrint {
    pub side: Side,
    pub price: i64,
    pub qty: i64,
    pub seq: u64,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct WasmBenchResult {
    pub ops: usize,
    pub btree_us: u64,
    pub flat_us: u64,
    pub risk_oms_us: u64,
    pub l3_us: u64,
    pub fast_scan_us: u64,
    pub itch_us: u64,
}

impl WasmBenchResult {
    pub fn btree_ns_per_op(&self) -> u64 {
        (self.btree_us.saturating_mul(1_000)) / (self.ops.max(1) as u64)
    }

    pub fn flat_ns_per_op(&self) -> u64 {
        (self.flat_us.saturating_mul(1_000)) / (self.ops.max(1) as u64)
    }

    pub fn risk_oms_ns_per_op(&self) -> u64 {
        (self.risk_oms_us.saturating_mul(1_000)) / (self.ops.max(1) as u64)
    }

    pub fn l3_ns_per_op(&self) -> u64 {
        (self.l3_us.saturating_mul(1_000)) / (self.ops.max(1) as u64)
    }

    pub fn fast_scan_ns_per_op(&self) -> u64 {
        (self.fast_scan_us.saturating_mul(1_000)) / (self.ops.max(1) as u64)
    }

    pub fn itch_ns_per_op(&self) -> u64 {
        (self.itch_us.saturating_mul(1_000)) / (self.ops.max(1) as u64)
    }
}

/// Runs a deterministic in-browser microbenchmark comparing `BTreeBook<5>`, `FlatBook<5>`,
/// and `RiskGate + Oms submit/ack/cancel` using integer `SplitMix64` deltas.
pub fn run_in_browser_bench(ops: usize, now_us: impl Fn() -> u64) -> WasmBenchResult {
    const MID: i64 = 100_000;
    let mut bids = Vec::with_capacity(200);
    let mut asks = Vec::with_capacity(200);
    for i in 1..=200i64 {
        bids.push((Price(MID - i), Qty(100 + i)));
        asks.push((Price(MID + i), Qty(100 + i)));
    }
    let mut bt = BTreeBook::<5>::new();
    let mut flat = FlatBook::<5>::with_window(32_768);
    bt.apply_snapshot(&bids, &asks, 1).unwrap();
    flat.apply_snapshot(&bids, &asks, 1).unwrap();

    let mut deltas = Vec::with_capacity(ops);
    let mut rng: u64 = 0x5555_6666_7777_8888;
    for _ in 0..ops {
        rng = rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        let r = z ^ (z >> 31);
        let side = if (r & 1) == 0 { Side::Bid } else { Side::Ask };
        let off = 1 + ((r >> 1) % 25) as i64;
        let px = match side {
            Side::Bid => Price(MID - off),
            Side::Ask => Price(MID + off),
        };
        let qty = if (r >> 16).is_multiple_of(3) {
            Qty::ZERO
        } else {
            Qty(1 + ((r >> 24) % 1_000) as i64)
        };
        deltas.push((side, px, qty));
    }

    let t0 = now_us();
    for &(s, p, q) in &deltas {
        std::hint::black_box(bt.apply_delta(s, p, q)).unwrap();
    }
    let btree_us = now_us().saturating_sub(t0);

    let t1 = now_us();
    for &(s, p, q) in &deltas {
        std::hint::black_box(flat.apply_delta(s, p, q)).unwrap();
    }
    let flat_us = now_us().saturating_sub(t1);

    let cfg = RiskConfig {
        max_order_qty: 100,
        max_position: 10_000,
        max_order_notional: i128::MAX / 4,
        max_position_notional: i128::MAX / 4,
        max_mid_deviation_bps: 500,
        rate_limit_per_sec: 1_000_000_000,
        rate_limit_burst: 1_000_000,
    };
    let mut oms = Oms::new(1024, cfg);
    let ks = KillSwitch::new();
    let t2 = now_us();
    for i in 1..=(ops as u64) {
        let req = OrderRequest {
            cl_ord_id: ClOrdId(i),
            symbol_id: SymbolId(1),
            side: Side::Bid,
            price: Price(MID - 1),
            qty: Qty(1),
        };
        std::hint::black_box(oms.submit_order(req, Some(MID * 2), &ks, i * 1_000)).unwrap();
        std::hint::black_box(oms.on_ack(req.cl_ord_id)).unwrap();
        std::hint::black_box(oms.on_cancel(req.cl_ord_id)).unwrap();
    }
    let risk_oms_us = now_us().saturating_sub(t2);

    // L3Book add + cancel pairs
    let mut l3 = L3Book::with_capacity_and_window(4_096, 32_768);
    for i in 1..=200i64 {
        l3.add_order(OrderId(i as u64), Side::Bid, Price(MID - i), Qty(100))
            .unwrap();
        l3.add_order(
            OrderId(1_000 + i as u64),
            Side::Ask,
            Price(MID + i),
            Qty(100),
        )
        .unwrap();
    }
    let t3 = now_us();
    for i in 0..(ops as u64) {
        let oid = OrderId(10_000 + i);
        let px = Price(MID - 1 - (i % 25) as i64);
        std::hint::black_box(l3.add_order(oid, Side::Bid, px, Qty(50))).unwrap();
        std::hint::black_box(l3.cancel_order(oid)).unwrap();
    }
    let l3_us = now_us().saturating_sub(t3);

    // Zero-alloc Binance byte-slice scanner
    let depth_frame = br#"{"stream":"btcusdt@depth@100ms","data":{"e":"depthUpdate","E":1700000000100,"T":1700000000099,"s":"BTCUSDT","U":100,"u":105,"pu":99,"b":[["95000.10","1.500"],["95000.00","2.000"]],"a":[["95000.20","0.000"],["95000.30","4.250"]]}}"#;
    let mut b_buf = [(Price(0), Qty::ZERO); 16];
    let mut a_buf = [(Price(0), Qty::ZERO); 16];
    let t4 = now_us();
    for i in 0..(ops as u64) {
        std::hint::black_box(scan_binance_frame(
            depth_frame,
            2,
            3,
            i,
            &mut b_buf,
            &mut a_buf,
        ))
        .unwrap();
    }
    let fast_scan_us = now_us().saturating_sub(t4);

    // Zero-copy ITCH 5.0 AddOrder 36B
    let mut itch_msg = [0u8; 36];
    itch_msg[0] = b'A';
    itch_msg[1..3].copy_from_slice(&7u16.to_be_bytes());
    itch_msg[11..19].copy_from_slice(&42u64.to_be_bytes());
    itch_msg[19] = b'B';
    itch_msg[20..24].copy_from_slice(&100u32.to_be_bytes());
    itch_msg[24..32].copy_from_slice(b"AAPL    ");
    itch_msg[32..36].copy_from_slice(&1_500_000u32.to_be_bytes());
    let t5 = now_us();
    for _ in 0..ops {
        std::hint::black_box(parse_itch_message(&itch_msg)).unwrap();
    }
    let itch_us = now_us().saturating_sub(t5);

    WasmBenchResult {
        ops,
        btree_us,
        flat_us,
        risk_oms_us,
        l3_us,
        fast_scan_us,
        itch_us,
    }
}

/// Rolling book-tick microstructure sample (pure integer, zero `f64`).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct SparkSample {
    pub mid_x2: i64,
    pub micro_ppm: i64,
    pub obi_ppm: i32,
}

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

/// Fixed-point integer OHLCV trade candle.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Candle {
    pub bucket_start_ns: u64,
    pub open: i64,
    pub high: i64,
    pub low: i64,
    pub close: i64,
    pub volume: i64,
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
        }
    }
}

/// Pure-integer rolling OHLCV candle aggregator fed by trade prints.
/// Retains up to `MAX_CANDLES` (`500`) buckets and `10_000` raw trades so switching between
/// `1s` / `5s` / `1m` rebuilds instantly, plus viewport pan/zoom state for TradingView-style
/// scrubbing without disturbing history while inspecting older candles.
pub struct CandleAggregator {
    pub timeframe: CandleTimeframe,
    pub candles: Vec<Candle>,
    pub visible_count: usize,
    pub pan_offset: usize,
    pub auto_follow: bool,
    pub indicators: IndicatorFlags,
    raw_trades: VecDeque<(u64, i64, i64)>,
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
            candles: Vec::with_capacity(MAX_CANDLES),
            visible_count: DEFAULT_VISIBLE_CANDLES,
            pan_offset: 0,
            auto_follow: true,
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
        for &(ts_ns, price, qty) in &self.raw_trades {
            let _ = Self::apply_trade_to_vec(&mut self.candles, bucket_ns, ts_ns, price, qty);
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

    /// Zero-allocation slice of candles currently visible inside the chart viewport.
    pub fn visible_candles(&self) -> &[Candle] {
        let len = self.candles.len();
        if len == 0 {
            return &[];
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
        &self.candles[start..end]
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
            let sum: i128 = self.candles[(i + 1 - p)..=i]
                .iter()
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
            if i + 1 < p {
                out.push(None);
                continue;
            }
            let win = &self.candles[(i + 1 - p)..=i];
            let sum: i128 = win.iter().map(|c| i128::from(c.close)).sum();
            let mean = sum / p as i128;
            let var_sum: u128 = win
                .iter()
                .map(|c| {
                    let d = i128::from(c.close) - mean;
                    (d * d) as u128
                })
                .sum();
            let std_dev = int_sqrt_u128(var_sum / p as u128) as i128;
            let upper = mean.saturating_add(2 * std_dev) as i64;
            let lower = mean.saturating_sub(2 * std_dev) as i64;
            out.push(Some((upper, lower)));
        }
        out
    }

    /// Pure-integer Ichimoku Cloud `(tenkan_9, kijun_26, span_a, span_b_52)` aligned to
    /// `visible_candles()`. Any field is `None` until enough history exists for its period.
    pub fn visible_ichimoku_ticks(&self) -> Vec<IchimokuPoint> {
        let (start, end) = self.visible_window_bounds();
        let mut out = Vec::with_capacity(end - start);
        let midpoint = |slice: &[Candle]| -> i64 {
            let mut hi = i64::MIN;
            let mut lo = i64::MAX;
            for c in slice {
                hi = hi.max(c.high);
                lo = lo.min(c.low);
            }
            ((i128::from(hi) + i128::from(lo)) / 2) as i64
        };
        for i in start..end {
            let tenkan = (i + 1 >= 9).then(|| midpoint(&self.candles[(i + 1 - 9)..=i]));
            let kijun = (i + 1 >= 26).then(|| midpoint(&self.candles[(i + 1 - 26)..=i]));
            let span_a = tenkan
                .zip(kijun)
                .map(|(t, k)| ((i128::from(t) + i128::from(k)) / 2) as i64);
            let span_b = (i + 1 >= 52).then(|| midpoint(&self.candles[(i + 1 - 52)..=i]));
            out.push(IchimokuPoint {
                tenkan,
                kijun,
                span_a,
                span_b,
            });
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

    pub fn on_trade(&mut self, ts_ns: u64, price_ticks: i64, qty_lots: i64) {
        if qty_lots <= 0 {
            return;
        }
        if self.raw_trades.len() >= MAX_RAW_TRADES {
            self.raw_trades.pop_front();
        }
        self.raw_trades.push_back((ts_ns, price_ticks, qty_lots));
        let rolled = Self::apply_trade_to_vec(
            &mut self.candles,
            self.timeframe.bucket_ns(),
            ts_ns,
            price_ticks,
            qty_lots,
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
        candles: &mut Vec<Candle>,
        bucket_ns: u64,
        ts_ns: u64,
        price: i64,
        qty: i64,
    ) -> bool {
        let bucket = (ts_ns / bucket_ns) * bucket_ns;
        let pv = i128::from(price).saturating_mul(i128::from(qty));
        if let Some(last) = candles.last_mut() {
            if last.bucket_start_ns == bucket {
                last.high = last.high.max(price);
                last.low = last.low.min(price);
                last.close = price;
                last.volume = last.volume.saturating_add(qty);
                last.pv_sum = last.pv_sum.saturating_add(pv);
                last.trades = last.trades.saturating_add(1);
                return false;
            }
            if bucket < last.bucket_start_ns {
                return false;
            }
        }
        if candles.len() >= MAX_CANDLES {
            candles.remove(0);
        }
        candles.push(Candle {
            bucket_start_ns: bucket,
            open: price,
            high: price,
            low: price,
            close: price,
            volume: qty,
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

/// `(price_ticks, cumulative_qty)` curve pairs.
pub type DepthCurve = Vec<(i64, i64)>;

/// Computes integer cumulative liquidity curves `(cum_bids, cum_asks)` from best-to-worst
/// ladder slices. Each entry is `(price_ticks, cumulative_qty)`.
pub fn cumulative_depth(asks: &[BookLevel], bids: &[BookLevel]) -> (DepthCurve, DepthCurve) {
    let mut cum_b = 0i64;
    let mut bid_curve = Vec::with_capacity(bids.len());
    for lvl in bids {
        cum_b = cum_b.saturating_add(lvl.qty.0);
        bid_curve.push((lvl.price.0, cum_b));
    }
    let mut cum_a = 0i64;
    let mut ask_curve = Vec::with_capacity(asks.len());
    for lvl in asks {
        cum_a = cum_a.saturating_add(lvl.qty.0);
        ask_curve.push((lvl.price.0, cum_a));
    }
    (bid_curve, ask_curve)
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ActiveTab {
    LiveL2,
    Replay,
    L3Reconcile,
    Benchmarks,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum VenueChoice {
    BinanceUsdm,
    Hyperliquid,
    OfflineDemo,
}

impl VenueChoice {
    pub const fn label(self) -> &'static str {
        match self {
            Self::BinanceUsdm => "Binance USD-M BTCUSDT",
            Self::Hyperliquid => "Hyperliquid BTC",
            Self::OfflineDemo => "Demo Stream",
        }
    }

    pub const fn price_decimals(self) -> u8 {
        match self {
            Self::BinanceUsdm | Self::OfflineDemo => 2,
            Self::Hyperliquid => 1,
        }
    }

    pub const fn qty_decimals(self) -> u8 {
        match self {
            Self::BinanceUsdm | Self::OfflineDemo => 3,
            Self::Hyperliquid => 5,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum TapeKind {
    Info,
    Order,
    Fill,
    RiskReject,
    Resync,
}

#[derive(Clone, Debug)]
pub struct TapeEntry {
    pub kind: TapeKind,
    pub text: String,
}

/// Pure-Rust live L2 + Binance/Hyperliquid sync + paper OMS/Risk controller.
pub struct LiveState {
    pub venue: VenueChoice,
    pub book: FlatBook<5>,
    pub fsm: BinanceSyncFsm,
    pub binance: BinanceUsdmAdapter,
    pub hyperliquid: HyperliquidAdapter,
    pub oms: Oms,
    pub kill_switch: KillSwitch,
    pub order_qty_lots: i64,
    pub price_offset_ticks: i64,
    pub resync_count: u64,
    pub ws_frames: u64,
    pub trades_seen: u64,
    pub last_error: Option<String>,
    pub tape: VecDeque<TapeEntry>,
    pub recent_trades: VecDeque<TradePrint>,
    pub sparkline: VecDeque<SparkSample>,
    pub candles: CandleAggregator,
    next_cl_ord_id: u64,
    pending_bids: Vec<(Price, Qty)>,
    pending_asks: Vec<(Price, Qty)>,
    demo_seq: u64,
    demo_rng: u64,
    demo_mid: i64,
    demo_ts_ns: u64,
}

impl LiveState {
    pub fn new(venue: VenueChoice) -> Self {
        let binance = BinanceUsdmAdapter::new(InstrumentSpec::new(SymbolId(1), "BTCUSDT", 2, 3));
        let hyperliquid = HyperliquidAdapter::new(InstrumentSpec::new(SymbolId(2), "BTC", 1, 5));
        let risk_cfg = RiskConfig {
            max_order_qty: 5_000,
            max_position: 10_000,
            max_order_notional: i128::MAX / 4,
            max_position_notional: i128::MAX / 4,
            max_mid_deviation_bps: 100, // 1%
            rate_limit_per_sec: 10,
            rate_limit_burst: 5,
        };
        let mut s = Self {
            venue,
            book: FlatBook::<5>::with_window(32_768),
            fsm: BinanceSyncFsm::new(SymbolId(1)),
            binance,
            hyperliquid,
            oms: Oms::new(256, risk_cfg),
            kill_switch: KillSwitch::new(),
            order_qty_lots: 500,
            price_offset_ticks: 0,
            resync_count: 0,
            ws_frames: 0,
            trades_seen: 0,
            last_error: None,
            tape: VecDeque::with_capacity(MAX_TAPE_LEN),
            recent_trades: VecDeque::with_capacity(MAX_RECENT_TRADES),
            sparkline: VecDeque::with_capacity(MAX_SPARKLINE),
            candles: CandleAggregator::new(CandleTimeframe::S1),
            next_cl_ord_id: 1,
            pending_bids: Vec::with_capacity(1024),
            pending_asks: Vec::with_capacity(1024),
            demo_seq: 100,
            demo_rng: 0x1234_5678_9ABC_DEF0,
            demo_mid: 9_500_000,
            demo_ts_ns: 1_000_000_000,
        };
        if venue == VenueChoice::OfflineDemo {
            s.seed_offline_demo();
        }
        s
    }

    pub fn push_tape(&mut self, kind: TapeKind, text: impl Into<String>) {
        if self.tape.len() >= MAX_TAPE_LEN {
            self.tape.pop_back();
        }
        self.tape.push_front(TapeEntry {
            kind,
            text: text.into(),
        });
    }

    pub fn switch_venue(&mut self, venue: VenueChoice) {
        self.venue = venue;
        self.book.clear();
        self.pending_bids.clear();
        self.pending_asks.clear();
        self.fsm = BinanceSyncFsm::new(SymbolId(1));
        self.ws_frames = 0;
        self.trades_seen = 0;
        self.resync_count = 0;
        self.last_error = None;
        self.sparkline.clear();
        self.candles.clear();
        self.recent_trades.clear();
        self.push_tape(TapeKind::Info, format!("switched to {}", venue.label()));
        if venue == VenueChoice::OfflineDemo {
            self.seed_offline_demo();
        }
    }

    pub fn sync_badge(&self) -> (String, bool) {
        match self.venue {
            VenueChoice::Hyperliquid => {
                let u = self.book.last_update_id();
                if u > 0 {
                    (format!("Snapshot Live (t={u})"), true)
                } else {
                    ("Connecting l2Book...".to_owned(), false)
                }
            }
            VenueChoice::BinanceUsdm | VenueChoice::OfflineDemo => match self.fsm.state() {
                SyncState::Buffering => (
                    format!("Buffering ({})", self.fsm.buffered_len()),
                    false,
                ),
                SyncState::AwaitFirstAligned { last_update_id } => {
                    (format!("AwaitFirstAligned (id={last_update_id})"), false)
                }
                SyncState::Synced { prev_u } => (format!("Synced (u={prev_u})"), true),
            },
        }
    }

    pub fn seed_offline_demo(&mut self) {
        self.pending_bids.clear();
        self.pending_asks.clear();
        self.demo_mid = 9_500_000;
        self.demo_seq = self.demo_seq.saturating_add(10);
        let snap_id = self.demo_seq;
        let mut bids = Vec::with_capacity(LADDER_DEPTH);
        let mut asks = Vec::with_capacity(LADDER_DEPTH);
        for i in 1..=(LADDER_DEPTH as i64) {
            bids.push((Price(self.demo_mid - i * 10), Qty(1_200 + i * 180)));
            asks.push((Price(self.demo_mid + i * 10), Qty(1_150 + i * 165)));
        }
        let mut out = Vec::new();
        let snap = RawDepthSnapshot {
            ts_recv_ns: 1,
            last_update_id: snap_id,
            bids,
            asks,
        };
        let _ = self.fsm.on_snapshot(snap, &mut out);
        self.apply_events(&out);

        // First aligned delta transitions FSM from AwaitFirstAligned -> Synced.
        out.clear();
        let d = RawDepthDelta {
            ts_exchange_ns: 2,
            ts_recv_ns: 2,
            first_u: snap_id,
            final_u: snap_id + 1,
            prev_u: snap_id - 1,
            bids: vec![(Price(self.demo_mid - 10), Qty(1_550))],
            asks: vec![(Price(self.demo_mid + 10), Qty(1_320))],
        };
        self.demo_seq = snap_id + 1;
        let _ = self.fsm.on_delta(d, &mut out);
        self.apply_events(&out);
        self.push_tape(
            TapeKind::Info,
            format!("demo synced via BinanceSyncFsm (u={})", self.demo_seq),
        );
    }

    fn record_spark_sample(&mut self) {
        if let (Some(mid_x2), Some(micro_ppm)) =
            (self.book.mid_price_x2(), self.book.microprice_scaled())
        {
            if self.sparkline.len() >= MAX_SPARKLINE {
                self.sparkline.pop_front();
            }
            self.sparkline.push_back(SparkSample {
                mid_x2,
                micro_ppm,
                obi_ppm: self.book.top_k_obi_ppm(),
            });
        }
    }

    pub fn tick_offline_demo(&mut self) {
        if self.venue != VenueChoice::OfflineDemo {
            return;
        }
        self.ws_frames += 1;
        self.demo_ts_ns = self.demo_ts_ns.saturating_add(250_000_000); // 250ms simulated step
        self.demo_rng = self.demo_rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.demo_rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        let r = z ^ (z >> 31);

        let prev_u = self.demo_seq;
        let final_u = prev_u + 1;
        self.demo_seq = final_u;

        // Gentle deterministic random-walk drift so candles & sparkline show live action.
        let mut out = Vec::new();
        let shift_mid = (r % 9) == 0;
        let step_dir: i64 = if ((r >> 4) & 1) == 0 { 10 } else { -10 };
        let new_mid = (self.demo_mid + step_dir).clamp(9_498_000, 9_502_000);
        let (bids, asks) = if shift_mid && new_mid != self.demo_mid {
            let old_mid = self.demo_mid;
            self.demo_mid = new_mid;
            let mut b = Vec::with_capacity(LADDER_DEPTH + 1);
            let mut a = Vec::with_capacity(LADDER_DEPTH + 1);
            // Clear crossed old level first, then rebuild shifted top ladder cleanly.
            if new_mid > old_mid {
                a.push((Price(old_mid + 10), Qty::ZERO));
            } else {
                b.push((Price(old_mid - 10), Qty::ZERO));
            }
            for i in 1..=(LADDER_DEPTH as i64) {
                b.push((Price(self.demo_mid - i * 10), Qty(600 + ((r >> (i % 16)) % 2_600) as i64)));
                a.push((Price(self.demo_mid + i * 10), Qty(600 + ((r >> ((i + 5) % 16)) % 2_600) as i64)));
            }
            if new_mid > old_mid {
                b.push((Price(self.demo_mid - (LADDER_DEPTH as i64 + 1) * 10), Qty::ZERO));
            } else {
                a.push((Price(self.demo_mid + (LADDER_DEPTH as i64 + 1) * 10), Qty::ZERO));
            }
            (b, a)
        } else {
            let lvl_idx = 1 + (r % 15) as i64;
            let bid_px = Price(self.demo_mid - lvl_idx * 10);
            let ask_px = Price(self.demo_mid + lvl_idx * 10);
            let bid_qty = Qty(400 + ((r >> 8) % 3_200) as i64);
            let ask_qty = Qty(400 + ((r >> 20) % 3_200) as i64);
            (vec![(bid_px, bid_qty)], vec![(ask_px, ask_qty)])
        };

        let d = RawDepthDelta {
            ts_exchange_ns: self.demo_ts_ns,
            ts_recv_ns: self.demo_ts_ns,
            first_u: final_u,
            final_u,
            prev_u,
            bids,
            asks,
        };
        if self.fsm.on_delta(d, &mut out) == FsmAction::NeedResync {
            self.resync_count += 1;
            self.apply_events(&out);
            self.seed_offline_demo();
            return;
        }
        self.apply_events(&out);
        if (r & 1) == 0 {
            let is_buy = ((r >> 3) & 1) == 0;
            let trade_px = if is_buy {
                self.demo_mid + 10
            } else {
                self.demo_mid - 10
            };
            let trade_qty = 100 + ((r >> 40) % 900) as i64;
            self.record_trade(
                if is_buy { Side::Bid } else { Side::Ask },
                trade_px,
                trade_qty,
                self.demo_ts_ns,
                final_u,
            );
        }
    }

    pub fn inject_demo_gap(&mut self) {
        if self.venue != VenueChoice::OfflineDemo {
            self.switch_venue(VenueChoice::OfflineDemo);
        }
        let mut out = Vec::new();
        let bad = RawDepthDelta {
            ts_exchange_ns: 9,
            ts_recv_ns: 9,
            first_u: self.demo_seq + 50,
            final_u: self.demo_seq + 55,
            prev_u: self.demo_seq + 49, // intentional pu != prev_u gap
            bids: vec![(Price(self.demo_mid - 10), Qty(1))],
            asks: Vec::new(),
        };
        let action = self.fsm.on_delta(bad, &mut out);
        assert_eq!(action, FsmAction::NeedResync);
        self.apply_events(&out);
        self.resync_count += 1;
        self.push_tape(
            TapeKind::Resync,
            format!("pu gap injected -> BookReset + resync #{}", self.resync_count),
        );
        self.seed_offline_demo();
    }

    /// Processes a Binance WS JSON frame. Returns `true` if caller should fetch a REST snapshot.
    pub fn on_binance_ws_text(&mut self, raw: &str, ts_recv_ns: u64) -> bool {
        self.ws_frames += 1;
        let parsed = match self.binance.parse_ws_frame(raw, ts_recv_ns) {
            Ok(p) => p,
            Err(e) => {
                self.last_error = Some(e.to_string());
                return false;
            }
        };
        let mut need_resync = false;
        let mut out = Vec::new();
        for msg in parsed {
            match msg {
                ParsedWsMessage::DepthDelta(d) => {
                    if self.fsm.on_delta(d, &mut out) == FsmAction::NeedResync {
                        self.resync_count += 1;
                        need_resync = true;
                        self.push_tape(
                            TapeKind::Resync,
                            format!("Binance gap -> resync #{}", self.resync_count),
                        );
                    }
                }
                ParsedWsMessage::Trade(t) => {
                    self.fsm.on_trade(&t, &mut out);
                }
                ParsedWsMessage::DepthSnapshot(s) => {
                    if self.fsm.on_snapshot(s, &mut out) == FsmAction::NeedResync {
                        self.resync_count += 1;
                        need_resync = true;
                    }
                }
                ParsedWsMessage::Ignored => {}
            }
        }
        self.apply_events(&out);
        need_resync
    }

    /// Processes a Binance REST snapshot JSON body. Returns `true` if caller should re-fetch.
    pub fn on_binance_rest_snapshot(&mut self, raw: &str, ts_recv_ns: u64) -> bool {
        let snap = match self.binance.parse_rest_snapshot(raw, ts_recv_ns) {
            Ok(s) => s,
            Err(e) => {
                self.last_error = Some(e.to_string());
                return false;
            }
        };
        let mut out = Vec::new();
        let action = self.fsm.on_snapshot(snap, &mut out);
        self.apply_events(&out);
        if action == FsmAction::NeedResync {
            self.resync_count += 1;
            self.push_tape(TapeKind::Resync, "stale REST snapshot -> refetch");
            true
        } else {
            self.last_error = None;
            self.push_tape(TapeKind::Info, "Binance REST snapshot applied");
            false
        }
    }

    pub fn on_hyperliquid_ws_text(&mut self, raw: &str, ts_recv_ns: u64) {
        self.ws_frames += 1;
        let parsed = match self.hyperliquid.parse_ws_frame(raw, ts_recv_ns) {
            Ok(p) => p,
            Err(e) => {
                self.last_error = Some(e.to_string());
                return;
            }
        };
        let mut out = Vec::new();
        for msg in parsed {
            match msg {
                ParsedWsMessage::DepthSnapshot(s) => {
                    lob_feed::emit_snapshot_events(
                        &s,
                        SymbolId(2),
                        lob_core::Venue::Hyperliquid,
                        &mut out,
                    );
                }
                ParsedWsMessage::Trade(t) => {
                    let ts = if t.ts_exchange_ns > 0 {
                        t.ts_exchange_ns
                    } else {
                        t.ts_recv_ns
                    };
                    let side = if t.is_buyer_maker {
                        Side::Ask
                    } else {
                        Side::Bid
                    };
                    self.record_trade(side, t.price.0, t.qty.0, ts, t.trade_id);
                }
                _ => {}
            }
        }
        self.apply_events(&out);
    }

    fn record_trade(&mut self, side: Side, price: i64, qty: i64, ts_ns: u64, seq: u64) {
        self.trades_seen += 1;
        self.candles.on_trade(ts_ns, price, qty);
        if self.recent_trades.len() >= MAX_RECENT_TRADES {
            self.recent_trades.pop_back();
        }
        self.recent_trades.push_front(TradePrint {
            side,
            price,
            qty,
            seq,
        });
    }

    fn apply_events(&mut self, events: &[NormalizedEvent]) {
        for ev in events {
            match ev.kind {
                EventKind::BookReset => {
                    self.pending_bids.clear();
                    self.pending_asks.clear();
                    self.book.clear();
                }
                EventKind::SnapshotLevel => match ev.side {
                    Side::Bid => self.pending_bids.push((ev.price, ev.qty)),
                    Side::Ask => self.pending_asks.push((ev.price, ev.qty)),
                },
                EventKind::SnapshotEnd => {
                    if self
                        .book
                        .apply_snapshot(&self.pending_bids, &self.pending_asks, ev.seq)
                        .is_err()
                    {
                        self.book.clear();
                        self.resync_count += 1;
                    } else {
                        self.record_spark_sample();
                    }
                    self.pending_bids.clear();
                    self.pending_asks.clear();
                }
                EventKind::BookDelta => {
                    match ev.side {
                        Side::Bid => self.pending_bids.push((ev.price, ev.qty)),
                        Side::Ask => self.pending_asks.push((ev.price, ev.qty)),
                    }
                    if ev.is_last_in_batch() {
                        if self
                            .book
                            .apply_batch(&self.pending_bids, &self.pending_asks)
                            .is_ok()
                        {
                            self.book.set_last_update_id(ev.seq);
                            self.record_spark_sample();
                        } else {
                            self.book.clear();
                            self.resync_count += 1;
                        }
                        self.pending_bids.clear();
                        self.pending_asks.clear();
                    }
                }
                EventKind::Trade => {
                    let ts = if ev.ts_exchange_ns > 0 {
                        ev.ts_exchange_ns
                    } else {
                        ev.ts_recv_ns
                    };
                    self.record_trade(ev.side, ev.price.0, ev.qty.0, ts, ev.seq);
                }
                EventKind::Heartbeat => {}
            }
        }
    }

    fn alloc_ord_id(&mut self) -> ClOrdId {
        let id = ClOrdId(self.next_cl_ord_id);
        self.next_cl_ord_id += 1;
        id
    }

    fn submit_raw(&mut self, side: Side, price: Price, qty: Qty, now_ns: u64, label: &str) {
        let id = self.alloc_ord_id();
        let req = OrderRequest {
            cl_ord_id: id,
            symbol_id: SymbolId(1),
            side,
            price,
            qty,
        };
        let mid_x2 = self.book.mid_price_x2();
        match self.oms.submit_order(req, mid_x2, &self.kill_switch, now_ns) {
            Ok(()) => {
                let _ = self.oms.on_ack(id);
                self.push_tape(
                    TapeKind::Order,
                    format!(
                        "ACK #{} {label} {side:?} {} @ {}",
                        id.0,
                        fmt_fixed(qty.0, self.venue.qty_decimals()),
                        fmt_fixed(price.0, self.venue.price_decimals()),
                    ),
                );
            }
            Err(e) => {
                self.push_tape(TapeKind::RiskReject, format!("REJECT #{}: {e}", id.0));
            }
        }
    }

    pub fn submit_paper_order(&mut self, side: Side, now_ns: u64) {
        let price = match side {
            Side::Bid => self
                .book
                .best_bid()
                .map(|l| Price(l.price.0 + self.price_offset_ticks * 10))
                .unwrap_or(Price(9_499_990)),
            Side::Ask => self
                .book
                .best_ask()
                .map(|l| Price(l.price.0 + self.price_offset_ticks * 10))
                .unwrap_or(Price(9_500_010)),
        };
        self.submit_raw(side, price, Qty(self.order_qty_lots), now_ns, "NEW");
    }

    pub fn cancel_all_active(&mut self) {
        let ids: Vec<ClOrdId> = self.oms.iter_active().map(|o| o.cl_ord_id).collect();
        let n = ids.len();
        for id in ids {
            let _ = self.oms.on_cancel(id);
        }
        self.push_tape(TapeKind::Info, format!("canceled {n} active orders"));
    }

    pub fn toggle_kill_switch(&mut self) {
        if self.kill_switch.is_tripped() {
            self.kill_switch.reset();
            self.push_tape(TapeKind::Info, "KillSwitch RESET -> ARMED");
        } else {
            self.kill_switch.trip();
            self.push_tape(TapeKind::RiskReject, "KillSwitch TRIPPED -> HALTED");
        }
    }

    pub fn stress_fat_finger(&mut self, now_ns: u64) {
        let mid = self
            .book
            .mid_price_x2()
            .map(|m| m / 2)
            .unwrap_or(9_500_000);
        // +5% deviates well beyond the 100 bps (1%) collar.
        let bad_px = Price(mid + mid / 20);
        self.submit_raw(Side::Bid, bad_px, Qty(100), now_ns, "STRESS-FF");
    }

    pub fn stress_self_trade(&mut self, now_ns: u64) {
        let bid_px = self
            .book
            .best_bid()
            .map(|l| l.price)
            .unwrap_or(Price(9_500_000));
        // Ensure a resting own bid exists first, then cross it with an own ask.
        if self.oms.best_own_bid().is_none() {
            self.submit_raw(Side::Bid, bid_px, Qty(100), now_ns, "STP-SEED");
        }
        let cross_px = self.oms.best_own_bid().unwrap_or(bid_px);
        self.submit_raw(Side::Ask, cross_px, Qty(100), now_ns + 1_000, "STRESS-STP");
    }

    pub fn stress_max_position(&mut self, now_ns: u64) {
        let bid_px = self
            .book
            .best_bid()
            .map(|l| l.price)
            .unwrap_or(Price(9_500_000));
        let limit = self.oms.risk_config().max_position;
        let max_ord = self.oms.risk_config().max_order_qty;
        // Fire max-sized orders until projected position breaches max_position.
        for i in 0..4u64 {
            let need = (limit - self.oms.open_bid_qty() - self.oms.net_position()).max(1);
            let qty = need.min(max_ord).max(1);
            let sz = if i == 3 { max_ord } else { qty };
            self.submit_raw(Side::Bid, bid_px, Qty(sz), now_ns + i * 250_000_000, "STRESS-POS");
        }
    }

    pub fn stress_rate_limit(&mut self, now_ns: u64) {
        let bid_px = self
            .book
            .best_bid()
            .map(|l| l.price)
            .unwrap_or(Price(9_500_000));
        // Burst is 5; submit 7 orders at the exact same nanosecond timestamp.
        for _ in 0..7 {
            self.submit_raw(Side::Bid, bid_px, Qty(10), now_ns, "STRESS-RL");
        }
    }
}

/// Replay verification result holding full SHA-256 digests and match status.
#[derive(Clone, Debug)]
pub struct ReplayVerification {
    pub result: ReplayResult,
    pub bit_exact_match: bool,
    pub fills_hash_hex: String,
    pub book_hash_hex: String,
    pub fills_hash_2_hex: String,
    pub book_hash_2_hex: String,
}

/// Pure-Rust deterministic replay controller backed by embedded or dropped `.lobe` captures.
pub struct ReplayState {
    pub capture_name: String,
    pub events: Vec<NormalizedEvent>,
    pub md_latency_us: u64,
    pub ord_latency_us: u64,
    pub obi_threshold_ppm: i32,
    pub last_run: Option<ReplayVerification>,
    pub error: Option<String>,
}

impl Default for ReplayState {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplayState {
    pub fn new() -> Self {
        let mut s = Self {
            capture_name: "Embedded 5k BTCUSDT (.lobe)".to_owned(),
            events: Vec::new(),
            md_latency_us: 500,
            ord_latency_us: 200,
            obi_threshold_ppm: 50_000,
            last_run: None,
            error: None,
        };
        s.load_lobe_bytes("Embedded 5k BTCUSDT (.lobe)", SAMPLE_CAPTURE_BYTES);
        s.run_and_verify();
        s
    }

    pub fn load_lobe_bytes(&mut self, name: &str, bytes: &[u8]) {
        match RkyvZstdReader::new(Cursor::new(bytes)) {
            Ok(reader) => match reader.collect::<Result<Vec<_>, _>>() {
                Ok(events) => {
                    self.capture_name = format!("{name} ({} events)", events.len());
                    self.events = events;
                    self.error = None;
                    self.last_run = None;
                }
                Err(e) => {
                    self.error = Some(format!("decode error: {e}"));
                }
            },
            Err(e) => {
                self.error = Some(format!("invalid .lobe file: {e}"));
            }
        }
    }

    fn execute_once(&self) -> ReplayResult {
        let mut book = FlatBook::<5>::with_window(32_768);
        let risk_cfg = RiskConfig {
            max_order_qty: 10_000,
            max_position: 50_000,
            max_order_notional: i128::MAX / 4,
            max_position_notional: i128::MAX / 4,
            max_mid_deviation_bps: 500,
            rate_limit_per_sec: 1_000_000,
            rate_limit_burst: 10_000,
        };
        let mut oms = Oms::new(1024, risk_cfg);
        let ks = KillSwitch::new();
        let mut strat = SimpleMakerStrategy::new(SymbolId(1), Qty(500), self.obi_threshold_ppm);
        let cfg = ReplayConfig {
            md_latency_ns: self.md_latency_us.saturating_mul(1_000),
            order_latency_ns: self.ord_latency_us.saturating_mul(1_000),
        };
        ReplayEngine::run(&self.events, &mut book, &mut oms, &ks, &mut strat, cfg)
    }

    pub fn run_and_verify(&mut self) {
        if self.events.is_empty() {
            self.error = Some("no replay events loaded".to_owned());
            return;
        }
        let r1 = self.execute_once();
        let r2 = self.execute_once();
        let bit_exact_match =
            r1.fills_hash == r2.fills_hash && r1.book_hash == r2.book_hash && r1.fills == r2.fills;
        let fills_hash_hex = hex_sha256(&r1.fills_hash);
        let book_hash_hex = hex_sha256(&r1.book_hash);
        let fills_hash_2_hex = hex_sha256(&r2.fills_hash);
        let book_hash_2_hex = hex_sha256(&r2.book_hash);
        self.last_run = Some(ReplayVerification {
            result: r1,
            bit_exact_match,
            fills_hash_hex,
            book_hash_hex,
            fills_hash_2_hex,
            book_hash_2_hex,
        });
        self.error = None;
    }
}

pub const L3_BID_PRICES: [i64; 3] = [99_999, 99_998, 99_997];
pub const L3_ASK_PRICES: [i64; 3] = [100_003, 100_002, 100_001];

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum L3Mode {
    Sandbox,
    LiveCoinbase,
}

/// Interactive `L3Book` + ITCH 5.0 wire lab + live Coinbase `full` L3 stream state (zero `f64`).
pub struct L3LabState {
    pub mode: L3Mode,
    pub book: L3Book,
    pub live_book: L3Book,
    pub live_frames: u64,
    pub live_applied: u64,
    pub live_last_err: Option<String>,
    pub selected_id: Option<OrderId>,
    pub next_id: u64,
    pub last_itch_hex: String,
    pub last_itch_decoded: String,
    pub last_status: String,
}

impl Default for L3LabState {
    fn default() -> Self {
        Self::new()
    }
}

impl L3LabState {
    pub fn new() -> Self {
        let mut s = Self {
            mode: L3Mode::Sandbox,
            book: L3Book::with_capacity_and_window(256, 4096),
            live_book: L3Book::with_capacity_and_window(16_384, 32_768),
            live_frames: 0,
            live_applied: 0,
            live_last_err: None,
            selected_id: None,
            next_id: 1,
            last_itch_hex: "-".to_owned(),
            last_itch_decoded: "-".to_owned(),
            last_status: "seeded".to_owned(),
        };
        s.seed();
        s
    }

    pub fn switch_mode(&mut self, mode: L3Mode) {
        self.mode = mode;
        if mode == L3Mode::LiveCoinbase {
            self.live_book.clear();
            self.live_frames = 0;
            self.live_applied = 0;
            self.live_last_err = None;
            self.last_status = "connecting CB BTC-USD...".to_owned();
        } else {
            self.last_status = "sandbox".to_owned();
        }
    }

    pub fn on_coinbase_ws_text(&mut self, raw: &str) {
        self.live_frames = self.live_frames.saturating_add(1);
        match parse_coinbase_full(raw, 2, 8) {
            Ok(Some(ev)) => {
                if apply_live_l3_event(&mut self.live_book, ev) {
                    self.live_applied = self.live_applied.saturating_add(1);
                }
            }
            Ok(None) => {}
            Err(e) => {
                self.live_last_err = Some(e.to_string());
            }
        }
    }

    pub fn reset(&mut self) {
        self.book.clear();
        self.next_id = 1;
        self.selected_id = None;
        self.last_itch_hex = "-".to_owned();
        self.last_itch_decoded = "-".to_owned();
        self.seed();
        self.last_status = "reset".to_owned();
    }

    fn seed(&mut self) {
        for &px in &[99_999, 99_998, 99_997] {
            for q in [15i64, 25, 40] {
                let id = OrderId(self.next_id);
                self.next_id += 1;
                let _ = self.book.add_order(id, Side::Bid, Price(px), Qty(q));
            }
        }
        for &px in &[100_001, 100_002, 100_003] {
            for q in [20i64, 30, 50] {
                let id = OrderId(self.next_id);
                self.next_id += 1;
                let _ = self.book.add_order(id, Side::Ask, Price(px), Qty(q));
            }
        }
        self.selected_id = Some(OrderId(2));
    }

    pub fn add_order(&mut self, side: Side) {
        let px = match side {
            Side::Bid => Price(99_999),
            Side::Ask => Price(100_001),
        };
        let id = OrderId(self.next_id);
        self.next_id += 1;
        match self.book.add_order(id, side, px, Qty(20)) {
            Ok(()) => {
                self.selected_id = Some(id);
                self.last_status = format!("ADD #{} {:?} 20@{}", id.0, side, px.0);
            }
            Err(e) => self.last_status = format!("ERR {e}"),
        }
    }

    pub fn cancel_selected(&mut self) {
        let Some(id) = self.selected_id else {
            self.last_status = "no selection".to_owned();
            return;
        };
        match self.book.cancel_order(id) {
            Ok(o) => {
                self.selected_id = None;
                self.last_status = format!("CXL #{} {}@{}", o.order_id.0, o.qty.0, o.price.0);
            }
            Err(e) => self.last_status = format!("ERR {e}"),
        }
    }

    pub fn reduce_selected(&mut self) {
        let Some(id) = self.selected_id else {
            self.last_status = "no selection".to_owned();
            return;
        };
        let Some(cur) = self.book.get_order(id) else {
            self.last_status = "unknown id".to_owned();
            return;
        };
        let new_q = Qty((cur.qty.0 - 5).max(1));
        match self.book.modify_order(id, cur.price, new_q) {
            Ok(()) => self.last_status = format!("RED #{} -> {} (FIFO kept)", id.0, new_q.0),
            Err(e) => self.last_status = format!("ERR {e}"),
        }
    }

    pub fn increase_selected(&mut self) {
        let Some(id) = self.selected_id else {
            self.last_status = "no selection".to_owned();
            return;
        };
        let Some(cur) = self.book.get_order(id) else {
            self.last_status = "unknown id".to_owned();
            return;
        };
        let new_q = Qty(cur.qty.0 + 10);
        match self.book.modify_order(id, cur.price, new_q) {
            Ok(()) => self.last_status = format!("INC #{} -> {} (tail)", id.0, new_q.0),
            Err(e) => self.last_status = format!("ERR {e}"),
        }
    }

    pub fn reprice_selected(&mut self) {
        let Some(id) = self.selected_id else {
            self.last_status = "no selection".to_owned();
            return;
        };
        let Some(cur) = self.book.get_order(id) else {
            self.last_status = "unknown id".to_owned();
            return;
        };
        let new_px = match cur.side {
            Side::Bid => {
                if cur.price.0 < 99_999 {
                    Price(cur.price.0 + 1)
                } else {
                    Price(99_998)
                }
            }
            Side::Ask => {
                if cur.price.0 > 100_001 {
                    Price(cur.price.0 - 1)
                } else {
                    Price(100_002)
                }
            }
        };
        match self.book.modify_order(id, new_px, cur.qty) {
            Ok(()) => self.last_status = format!("REPR #{} -> {}", id.0, new_px.0),
            Err(e) => self.last_status = format!("ERR {e}"),
        }
    }

    pub fn exec_head_best_bid(&mut self) {
        let Some(bb) = self.book.best_bid() else {
            self.last_status = "no bids".to_owned();
            return;
        };
        let mut head = [(OrderId(0), Qty::ZERO); 1];
        if self.book.level_orders(Side::Bid, bb.price, &mut head) == 0 {
            return;
        }
        let eq = Qty(head[0].1.0.min(10));
        match self.book.execute_head(Side::Bid, bb.price, eq) {
            Ok(r) => {
                if r.fully_filled && self.selected_id == Some(r.order_id) {
                    self.selected_id = None;
                }
                self.last_status = format!(
                    "EXEC #{} -{} rem={}",
                    r.order_id.0, r.executed_qty.0, r.remaining_qty.0
                );
            }
            Err(e) => self.last_status = format!("ERR {e}"),
        }
    }

    /// Encodes a real big-endian ITCH 5.0 message (`'A'`, `'E'`, `'X'`, `'U'`, `'D'`),
    /// decodes it with `parse_itch_message`, and applies it via `apply_itch_event`.
    pub fn itch_step(&mut self, msg_type: u8) {
        let target_id = self.selected_id.unwrap_or(OrderId(1));
        let mut raw = Vec::new();
        match msg_type {
            b'A' => {
                let id = self.next_id;
                self.next_id += 1;
                let mut b = [0u8; 36];
                b[0] = b'A';
                b[1..3].copy_from_slice(&1u16.to_be_bytes());
                b[11..19].copy_from_slice(&id.to_be_bytes());
                b[19] = b'B';
                b[20..24].copy_from_slice(&25u32.to_be_bytes());
                b[24..32].copy_from_slice(b"BTCUSDT ");
                b[32..36].copy_from_slice(&99_999u32.to_be_bytes());
                raw.extend_from_slice(&b);
                self.selected_id = Some(OrderId(id));
            }
            b'E' => {
                let mut b = [0u8; 31];
                b[0] = b'E';
                b[1..3].copy_from_slice(&1u16.to_be_bytes());
                b[11..19].copy_from_slice(&target_id.0.to_be_bytes());
                let eq = self
                    .book
                    .get_order(target_id)
                    .map(|o| o.qty.0.min(10) as u32)
                    .unwrap_or(10);
                b[19..23].copy_from_slice(&eq.to_be_bytes());
                b[23..31].copy_from_slice(&777u64.to_be_bytes());
                raw.extend_from_slice(&b);
            }
            b'X' => {
                let mut b = [0u8; 23];
                b[0] = b'X';
                b[1..3].copy_from_slice(&1u16.to_be_bytes());
                b[11..19].copy_from_slice(&target_id.0.to_be_bytes());
                b[19..23].copy_from_slice(&5u32.to_be_bytes());
                raw.extend_from_slice(&b);
            }
            b'U' => {
                let new_id = self.next_id;
                self.next_id += 1;
                let mut b = [0u8; 35];
                b[0] = b'U';
                b[1..3].copy_from_slice(&1u16.to_be_bytes());
                b[11..19].copy_from_slice(&target_id.0.to_be_bytes());
                b[19..27].copy_from_slice(&new_id.to_be_bytes());
                b[27..31].copy_from_slice(&35u32.to_be_bytes());
                b[31..35].copy_from_slice(&99_998u32.to_be_bytes());
                raw.extend_from_slice(&b);
                self.selected_id = Some(OrderId(new_id));
            }
            _ => {
                let mut b = [0u8; 19];
                b[0] = b'D';
                b[1..3].copy_from_slice(&1u16.to_be_bytes());
                b[11..19].copy_from_slice(&target_id.0.to_be_bytes());
                raw.extend_from_slice(&b);
            }
        }

        let mut hex = String::with_capacity(raw.len() * 3);
        for (i, byte) in raw.iter().enumerate() {
            if i > 0 {
                hex.push(' ');
            }
            hex.push_str(&format!("{byte:02x}"));
        }
        self.last_itch_hex = hex;

        match parse_itch_message(&raw) {
            Ok((ev, n)) => {
                self.last_itch_decoded = format!("{n}B -> {ev:?}");
                match apply_itch_event(&mut self.book, ev) {
                    Ok(()) => self.last_status = format!("ITCH '{}' OK ({n}B)", msg_type as char),
                    Err(e) => self.last_status = format!("ITCH apply ERR: {e}"),
                }
            }
            Err(e) => {
                self.last_itch_decoded = format!("ERR {e}");
                self.last_status = format!("ITCH parse ERR: {e}");
            }
        }
    }

    pub fn level_orders_vec(&self, side: Side, price: i64) -> Vec<(OrderId, Qty)> {
        let mut buf = [(OrderId(0), Qty::ZERO); 12];
        let n = self.book.level_orders(side, Price(price), &mut buf);
        buf[..n].to_vec()
    }
}

/// Interactive `ExecutionReconciler` FSM lab state (pure integer, zero `f64`).
pub struct ReconcileLabState {
    pub oms: Oms,
    pub reconciler: ExecutionReconciler,
    pub kill_switch: KillSwitch,
    pub venue_open: Vec<ExchangeOpenOrder>,
    pub venue_fills: Vec<ExchangeFill>,
    pub venue_net_pos: i64,
    pub next_exec_id: u64,
    pub last_report: Option<ReconcileReport>,
    pub last_status: String,
}

impl Default for ReconcileLabState {
    fn default() -> Self {
        Self::new()
    }
}

impl ReconcileLabState {
    pub fn new() -> Self {
        let mut s = Self {
            oms: Oms::new(64, RiskConfig::default()),
            reconciler: ExecutionReconciler::new(),
            kill_switch: KillSwitch::new(),
            venue_open: Vec::new(),
            venue_fills: Vec::new(),
            venue_net_pos: 0,
            next_exec_id: 100,
            last_report: None,
            last_status: "synced".to_owned(),
        };
        s.seed();
        s
    }

    pub fn reset(&mut self) {
        self.oms = Oms::new(64, RiskConfig::default());
        self.reconciler = ExecutionReconciler::new();
        self.kill_switch.reset();
        self.venue_open.clear();
        self.venue_fills.clear();
        self.venue_net_pos = 0;
        self.next_exec_id = 100;
        self.last_report = None;
        self.seed();
        self.last_status = "reset".to_owned();
    }

    fn seed(&mut self) {
        let seeds = [
            (1u64, Side::Bid, 10_000i64, 50i64, false),
            (2u64, Side::Ask, 10_050i64, 20i64, true),
            (3u64, Side::Bid, 9_990i64, 30i64, true),
        ];
        for (id, side, px, qty, ack) in seeds {
            let cid = ClOrdId(id);
            let _ = self.oms.submit_order(
                OrderRequest {
                    cl_ord_id: cid,
                    symbol_id: SymbolId(1),
                    side,
                    price: Price(px),
                    qty: Qty(qty),
                },
                Some(20_000),
                &self.kill_switch,
                id * 1_000,
            );
            if ack {
                let _ = self.oms.on_ack(cid);
            }
            self.venue_open.push(ExchangeOpenOrder {
                cl_ord_id: cid,
                side,
                price: Price(px),
                qty: Qty(qty),
                filled_qty: Qty::ZERO,
            });
        }
    }

    pub fn disconnect(&mut self) {
        self.reconciler.on_disconnect();
        self.last_status = "disconnected".to_owned();
    }

    pub fn inject_missed_fill(&mut self) {
        self.reconciler.on_disconnect();
        if let Some(eo) = self.venue_open.first_mut() {
            let rem = eo.qty.0 - eo.filled_qty.0;
            let fq = rem.min(15);
            if fq > 0 {
                let eid = self.next_exec_id;
                self.next_exec_id += 1;
                eo.filled_qty = Qty(eo.filled_qty.0 + fq);
                let signed = if eo.side == Side::Bid { fq } else { -fq };
                self.venue_net_pos += signed;
                self.venue_fills.push(ExchangeFill {
                    exec_id: eid,
                    cl_ord_id: eo.cl_ord_id,
                    price: eo.price,
                    qty: Qty(fq),
                    ts_ns: eid * 1_000,
                    is_maker: true,
                });
                let cid = eo.cl_ord_id;
                if eo.filled_qty == eo.qty {
                    self.venue_open.remove(0);
                }
                self.last_status = format!("missed fill #{}: {fq} (exec={eid})", cid.0);
                return;
            }
        }
        self.last_status = "no open venue order".to_owned();
    }

    pub fn inject_zombie(&mut self) {
        self.reconciler.on_disconnect();
        if let Some(removed) = self.venue_open.pop() {
            self.last_status = format!("zombie #{} dropped on venue", removed.cl_ord_id.0);
        } else {
            self.last_status = "no venue order to drop".to_owned();
        }
    }

    pub fn inject_drift(&mut self) {
        self.reconciler.on_disconnect();
        self.venue_net_pos += 77;
        self.last_status = format!("injected +77 drift (venue_pos={})", self.venue_net_pos);
    }

    pub fn reconcile_once(&mut self) {
        let snap = ExchangeSnapshot {
            open_orders: &self.venue_open,
            recent_fills: &self.venue_fills,
            exchange_net_position: Some(self.venue_net_pos),
        };
        let rep = self
            .reconciler
            .reconcile(&mut self.oms, &self.kill_switch, &snap);
        self.last_report = Some(rep);
        self.last_status = format!(
            "{:?} fills={} zmb={} drift={}",
            self.reconciler.state(),
            rep.applied_fills,
            rep.canceled_zombies,
            rep.position_drift
        );
    }
}

/// Top-level shared application state (platform-independent).
pub struct AppState {
    pub active_tab: ActiveTab,
    pub live: LiveState,
    pub replay: ReplayState,
    pub l3_lab: L3LabState,
    pub rec_lab: ReconcileLabState,
    pub bench_result: Option<WasmBenchResult>,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        Self {
            active_tab: ActiveTab::LiveL2,
            live: LiveState::new(VenueChoice::OfflineDemo),
            replay: ReplayState::new(),
            l3_lab: L3LabState::new(),
            rec_lab: ReconcileLabState::new(),
            bench_result: None,
        }
    }

    pub fn ladder_snapshot(&self) -> (Vec<BookLevel>, Vec<BookLevel>) {
        let mut asks = [BookLevel::default(); LADDER_DEPTH];
        let mut bids = [BookLevel::default(); LADDER_DEPTH];
        let na = self.live.book.depth_levels(Side::Ask, &mut asks);
        let nb = self.live.book.depth_levels(Side::Bid, &mut bids);
        (asks[..na].to_vec(), bids[..nb].to_vec())
    }
}

/// Integer-only fixed-point decimal formatter (zero `f64`).
pub fn fmt_fixed(val: i64, decimals: u8) -> String {
    if decimals == 0 {
        return val.to_string();
    }
    let scale = 10i128.pow(u32::from(decimals));
    let v = i128::from(val);
    let sign = if v < 0 { "-" } else { "" };
    let abs = v.abs();
    let int_part = abs / scale;
    let frac_part = abs % scale;
    let width = usize::from(decimals);
    format!("{sign}{int_part}.{frac_part:0width$}")
}

/// Lowercase hex encoding of a 32-byte SHA-256 digest.
pub fn hex_sha256(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fmt_fixed_handles_positive_negative_and_leading_zeros() {
        assert_eq!(fmt_fixed(9_500_050, 2), "95000.50");
        assert_eq!(fmt_fixed(5, 3), "0.005");
        assert_eq!(fmt_fixed(-120, 2), "-1.20");
        assert_eq!(fmt_fixed(42, 0), "42");
    }

    #[test]
    fn stress_buttons_and_gap_resync_work_end_to_end() {
        let mut live = LiveState::new(VenueChoice::OfflineDemo);
        assert!(live.book.best_bid().is_some());
        live.tick_offline_demo();

        live.stress_fat_finger(1_000_000_000);
        assert!(live.tape[0].text.contains("fat-finger"));

        live.cancel_all_active();
        live.stress_self_trade(2_000_000_000);
        assert!(live.tape[0].text.contains("self-trade"));

        live.cancel_all_active();
        live.stress_max_position(3_000_000_000);
        assert!(live.tape.iter().any(|e| e.text.contains("max_position")));

        live.cancel_all_active();
        live.stress_rate_limit(10_000_000_000);
        assert!(live.tape.iter().any(|e| e.text.contains("rate limit")));

        live.toggle_kill_switch();
        live.submit_paper_order(Side::Bid, 20_000_000_000);
        assert!(live.tape[0].text.contains("kill switch"));

        let prev_resync = live.resync_count;
        live.inject_demo_gap();
        assert_eq!(live.resync_count, prev_resync + 1);
        assert!(matches!(live.fsm.state(), SyncState::Synced { .. }));
    }

    #[test]
    fn embedded_lobe_capture_replays_bit_exact_with_fills() {
        let replay = ReplayState::new();
        assert!(replay.error.is_none());
        assert!(replay.events.len() > 4_000);
        let run = replay.last_run.as_ref().expect("replay result");
        assert!(run.bit_exact_match);
        assert_eq!(run.fills_hash_hex, run.fills_hash_2_hex);
        assert_eq!(run.book_hash_hex, run.book_hash_2_hex);
        assert!(!run.result.fills.is_empty());
    }

    #[test]
    fn candle_aggregator_rollover_and_timeframe_rebuild() {
        let mut agg = CandleAggregator::new(CandleTimeframe::S1);
        agg.on_trade(1_100_000_000, 100, 5);
        agg.on_trade(1_400_000_000, 110, 3);
        agg.on_trade(1_900_000_000, 95, 2);
        agg.on_trade(2_050_000_000, 105, 4);
        assert_eq!(agg.candles.len(), 2);
        assert_eq!(agg.candles[0].open, 100);
        assert_eq!(agg.candles[0].high, 110);
        assert_eq!(agg.candles[0].low, 95);
        assert_eq!(agg.candles[0].close, 95);
        assert_eq!(agg.candles[0].volume, 10);
        assert_eq!(agg.candles[0].trades, 3);
        assert_eq!(agg.candles[1].open, 105);
        assert_eq!(agg.candles[1].volume, 4);

        // Switching to 5s merges both 1s buckets into one 5s candle.
        agg.set_timeframe(CandleTimeframe::S5);
        assert_eq!(agg.candles.len(), 1);
        assert_eq!(agg.candles[0].open, 100);
        assert_eq!(agg.candles[0].high, 110);
        assert_eq!(agg.candles[0].low, 95);
        assert_eq!(agg.candles[0].close, 105);
        assert_eq!(agg.candles[0].volume, 14);
        assert_eq!(agg.candles[0].trades, 4);

        // Exceeding MAX_CANDLES drops oldest buckets.
        agg.set_timeframe(CandleTimeframe::S1);
        for s in 3..=(MAX_CANDLES as u64 + 10) {
            agg.on_trade(s * 1_000_000_000, 100 + s as i64, 1);
        }
        assert_eq!(agg.candles.len(), MAX_CANDLES);
    }

    #[test]
    fn candle_viewport_pan_zoom_auto_follow_and_vwap() {
        let mut agg = CandleAggregator::new(CandleTimeframe::S1);
        assert_eq!(agg.visible_count, DEFAULT_VISIBLE_CANDLES);
        assert_eq!(agg.pan_offset, 0);
        assert!(agg.auto_follow);

        // Seed 100 sequential 1s candles.
        for s in 1..=100u64 {
            agg.on_trade(s * 1_000_000_000, 10_000 + s as i64 * 10, 10);
        }
        assert_eq!(agg.candles.len(), 100);
        // Live edge reserves RIGHT_MARGIN_SLOTS empty slots.
        assert_eq!(
            agg.visible_candles().len(),
            DEFAULT_VISIBLE_CANDLES - RIGHT_MARGIN_SLOTS
        );
        assert_eq!(agg.visible_candles().last().unwrap().close, 11_000);

        // Zoom clamping bounds.
        agg.zoom_in(1_000);
        assert_eq!(agg.visible_count, MIN_VISIBLE_CANDLES);
        agg.zoom_out(1_000);
        assert_eq!(agg.visible_count, MAX_VISIBLE_CANDLES);
        // Since len=100 < 150, pan_offset must clamp to 0.
        assert_eq!(agg.pan_offset, 0);
        assert!(agg.auto_follow);

        // Zoom back to 30, pan older by 15 -> auto_follow freezes.
        agg.visible_count = 30;
        agg.pan_older(15);
        assert_eq!(agg.pan_offset, 15);
        assert!(!agg.auto_follow);
        let frozen_last_ts = agg.visible_candles().last().unwrap().bucket_start_ns;

        // New candle arrives -> pan_offset increments to keep inspected view pinned!
        agg.on_trade(101_000_000_000, 11_010, 10);
        assert_eq!(agg.pan_offset, 16);
        assert!(!agg.auto_follow);
        assert_eq!(
            agg.visible_candles().last().unwrap().bucket_start_ns,
            frozen_last_ts
        );

        // Pan newer / jump to live re-enables auto_follow.
        agg.pan_newer(5);
        assert_eq!(agg.pan_offset, 11);
        agg.jump_to_live();
        assert_eq!(agg.pan_offset, 0);
        assert!(agg.auto_follow);
        assert_eq!(agg.visible_candles().last().unwrap().close, 11_010);

        // Pure-integer VWAP sanity: equal volume across linear prices equals exact mean.
        let vwap = agg.visible_vwap_ticks();
        assert_eq!(vwap.len(), agg.visible_candles().len());
        let first_p = agg.visible_candles()[0].open;
        let last_p = agg.visible_candles().last().unwrap().close;
        assert_eq!(*vwap.last().unwrap(), (first_p + last_p) / 2);

        // Indicators: SMA-7, EMA-14, BB-20, RSI-14 all produce aligned output.
        let sma = agg.visible_sma_ticks(7);
        let ema = agg.visible_ema_ticks(14);
        let bb = agg.visible_bollinger_ticks(20);
        let rsi = agg.visible_rsi(14);
        let vlen = agg.visible_candles().len();
        assert_eq!(sma.len(), vlen);
        assert_eq!(ema.len(), vlen);
        assert_eq!(bb.len(), vlen);
        assert_eq!(rsi.len(), vlen);
        assert!(sma.last().unwrap().is_some());
        assert!(ema.last().unwrap().is_some());
        let (upper, lower) = bb.last().unwrap().unwrap();
        assert!(upper >= lower);
        assert!(rsi.last().unwrap().unwrap() >= 90); // monotonically rising series

        let ichi = agg.visible_ichimoku_ticks();
        assert_eq!(ichi.len(), vlen);
        let last_ichi = ichi.last().unwrap();
        assert!(last_ichi.tenkan.is_some());
        assert!(last_ichi.kijun.is_some());
        assert!(last_ichi.span_a.is_some());
        assert!(last_ichi.span_b.is_some());

        // Timestamp & change bps formatting.
        assert_eq!(fmt_time_hms(65_000_000_000), "01:05");
        assert_eq!(fmt_time_hms(1_700_000_000_000_000_000), "22:13:20");
    }

    #[test]
    fn sparkline_and_cumulative_depth_invariants() {
        let mut live = LiveState::new(VenueChoice::OfflineDemo);
        for _ in 0..80 {
            live.tick_offline_demo();
        }
        assert_eq!(live.sparkline.len(), MAX_SPARKLINE);

        let bids = [
            BookLevel {
                price: Price(100),
                qty: Qty(10),
            },
            BookLevel {
                price: Price(99),
                qty: Qty(25),
            },
        ];
        let asks = [
            BookLevel {
                price: Price(101),
                qty: Qty(5),
            },
            BookLevel {
                price: Price(102),
                qty: Qty(15),
            },
        ];
        let (cb, ca) = cumulative_depth(&asks, &bids);
        assert_eq!(cb, vec![(100, 10), (99, 35)]);
        assert_eq!(ca, vec![(101, 5), (102, 20)]);
    }

    #[test]
    fn l3_lab_fifo_and_itch_wire_steps_work() {
        let mut lab = L3LabState::new();
        // Seeded order #2 sits behind #1 (qty=15) on bid 99_999.
        assert_eq!(lab.book.qty_ahead(OrderId(2)), Some(Qty(15)));
        lab.reduce_selected();
        assert_eq!(lab.book.qty_ahead(OrderId(2)), Some(Qty(15)));
        lab.increase_selected();
        // Moved to tail behind #1 (15) and #3 (40) -> qty_ahead = 55.
        assert_eq!(lab.book.qty_ahead(OrderId(2)), Some(Qty(55)));

        // ITCH 5.0 wire encode -> parse_itch_message -> apply_itch_event.
        let before = lab.book.active_orders();
        lab.itch_step(b'A');
        assert_eq!(lab.book.active_orders(), before + 1);
        assert!(lab.last_itch_decoded.contains("AddOrder"));
        lab.itch_step(b'E');
        assert!(lab.last_itch_decoded.contains("OrderExecuted"));
        lab.itch_step(b'X');
        assert!(lab.last_itch_decoded.contains("OrderCancel"));
        lab.itch_step(b'U');
        assert!(lab.last_itch_decoded.contains("OrderReplace"));
        lab.itch_step(b'D');
        assert_eq!(lab.book.active_orders(), before);
    }

    #[test]
    fn reconcile_lab_converges_idempotently_and_halts_on_drift() {
        let mut lab = ReconcileLabState::new();
        lab.inject_missed_fill();
        lab.inject_zombie();
        lab.reconcile_once();
        let r1 = lab.last_report.unwrap();
        assert_eq!(r1.applied_fills, 1);
        assert_eq!(r1.canceled_zombies, 1);
        assert_eq!(r1.position_drift, 0);
        assert!(!r1.kill_switch_tripped);
        assert_eq!(lab.oms.net_position(), lab.venue_net_pos);

        // Second pass is strictly idempotent.
        lab.reconcile_once();
        let r2 = lab.last_report.unwrap();
        assert_eq!(r2.applied_fills, 0);
        assert_eq!(r2.canceled_zombies, 0);
        assert_eq!(r2.position_drift, 0);

        // Drift trips KillSwitch.
        lab.inject_drift();
        lab.reconcile_once();
        let r3 = lab.last_report.unwrap();
        assert_eq!(r3.position_drift, -77);
        assert!(r3.kill_switch_tripped);
        assert!(lab.kill_switch.is_tripped());
    }

    #[test]
    fn l3_lab_coinbase_live_stream_updates_book() {
        let mut lab = L3LabState::new();
        lab.switch_mode(L3Mode::LiveCoinbase);
        assert_eq!(lab.live_book.active_orders(), 0);

        let open_bid = r#"{"type":"open","side":"buy","price":"95000.50","order_id":"ord-1","remaining_size":"0.50000000","product_id":"BTC-USD"}"#;
        lab.on_coinbase_ws_text(open_bid);
        assert_eq!(lab.live_frames, 1);
        assert_eq!(lab.live_applied, 1);
        assert_eq!(
            lab.live_book.best_bid(),
            Some(BookLevel {
                price: Price(9_500_050),
                qty: Qty(50_000_000),
            })
        );

        let match_msg = r#"{"type":"match","trade_id":1,"maker_order_id":"ord-1","size":"0.20000000","price":"95000.50","product_id":"BTC-USD"}"#;
        lab.on_coinbase_ws_text(match_msg);
        assert_eq!(
            lab.live_book.qty_at(Side::Bid, Price(9_500_050)),
            Qty(30_000_000)
        );

        let change_msg = r#"{"type":"change","order_id":"ord-1","new_size":"0.10000000","old_size":"0.30000000","price":"95000.50","product_id":"BTC-USD"}"#;
        lab.on_coinbase_ws_text(change_msg);
        assert_eq!(
            lab.live_book.qty_at(Side::Bid, Price(9_500_050)),
            Qty(10_000_000)
        );

        let done_msg = r#"{"type":"done","order_id":"ord-1","reason":"canceled","product_id":"BTC-USD"}"#;
        lab.on_coinbase_ws_text(done_msg);
        assert_eq!(lab.live_book.active_orders(), 0);
        assert_eq!(lab.live_book.best_bid(), None);
        assert!(lab.live_last_err.is_none());
    }
}
