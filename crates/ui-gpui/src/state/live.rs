use crate::order_flow::{PositionPnlTracker, SessionVolumeProfile};
use super::{
    CandleAggregator, CandleTimeframe, LADDER_DEPTH, MAX_RECENT_TRADES, MAX_SPARKLINE,
    MAX_TAPE_LEN, SparkSample, TradePrint, VenueChoice, fmt_fixed,
};
use lob_book::{FlatBook, L2Book};
use lob_core::{EventKind, NormalizedEvent, Price, Qty, Side, SymbolId};
use lob_feed::{
    BinanceSyncFsm, BinanceUsdmAdapter, FsmAction, HyperliquidAdapter, InstrumentSpec,
    ParsedWsMessage, RawDepthDelta, RawDepthSnapshot, SyncState, VenueAdapter,
};
use lob_oms::{ClOrdId, FillEvent, KillSwitch, Oms, OrderRequest, RiskConfig};
use lob_replay::QueueFillSim;
use std::collections::VecDeque;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct ActiveBracket {
    pub side: Side,
    pub entry_price: i64,
    pub sl_price: i64,
    pub tp_price: i64,
    pub is_preview: bool,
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

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum RightBottomTab {
    Tape,
    Orders,
}

const TELEMETRY_WINDOW_NS: u64 = 5_000_000_000;
const TELEMETRY_MAX_TS: usize = 2_048;
const TELEMETRY_MAX_SPREADS: usize = 120;

/// Pure-integer rolling microstructure telemetry ring buffer (zero `f64`).
#[derive(Clone, Debug)]
pub struct MicroTelemetry {
    msg_ts_ns: VecDeque<u64>,
    trade_ts_ns: VecDeque<u64>,
    spread_bps_x100: VecDeque<i64>,
}

impl Default for MicroTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl MicroTelemetry {
    pub fn new() -> Self {
        Self {
            msg_ts_ns: VecDeque::with_capacity(256),
            trade_ts_ns: VecDeque::with_capacity(128),
            spread_bps_x100: VecDeque::with_capacity(TELEMETRY_MAX_SPREADS),
        }
    }

    pub fn clear(&mut self) {
        self.msg_ts_ns.clear();
        self.trade_ts_ns.clear();
        self.spread_bps_x100.clear();
    }

    fn prune_old(q: &mut VecDeque<u64>, now_ns: u64) {
        let cutoff = now_ns.saturating_sub(TELEMETRY_WINDOW_NS);
        while let Some(&front) = q.front() {
            if front < cutoff {
                q.pop_front();
            } else {
                break;
            }
        }
        while q.len() >= TELEMETRY_MAX_TS {
            q.pop_front();
        }
    }

    pub fn record_msg(&mut self, ts_ns: u64) {
        Self::prune_old(&mut self.msg_ts_ns, ts_ns);
        self.msg_ts_ns.push_back(ts_ns);
    }

    pub fn record_trade(&mut self, ts_ns: u64) {
        Self::prune_old(&mut self.trade_ts_ns, ts_ns);
        self.trade_ts_ns.push_back(ts_ns);
    }

    pub fn record_spread_bps_x100(&mut self, bps_x100: i64) {
        if self.spread_bps_x100.len() >= TELEMETRY_MAX_SPREADS {
            self.spread_bps_x100.pop_front();
        }
        self.spread_bps_x100.push_back(bps_x100);
    }

    fn rate_per_sec_x10(q: &VecDeque<u64>, now_ns: u64) -> u64 {
        if q.is_empty() {
            return 0;
        }
        let cutoff = now_ns.saturating_sub(TELEMETRY_WINDOW_NS);
        let first_in = q.iter().copied().find(|&t| t >= cutoff).unwrap_or(now_ns);
        let count = q.iter().filter(|&&t| t >= cutoff).count() as u128;
        if count == 0 {
            return 0;
        }
        let span_ns = now_ns.saturating_sub(first_in).max(1_000_000_000) as u128;
        ((count * 10_000_000_000u128) / span_ns) as u64
    }

    pub fn msg_per_sec_x10(&self, now_ns: u64) -> u64 {
        Self::rate_per_sec_x10(&self.msg_ts_ns, now_ns)
    }

    pub fn trades_per_sec_x10(&self, now_ns: u64) -> u64 {
        Self::rate_per_sec_x10(&self.trade_ts_ns, now_ns)
    }

    /// Returns `(now, p50, p99)` spread in `bps * 100`.
    pub fn spread_stats_bps_x100(&self) -> (i64, i64, i64) {
        if self.spread_bps_x100.is_empty() {
            return (0, 0, 0);
        }
        let now = *self.spread_bps_x100.back().unwrap();
        let mut sorted: Vec<i64> = self.spread_bps_x100.iter().copied().collect();
        sorted.sort_unstable();
        let n = sorted.len();
        let p50 = sorted[n / 2];
        let p99 = sorted[(n.saturating_mul(99)) / 100];
        (now, p50, p99)
    }

    pub fn last_ts_ns(&self) -> u64 {
        self.msg_ts_ns
            .back()
            .copied()
            .unwrap_or(0)
            .max(self.trade_ts_ns.back().copied().unwrap_or(0))
    }
}

/// Formats signed `bps * 100` integer as `±X.XXbp` (zero `f64`).
pub fn fmt_bps_x100(val: i64) -> String {
    let sign = if val < 0 { "-" } else { "+" };
    let abs = i128::from(val).abs();
    format!("{sign}{}.{:02}bp", abs / 100, abs % 100)
}

/// Pure-Rust live L2 + Binance/Hyperliquid sync + paper OMS/Risk controller.
pub struct LiveState {
    pub venue: VenueChoice,
    pub book: FlatBook<5>,
    pub fsm: BinanceSyncFsm,
    pub binance: BinanceUsdmAdapter,
    pub hyperliquid: HyperliquidAdapter,
    pub oms: Oms,
    pub fill_sim: QueueFillSim,
    pub session_vp: SessionVolumeProfile,
    pub pnl: PositionPnlTracker,
    pub selected_limit_price: Option<Price>,
    pub fills_count: u64,
    pub kill_switch: KillSwitch,
    pub order_qty_lots: i64,
    pub price_offset_ticks: i64,
    pub bracket_enabled: bool,
    pub sl_ticks: i64,
    pub tp_ticks: i64,
    pub active_bracket: Option<ActiveBracket>,
    pub risk_drawer_open: bool,
    pub bottom_right_tab: RightBottomTab,
    pub telemetry: MicroTelemetry,
    pub resync_count: u64,
    pub ws_frames: u64,
    pub trades_seen: u64,
    pub last_error: Option<String>,
    pub tape: VecDeque<TapeEntry>,
    pub recent_trades: VecDeque<TradePrint>,
    pub sparkline: VecDeque<SparkSample>,
    pub candles: CandleAggregator,
    next_cl_ord_id: u64,
    pub(super) pending_bids: Vec<(Price, Qty)>,
    pub(super) pending_asks: Vec<(Price, Qty)>,
    demo_seq: u64,
    demo_rng: u64,
    pub(super) demo_mid: i64,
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
            fill_sim: QueueFillSim::with_capacity(64),
            session_vp: SessionVolumeProfile::new(),
            pnl: PositionPnlTracker::new(),
            selected_limit_price: None,
            fills_count: 0,
            kill_switch: KillSwitch::new(),
            order_qty_lots: 500,
            price_offset_ticks: 0,
            bracket_enabled: false,
            sl_ticks: 50,
            tp_ticks: 100,
            active_bracket: None,
            risk_drawer_open: false,
            bottom_right_tab: RightBottomTab::Tape,
            telemetry: MicroTelemetry::new(),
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
        self.fill_sim = QueueFillSim::with_capacity(64);
        self.session_vp.clear();
        self.pnl.reset();
        self.selected_limit_price = None;
        self.active_bracket = None;
        self.telemetry.clear();
        self.fills_count = 0;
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
            if let Some(spr_bps) = self.spread_bps_x100() {
                self.telemetry.record_spread_bps_x100(spr_bps);
            }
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

    pub fn spread_bps_x100(&self) -> Option<i64> {
        let spread = self.book.spread_ticks()?;
        let mid_x2 = self.book.mid_price_x2()?;
        if mid_x2 <= 0 {
            return None;
        }
        Some(((i128::from(spread) * 2_000_000) / i128::from(mid_x2)) as i64)
    }

    pub fn micro_minus_mid_bps_x100(&self) -> Option<i64> {
        let mid_x2 = self.book.mid_price_x2()?;
        let micro_ppm = self.book.microprice_scaled()?;
        if mid_x2 <= 0 {
            return None;
        }
        let diff_ppm = i128::from(micro_ppm) - i128::from(mid_x2) * 500_000;
        Some(((diff_ppm * 2) / i128::from(mid_x2)) as i64)
    }

    pub fn micro_minus_mid_ticks(&self) -> Option<i64> {
        let mid_x2 = self.book.mid_price_x2()?;
        let micro_ppm = self.book.microprice_scaled()?;
        let diff_ppm = i128::from(micro_ppm) - i128::from(mid_x2) * 500_000;
        Some((diff_ppm / 1_000_000) as i64)
    }

    pub fn p95_recent_trade_qty(&self) -> i64 {
        if self.recent_trades.len() < 4 {
            return i64::MAX;
        }
        let mut qtys: Vec<i64> = self.recent_trades.iter().map(|t| t.qty).collect();
        qtys.sort_unstable();
        qtys[(qtys.len() * 95) / 100]
    }

    pub fn cancel_single_order(&mut self, id: ClOrdId) {
        if self.oms.on_cancel(id).is_ok() {
            self.fill_sim.cancel_order(id);
            self.push_tape(TapeKind::Info, format!("canceled #{}", id.0));
        }
    }

    pub fn tick_offline_demo(&mut self) {
        if self.venue != VenueChoice::OfflineDemo {
            return;
        }
        self.ws_frames += 1;
        self.demo_ts_ns = self.demo_ts_ns.saturating_add(250_000_000); // 250ms simulated step
        self.telemetry.record_msg(self.demo_ts_ns);
        self.demo_rng = self.demo_rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.demo_rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        let r = z ^ (z >> 31);

        let prev_u = self.demo_seq;
        let final_u = prev_u + 1;
        self.demo_seq = final_u;

        // Gentle mean-reverting random-walk drift (bounces smoothly away from bounds).
        let mut out = Vec::new();
        let shift_mid = (r % 9) == 0;
        let step_dir: i64 = if self.demo_mid <= 9_498_000 {
            10
        } else if self.demo_mid >= 9_502_000 {
            -10
        } else if self.demo_mid <= 9_498_300 {
            if ((r >> 4) & 7) != 0 { 10 } else { -10 }
        } else if self.demo_mid >= 9_501_700 {
            if ((r >> 4) & 7) != 0 { -10 } else { 10 }
        } else if ((r >> 4) & 1) == 0 {
            10
        } else {
            -10
        };
        let new_mid = self.demo_mid + step_dir;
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
        self.telemetry.record_msg(ts_recv_ns);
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
        self.telemetry.record_msg(ts_recv_ns);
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

    fn apply_sim_fills(&mut self, fills: &[FillEvent]) {
        for f in fills {
            if self
                .oms
                .on_fill(f.cl_ord_id, f.price, f.qty, f.ts_ns, f.is_maker)
                .is_ok()
            {
                self.pnl.on_fill(f.side, f.price, f.qty);
                self.fills_count = self.fills_count.saturating_add(1);
                let role = if f.is_maker { "MKR" } else { "TKR" };
                self.push_tape(
                    TapeKind::Fill,
                    format!(
                        "FILL #{} {role} {:?} {} @ {}",
                        f.cl_ord_id.0,
                        f.side,
                        fmt_fixed(f.qty.0, self.venue.qty_decimals()),
                        fmt_fixed(f.price.0, self.venue.price_decimals()),
                    ),
                );
            }
        }
    }

    pub fn select_dom_price(&mut self, price: Option<Price>) {
        self.selected_limit_price = price;
    }

    pub fn own_resting_qty_at(&self, side: Side, price: Price) -> i64 {
        self.oms
            .iter_active()
            .filter(|o| o.side == side && o.price == price)
            .map(|o| o.leaves_qty().0)
            .sum()
    }

    pub(super) fn record_trade(&mut self, side: Side, price: i64, qty: i64, ts_ns: u64, seq: u64) {
        self.trades_seen += 1;
        self.telemetry.record_trade(ts_ns);
        let is_buy = side == Side::Bid;
        self.candles.on_trade(ts_ns, price, qty, is_buy);
        self.session_vp.on_trade(price, qty, is_buy);
        if self.recent_trades.len() >= MAX_RECENT_TRADES {
            self.recent_trades.pop_back();
        }
        self.recent_trades.push_front(TradePrint {
            ts_ns,
            side,
            price,
            qty,
            seq,
        });
        let mut fills = Vec::new();
        self.fill_sim.on_trade(Price(price), Qty(qty), ts_ns, &mut fills);
        if !fills.is_empty() {
            self.apply_sim_fills(&fills);
        }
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
                            for &(p, q) in &self.pending_bids {
                                self.fill_sim.on_book_delta(Side::Bid, p, q);
                            }
                            for &(p, q) in &self.pending_asks {
                                self.fill_sim.on_book_delta(Side::Ask, p, q);
                            }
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
                let mut fills = Vec::new();
                self.fill_sim
                    .on_order_arrived(&req, &self.book, now_ns, &mut fills);
                if !fills.is_empty() {
                    self.apply_sim_fills(&fills);
                }
            }
            Err(e) => {
                self.push_tape(TapeKind::RiskReject, format!("REJECT #{}: {e}", id.0));
            }
        }
    }

    pub fn effective_bracket(&self) -> Option<ActiveBracket> {
        if let Some(b) = self.active_bracket {
            return Some(b);
        }
        if !self.bracket_enabled {
            return None;
        }
        let entry = self
            .selected_limit_price
            .map(|p| p.0)
            .or_else(|| self.book.best_bid().map(|l| l.price.0 + self.price_offset_ticks * 10))?;
        let sl = self.sl_ticks.max(1);
        let tp = self.tp_ticks.max(1);
        Some(ActiveBracket {
            side: Side::Bid,
            entry_price: entry,
            sl_price: entry.saturating_sub(sl),
            tp_price: entry.saturating_add(tp),
            is_preview: true,
        })
    }

    pub fn submit_paper_order(&mut self, side: Side, now_ns: u64) {
        let price = if let Some(pinned) = self.selected_limit_price {
            pinned
        } else {
            match side {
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
            }
        };
        if self.bracket_enabled {
            let sl = self.sl_ticks.max(1);
            let tp = self.tp_ticks.max(1);
            let (sl_price, tp_price) = match side {
                Side::Bid => (price.0.saturating_sub(sl), price.0.saturating_add(tp)),
                Side::Ask => (price.0.saturating_add(sl), price.0.saturating_sub(tp)),
            };
            self.active_bracket = Some(ActiveBracket {
                side,
                entry_price: price.0,
                sl_price,
                tp_price,
                is_preview: false,
            });
        }
        self.submit_raw(side, price, Qty(self.order_qty_lots), now_ns, "NEW");
    }

    pub fn cancel_all_active(&mut self) {
        let ids: Vec<ClOrdId> = self.oms.iter_active().map(|o| o.cl_ord_id).collect();
        let n = ids.len();
        for id in ids {
            let _ = self.oms.on_cancel(id);
            self.fill_sim.cancel_order(id);
        }
        self.active_bracket = None;
        self.push_tape(TapeKind::Info, format!("canceled {n} active orders"));
    }

    pub fn flatten_position(&mut self, now_ns: u64) {
        self.cancel_all_active();
        self.active_bracket = None;
        let mut remaining = self.oms.net_position();
        if remaining == 0 {
            self.push_tape(TapeKind::Info, "already flat");
            return;
        }
        let max_ord = self.oms.risk_config().max_order_qty.max(1);
        let mut step = 0u64;
        while remaining != 0 && step < 8 {
            let side = if remaining > 0 { Side::Ask } else { Side::Bid };
            let px = match side {
                Side::Bid => self
                    .book
                    .best_ask()
                    .map(|l| l.price)
                    .unwrap_or(Price(9_500_010)),
                Side::Ask => self
                    .book
                    .best_bid()
                    .map(|l| l.price)
                    .unwrap_or(Price(9_499_990)),
            };
            let chunk = remaining.abs().min(max_ord);
            self.submit_raw(side, px, Qty(chunk), now_ns + step * 250_000_000, "FLAT");
            let new_pos = self.oms.net_position();
            if new_pos == remaining {
                break;
            }
            remaining = new_pos;
            step += 1;
        }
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
