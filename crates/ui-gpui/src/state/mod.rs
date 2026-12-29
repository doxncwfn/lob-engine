pub mod bench;
pub mod candles;
pub mod l3_lab;
pub mod live;
pub mod replay;

pub use bench::{WasmBenchResult, run_in_browser_bench};
pub use candles::{
    Candle, CandleAggregator, CandleTimeframe, ChartMode, IchimokuPoint, IndicatorFlags,
    candle_change_bps, fmt_time_hms,
};
pub use l3_lab::{
    L3_ASK_PRICES, L3_BID_PRICES, L3LabState, L3Mode, ReconcileLabState,
};
pub use live::{
    ActiveBracket, LiveState, MicroTelemetry, RightBottomTab, TapeEntry, TapeKind, fmt_bps_x100,
};
pub use replay::{ReplayState, ReplayVerification};

use lob_book::{BookLevel, L2Book};
use lob_core::{Side, SymbolId};
use lob_feed::BinanceSyncFsm;

pub const SAMPLE_CAPTURE_BYTES: &[u8] = include_bytes!("../../assets/sample_capture.lobe");
pub const LADDER_DEPTH: usize = 15;
pub const MAX_SPARKLINE: usize = 60;
pub const MAX_CANDLES: usize = 2_000;
pub const MIN_VISIBLE_CANDLES: usize = 10;
pub const MAX_VISIBLE_CANDLES: usize = 400;
pub const DEFAULT_VISIBLE_CANDLES: usize = 60;
pub const RIGHT_MARGIN_SLOTS: usize = 4;
pub const MAX_RECENT_TRADES: usize = 24;
pub(crate) const MAX_RAW_TRADES: usize = 40_000;
pub(crate) const MAX_TAPE_LEN: usize = 24;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TradePrint {
    pub ts_ns: u64,
    pub side: Side,
    pub price: i64,
    pub qty: i64,
    pub seq: u64,
}


#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct SparkSample {
    pub mid_x2: i64,
    pub micro_ppm: i64,
    pub obi_ppm: i32,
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
    VolGex,
    StrategyLab,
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

    pub const fn slot_idx(self) -> usize {
        match self {
            Self::OfflineDemo => 0,
            Self::BinanceUsdm => 1,
            Self::Hyperliquid => 2,
        }
    }
}



/// Top-level shared application state (platform-independent).
pub struct AppState {
    pub active_tab: ActiveTab,
    pub live: LiveState,
    venue_cache: [Option<LiveState>; 3],
    pub replay: ReplayState,
    pub l3_lab: L3LabState,
    pub rec_lab: ReconcileLabState,
    pub vol_lab: crate::vol_state::VolLabState,
    pub strat_lab: crate::strat_state::StratLabState,
    strat_cache: [Option<crate::strat_state::StratLabState>; 3],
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
            venue_cache: [None, None, None],
            replay: ReplayState::new(),
            l3_lab: L3LabState::new(),
            rec_lab: ReconcileLabState::new(),
            vol_lab: crate::vol_state::VolLabState::new(),
            strat_lab: crate::strat_state::StratLabState::new(),
            strat_cache: [None, None, None],
            bench_result: None,
        }
    }

    /// Switches active venue while caching the previous venue's book, candles, sparkline,
    /// trades, volume profile, telemetry, and PnL so switching back is instant.
    pub fn switch_venue(&mut self, venue: VenueChoice) {
        if self.live.venue == venue {
            return;
        }
        let old_idx = self.live.venue.slot_idx();
        let next_live = self.venue_cache[venue.slot_idx()]
            .take()
            .unwrap_or_else(|| LiveState::new(venue));
        let prev_live = std::mem::replace(&mut self.live, next_live);
        self.venue_cache[old_idx] = Some(prev_live);

        let next_strat = self.strat_cache[venue.slot_idx()]
            .take()
            .unwrap_or_default();
        let prev_strat = std::mem::replace(&mut self.strat_lab, next_strat);
        self.strat_cache[old_idx] = Some(prev_strat);
        self.strat_lab.last_seen_trade_seq = self
            .live
            .recent_trades
            .front()
            .map(|t| t.seq)
            .unwrap_or(0);

        if venue == VenueChoice::BinanceUsdm {
            self.live.fsm = BinanceSyncFsm::new(SymbolId(1));
            self.live.pending_bids.clear();
            self.live.pending_asks.clear();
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
    use lob_book::OrderId;
    use lob_core::{Price, Qty};
    use lob_feed::SyncState;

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
    fn switch_venue_preserves_strat_lab_per_venue() {
        let mut app = AppState::new();
        for i in 0..8u64 {
            app.live.tick_offline_demo();
            app.strat_lab.on_live_step(
                &app.live.book,
                &[],
                &app.vol_lab.surface,
                2,
                3,
                (i + 1) * 80_000_000,
                || 0,
            );
        }
        let demo_bars = app.strat_lab.last_snapshot.lanes[0].stats.bars;
        assert!(demo_bars > 0, "expected demo bars > 0");

        app.switch_venue(VenueChoice::BinanceUsdm);
        assert_eq!(app.strat_lab.last_snapshot.lanes[0].stats.bars, 0);

        app.switch_venue(VenueChoice::OfflineDemo);
        assert_eq!(app.strat_lab.last_snapshot.lanes[0].stats.bars, demo_bars);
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
        assert!(!replay.flow_candles.candles.is_empty());
        assert_eq!(
            replay.flow_candles.visible_cvd().len(),
            replay.flow_candles.visible_candles().len()
        );
    }

    #[test]
    fn candle_aggregator_rollover_and_timeframe_rebuild() {
        let mut agg = CandleAggregator::new(CandleTimeframe::S1);
        agg.on_trade(1_100_000_000, 100, 5, true);
        agg.on_trade(1_400_000_000, 110, 3, true);
        agg.on_trade(1_900_000_000, 95, 2, false);
        agg.on_trade(2_050_000_000, 105, 4, true);
        assert_eq!(agg.candles.len(), 2);
        assert_eq!(agg.candles[0].open, 100);
        assert_eq!(agg.candles[0].high, 110);
        assert_eq!(agg.candles[0].low, 95);
        assert_eq!(agg.candles[0].close, 95);
        assert_eq!(agg.candles[0].volume, 10);
        assert_eq!(agg.candles[0].buy_vol, 8);
        assert_eq!(agg.candles[0].sell_vol, 2);
        assert_eq!(agg.candles[0].cum_delta, 6);
        assert_eq!(agg.candles[0].trades, 3);
        assert_eq!(agg.candles[1].open, 105);
        assert_eq!(agg.candles[1].volume, 4);
        assert_eq!(agg.candles[1].cum_delta, 10);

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
            agg.on_trade(s * 1_000_000_000, 100 + s as i64, 1, s % 2 == 0);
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
            agg.on_trade(s * 1_000_000_000, 10_000 + s as i64 * 10, 10, true);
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
        assert_eq!(MIN_VISIBLE_CANDLES, 10);
        agg.zoom_out(1_000);
        assert_eq!(agg.visible_count, MAX_VISIBLE_CANDLES);
        assert_eq!(MAX_VISIBLE_CANDLES, 400);
        // Since len=100 < 400, pan_offset must clamp to 0.
        assert_eq!(agg.pan_offset, 0);
        assert!(agg.auto_follow);

        // Zoom back to 30, pan older by 15 -> auto_follow freezes.
        agg.visible_count = 30;
        agg.pan_older(15);
        assert_eq!(agg.pan_offset, 15);
        assert!(!agg.auto_follow);
        let frozen_last_ts = agg.visible_candles().last().unwrap().bucket_start_ns;

        // New candle arrives -> pan_offset increments to keep inspected view pinned!
        agg.on_trade(101_000_000_000, 11_010, 10, true);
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
    fn future_ichimoku_cloud_projects_26_bars() {
        let mut short_agg = CandleAggregator::new(CandleTimeframe::S1);
        for s in 1..=25u64 {
            short_agg.on_trade(s * 1_000_000_000, 10_000 + s as i64 * 10, 10, true);
        }
        assert!(short_agg.future_ichimoku_cloud(26).is_empty());

        let mut agg = CandleAggregator::new(CandleTimeframe::S1);
        for s in 1..=100u64 {
            agg.on_trade(s * 1_000_000_000, 10_000 + s as i64 * 10, 10, true);
        }
        let full = agg.future_ichimoku_cloud(26);
        assert_eq!(full.len(), 26);
        let capped = agg.future_ichimoku_cloud(10);
        assert_eq!(capped.len(), 10);
        assert_eq!(&full[..10], &capped[..]);

        let midpoint = |lo: usize, hi: usize| -> i64 {
            let mut h = i64::MIN;
            let mut l = i64::MAX;
            for c in agg.candles.range(lo..=hi) {
                h = h.max(c.high);
                l = l.min(c.low);
            }
            ((i128::from(h) + i128::from(l)) / 2) as i64
        };
        let end = agg.candles.len();
        for (idx, src) in [(0usize, end - 26), (25usize, end - 1)] {
            let tenkan = midpoint(src.saturating_sub(8), src);
            let kijun = midpoint(src.saturating_sub(25), src);
            let span_a = ((i128::from(tenkan) + i128::from(kijun)) / 2) as i64;
            let span_b = midpoint(src.saturating_sub(51), src);
            assert_eq!(full[idx], (span_a, span_b));
        }
    }

    #[test]
    fn sl_tp_bracket_computes_long_and_short_levels() {
        let mut live = LiveState::new(VenueChoice::OfflineDemo);
        assert!(live.effective_bracket().is_none());
        live.bracket_enabled = true;
        live.sl_ticks = 40;
        live.tp_ticks = 120;
        let preview = live.effective_bracket().unwrap();
        assert!(preview.is_preview);
        assert_eq!(preview.tp_price - preview.entry_price, 120);
        assert_eq!(preview.entry_price - preview.sl_price, 40);

        live.selected_limit_price = Some(Price(9_500_000));
        live.submit_paper_order(Side::Ask, 1_000_000_000);
        let active = live.effective_bracket().unwrap();
        assert!(!active.is_preview);
        assert_eq!(active.side, Side::Ask);
        assert_eq!(active.entry_price, 9_500_000);
        assert_eq!(active.sl_price, 9_500_040);
        assert_eq!(active.tp_price, 9_499_880);

        live.cancel_all_active();
        assert!(live.active_bracket.is_none());
    }

    #[test]
    fn micro_telemetry_rates_spread_percentiles_and_p95_print() {
        let mut tel = MicroTelemetry::new();
        for i in 0..10u64 {
            tel.record_msg(1_000_000_000 + i * 200_000_000);
        }
        for i in 0..5u64 {
            tel.record_trade(1_000_000_000 + i * 400_000_000);
        }
        let msg_rate = tel.msg_per_sec_x10(3_000_000_000);
        let trd_rate = tel.trades_per_sec_x10(3_000_000_000);
        assert!((40..=60).contains(&msg_rate));
        assert!((20..=30).contains(&trd_rate));

        for b in 1..=100i64 {
            tel.record_spread_bps_x100(b * 10);
        }
        let (now, p50, p99) = tel.spread_stats_bps_x100();
        assert_eq!(now, 1_000);
        assert!((500..=520).contains(&p50));
        assert_eq!(p99, 1_000);
        assert_eq!(fmt_bps_x100(-25), "-0.25bp");
        assert_eq!(fmt_bps_x100(120), "+1.20bp");

        let mut live = LiveState::new(VenueChoice::OfflineDemo);
        for i in 0..20u64 {
            live.record_trade(
                Side::Bid,
                9_500_000,
                if i == 19 { 5_000 } else { 100 },
                1_000_000_000 + i * 100_000_000,
                i + 1,
            );
        }
        assert_eq!(live.p95_recent_trade_qty(), 5_000);
    }

    #[test]
    fn demo_stream_bounces_away_from_bounds() {
        let mut live = LiveState::new(VenueChoice::OfflineDemo);
        live.demo_mid = 9_498_000;
        for _ in 0..40 {
            live.tick_offline_demo();
        }
        assert!(live.demo_mid >= 9_498_000);

        live.demo_mid = 9_502_000;
        for _ in 0..40 {
            live.tick_offline_demo();
        }
        assert!(live.demo_mid <= 9_502_000);
    }

    #[test]
    fn venue_cache_preserves_candles_and_telemetry_across_switch() {
        let mut app = AppState::new();
        for _ in 0..16 {
            app.live.tick_offline_demo();
        }
        let saved_candles = app.live.candles.candles.len();
        let saved_trades = app.live.trades_seen;
        let saved_spark = app.live.sparkline.len();
        assert!(saved_candles > 0);
        assert!(saved_trades > 0);

        app.switch_venue(VenueChoice::Hyperliquid);
        assert_eq!(app.live.venue, VenueChoice::Hyperliquid);
        assert_eq!(app.live.candles.candles.len(), 0);

        app.switch_venue(VenueChoice::OfflineDemo);
        assert_eq!(app.live.venue, VenueChoice::OfflineDemo);
        assert_eq!(app.live.candles.candles.len(), saved_candles);
        assert_eq!(app.live.trades_seen, saved_trades);
        assert_eq!(app.live.sparkline.len(), saved_spark);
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

    #[test]
    fn live_paper_queue_sim_fills_pnl_and_flatten() {
        let mut live = LiveState::new(VenueChoice::OfflineDemo);
        let ba = live.book.best_ask().unwrap();
        let bb = live.book.best_bid().unwrap();

        // Passive bid at best_bid -> rests with own qty > 0.
        live.select_dom_price(Some(bb.price));
        live.order_qty_lots = 200;
        live.submit_paper_order(Side::Bid, 1_000);
        assert_eq!(live.own_resting_qty_at(Side::Bid, bb.price), 200);
        assert_eq!(live.oms.net_position(), 0);

        // Cancel clears QueueFillSim + own resting qty.
        live.cancel_all_active();
        assert_eq!(live.own_resting_qty_at(Side::Bid, bb.price), 0);

        // Marketable buy at best_ask fills immediately as TAKER.
        live.select_dom_price(Some(ba.price));
        live.submit_paper_order(Side::Bid, 2_000);
        assert_eq!(live.oms.net_position(), 200);
        assert!(live.fills_count >= 1);

        // Flatten crosses best_bid to bring net position back to 0.
        live.flatten_position(3_000);
        assert_eq!(live.oms.net_position(), 0);
        // Crossing spread produces negative realized P&L.
        assert!(live.pnl.realized_pnl() < 0);
    }
}
