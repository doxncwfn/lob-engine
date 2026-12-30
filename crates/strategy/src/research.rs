use crate::markout::{DEFAULT_MARKOUT_HORIZONS_NS, MarkoutSummary, MarkoutTracker};
use crate::stats::{FeeModel, StatsEngine, StatsSnapshot};
use crate::strategies::{
    AvellanedaStoikovStrategy, Black76GammaScalpStrategy, IchimokuRegimeStrategy,
    KalmanOuStrategy, LiveStrategy, MarketSnapshot, OfiMicroStrategy, StrategyId,
};
use lob_book::{FlatBook, L2Book};
use lob_core::{EventKind, NormalizedEvent, Side};
use lob_oms::{ClOrdId, FillEvent, KillSwitch, Oms, OrderRequest, RiskConfig};
use lob_replay::{QueueFillSim, StrategyAction};
#[cfg(feature = "parallel")]
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Default symmetric latency decay sweep grid in microseconds.
pub const DEFAULT_LATENCIES_US: [u64; 7] = [0, 100, 500, 1_000, 5_000, 20_000, 50_000];

/// Configuration for deterministic dual-book research replays.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ResearchConfig {
    pub fees: FeeModel,
    pub horizon_bars: usize,
    pub price_decimals: u8,
    pub qty_decimals: u8,
    pub atm_iv: f64,
    pub gex_long_gamma: bool,
    pub md_latency_ns: u64,
    pub order_latency_ns: u64,
    pub bar_every_ticks: u64,
}

impl Default for ResearchConfig {
    fn default() -> Self {
        Self {
            fees: FeeModel::default(),
            horizon_bars: 10,
            price_decimals: 2,
            qty_decimals: 3,
            atm_iv: 0.58,
            gex_long_gamma: false,
            md_latency_ns: 0,
            order_latency_ns: 0,
            bar_every_ticks: 4,
        }
    }
}

/// Complete output of a single strategy evaluated through the dual-book research simulator.
#[derive(Clone, Debug)]
pub struct StrategyRunReport {
    pub id: StrategyId,
    pub label: String,
    pub stats: StatsSnapshot,
    pub markout: MarkoutSummary,
    pub bar_returns: Vec<f64>,
    pub bar_ts_ns: Vec<u64>,
    pub bar_event_idx: Vec<usize>,
}

/// One row of a latency-decay table for a single `(Δ_md, Δ_ord) = (L, L)` point.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LatencyDecayRow {
    pub latency_us: u64,
    pub fills: u64,
    pub maker_pct: f64,
    pub gross_pnl_usd: f64,
    pub net_pnl_usd: f64,
    pub spread_capture_bps: f64,
    pub adv_sel_1s_bps: Option<f64>,
    pub ic: Option<f64>,
    pub nw_t: Option<f64>,
    pub sr_1d: Option<f64>,
}

/// Full latency-decay curve for one strategy.
#[derive(Clone, Debug)]
pub struct LatencyDecaySeries {
    pub id: StrategyId,
    pub label: String,
    pub rows: Vec<LatencyDecayRow>,
}

/// Deterministic dataset summary statistics computed directly from a `.lobe` event stream.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct CaptureSummary {
    pub events: usize,
    pub duration_s: f64,
    pub trades: u64,
    pub book_deltas: u64,
    pub snapshots: u64,
    pub mean_spread_bps: f64,
    pub median_spread_bps: f64,
    pub realized_vol_ann_pct: f64,
}

/// Replays `events` through `FlatBook<5>` to compute event counts, spreads (bps), and
/// annualized realized volatility from mid-price log returns.
pub fn summarize_capture(events: &[NormalizedEvent], price_decimals: u8) -> CaptureSummary {
    let p_scale = 10f64.powi(i32::from(price_decimals));
    let has_batch_flags = events
        .iter()
        .any(|e| e.kind == EventKind::BookDelta && e.is_last_in_batch());
    let mut book = FlatBook::<5>::with_window(32_768);
    let mut bids = Vec::with_capacity(128);
    let mut asks = Vec::with_capacity(128);
    let mut spreads_bps = Vec::new();

    let mut trades = 0u64;
    let mut book_deltas = 0u64;
    let mut snapshots = 0u64;
    let mut first_ts: Option<u64> = None;
    let mut last_ts = 0u64;

    let mut sample_mids = Vec::new();
    let mut next_vol_ts: Option<u64> = None;

    let mut record_sample = |ts: u64, book: &FlatBook<5>, use_1s_bucket: bool| {
        if let (Some(bb), Some(ba)) = (book.best_bid(), book.best_ask())
            && bb.price.0 > 0
            && ba.price.0 > bb.price.0
        {
            let mid = (bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale;
            let spread_bps = ((ba.price.0 - bb.price.0) as f64 / p_scale) / mid * 10_000.0;
            spreads_bps.push(spread_bps);
            if use_1s_bucket {
                match next_vol_ts {
                    None => {
                        sample_mids.push((ts, mid));
                        next_vol_ts = Some(ts.saturating_add(1_000_000_000));
                    }
                    Some(target) if ts >= target => {
                        sample_mids.push((ts, mid));
                        next_vol_ts = Some(ts.saturating_add(1_000_000_000));
                    }
                    _ => {}
                }
            } else {
                sample_mids.push((ts, mid));
            }
        }
    };

    let raw_dur_s = match (events.first(), events.last()) {
        (Some(a), Some(b)) if b.ts_recv_ns > a.ts_recv_ns => {
            (b.ts_recv_ns - a.ts_recv_ns) as f64 / 1e9
        }
        _ => 0.0,
    };
    let use_1s_bucket = raw_dur_s >= 5.0;

    for ev in events {
        first_ts.get_or_insert(ev.ts_recv_ns);
        last_ts = last_ts.max(ev.ts_recv_ns);
        match ev.kind {
            EventKind::BookReset => {
                book.clear();
                bids.clear();
                asks.clear();
            }
            EventKind::SnapshotLevel => match ev.side {
                Side::Bid => bids.push((ev.price, ev.qty)),
                Side::Ask => asks.push((ev.price, ev.qty)),
            },
            EventKind::SnapshotEnd => {
                snapshots += 1;
                if book.apply_snapshot(&bids, &asks, ev.seq).is_err() {
                    book.clear();
                }
                bids.clear();
                asks.clear();
                record_sample(ev.ts_recv_ns, &book, use_1s_bucket);
            }
            EventKind::BookDelta => {
                book_deltas += 1;
                if has_batch_flags {
                    match ev.side {
                        Side::Bid => bids.push((ev.price, ev.qty)),
                        Side::Ask => asks.push((ev.price, ev.qty)),
                    }
                    if ev.is_last_in_batch() {
                        if book.apply_batch(&bids, &asks).is_ok() {
                            book.set_last_update_id(ev.seq);
                        } else {
                            book.clear();
                        }
                        bids.clear();
                        asks.clear();
                        record_sample(ev.ts_recv_ns, &book, use_1s_bucket);
                    }
                } else {
                    let _ = book.apply_delta(ev.side, ev.price, ev.qty);
                    record_sample(ev.ts_recv_ns, &book, use_1s_bucket);
                }
            }
            EventKind::Trade => {
                trades += 1;
                record_sample(ev.ts_recv_ns, &book, use_1s_bucket);
            }
            EventKind::Heartbeat => {}
        }
    }

    let duration_s = first_ts
        .map(|t0| last_ts.saturating_sub(t0) as f64 / 1e9)
        .unwrap_or(0.0);
    let mean_spread_bps = if spreads_bps.is_empty() {
        0.0
    } else {
        spreads_bps.iter().sum::<f64>() / spreads_bps.len() as f64
    };
    let median_spread_bps = if spreads_bps.is_empty() {
        0.0
    } else {
        spreads_bps.sort_by(|a, b| a.total_cmp(b));
        let mid = spreads_bps.len() / 2;
        if spreads_bps.len().is_multiple_of(2) {
            0.5 * (spreads_bps[mid - 1] + spreads_bps[mid])
        } else {
            spreads_bps[mid]
        }
    };

    let realized_vol_ann_pct = if sample_mids.len() >= 2 {
        let t0 = sample_mids.first().unwrap().0;
        let t1 = sample_mids.last().unwrap().0;
        let elapsed_years = t1.saturating_sub(t0) as f64 / (365.0 * 86_400.0 * 1e9);
        if elapsed_years > 0.0 {
            let mut sum_r2 = 0.0;
            for w in sample_mids.windows(2) {
                let m0 = w[0].1;
                let m1 = w[1].1;
                if m0 > 0.0 && m1 > 0.0 {
                    let r = (m1 / m0).ln();
                    sum_r2 += r * r;
                }
            }
            (sum_r2 / elapsed_years).sqrt() * 100.0
        } else {
            0.0
        }
    } else {
        0.0
    };

    CaptureSummary {
        events: events.len(),
        duration_s,
        trades,
        book_deltas,
        snapshots,
        mean_spread_bps,
        median_spread_bps,
        realized_vol_ann_pct,
    }
}

#[derive(Eq, PartialEq)]
enum InflightPayload {
    OrderArrive(OrderRequest),
    CancelArrive(ClOrdId),
}

struct InflightAction {
    ts_ns: u64,
    seq: u64,
    payload: InflightPayload,
}

impl Eq for InflightAction {}
impl PartialEq for InflightAction {
    fn eq(&self, other: &Self) -> bool {
        self.ts_ns == other.ts_ns && self.seq == other.seq
    }
}
impl Ord for InflightAction {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.ts_ns, self.seq).cmp(&(other.ts_ns, other.seq))
    }
}
impl PartialOrd for InflightAction {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Builds the default strategy instance for a given [`StrategyId`].
pub fn make_strategy(id: StrategyId) -> Box<dyn LiveStrategy> {
    match id {
        StrategyId::OfiMicro => Box::new(OfiMicroStrategy::new()),
        StrategyId::AvellanedaStoikov => Box::new(AvellanedaStoikovStrategy::new()),
        StrategyId::IchimokuGex => Box::new(IchimokuRegimeStrategy::new()),
        StrategyId::Black76GammaScalp => Box::new(Black76GammaScalpStrategy::new()),
        StrategyId::KalmanOu => Box::new(KalmanOuStrategy::new()),
    }
}

#[inline]
fn research_risk_config() -> RiskConfig {
    RiskConfig {
        max_order_qty: 500_000,
        max_position: 2_000_000,
        max_order_notional: i128::MAX / 4,
        max_position_notional: i128::MAX / 4,
        max_mid_deviation_bps: 500,
        rate_limit_per_sec: 10_000,
        rate_limit_burst: 5_000,
    }
}

#[inline]
fn book_mid_usd(book: &FlatBook<5>, p_scale: f64) -> Option<f64> {
    let (bb, ba) = (book.best_bid()?, book.best_ask()?);
    Some((bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn record_fills(
    fills_buf: &mut Vec<FillEvent>,
    oms: &mut Oms,
    stats: &mut StatsEngine,
    markout: &mut MarkoutTracker,
    exch_book: &FlatBook<5>,
    p_scale: f64,
    q_scale: f64,
) {
    let mid_opt = book_mid_usd(exch_book, p_scale);
    for f in fills_buf.drain(..) {
        if oms
            .on_fill(f.cl_ord_id, f.price, f.qty, f.ts_ns, f.is_maker)
            .is_ok()
        {
            let fill_px = (f.price.0 as f64) / p_scale;
            let qty = (f.qty.0 as f64) / q_scale;
            let fee_bps = if f.is_maker {
                stats.fees.maker_bps
            } else {
                stats.fees.taker_bps
            };
            stats.on_fill(f.side, fill_px, qty, f.is_maker);
            let mid_at_fill = mid_opt.unwrap_or(fill_px);
            markout.on_fill(
                f.ts_ns,
                f.side,
                fill_px,
                mid_at_fill,
                qty,
                f.is_maker,
                fee_bps,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn build_snapshot(
    book: &FlatBook<5>,
    trade: Option<(Side, i64, i64)>,
    atm_iv: f64,
    gex_long_gamma: bool,
    pdec: u8,
    qdec: u8,
    p_scale: f64,
    now_ns: u64,
) -> Option<MarketSnapshot> {
    let (bb, ba) = (book.best_bid()?, book.best_ask()?);
    let mid_usd = (bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale;
    let micro_usd = book
        .microprice_scaled()
        .map(|m| (m as f64) / (1_000_000.0 * p_scale))
        .unwrap_or(mid_usd);
    Some(MarketSnapshot {
        ts_ns: now_ns,
        best_bid: bb.price.0,
        best_ask: ba.price.0,
        best_bid_qty: bb.qty.0,
        best_ask_qty: ba.qty.0,
        mid_usd,
        micro_usd,
        obi_ppm: book.top_k_obi_ppm(),
        last_trade_px: trade.map(|t| t.1),
        last_trade_qty: trade.map(|t| t.2).unwrap_or(0),
        last_trade_is_buy: trade.map(|t| t.0 == Side::Bid).unwrap_or(true),
        atm_iv,
        gex_long_gamma,
        pdec,
        qdec,
    })
}

/// Executes a single strategy through the dual-book latency-aware research simulator.
///
/// Uses a 3-way monotonic event merge over `&[NormalizedEvent]` (zero event cloning):
/// - Phase 0 (`exch_idx` at `t`): exchange book updates, queue fills, and markout clock.
/// - Phase 1 (`inflight` heap at `t_submit + Δ_ord`): delayed order/cancel arrivals vs `exch_book`.
/// - Phase 2 (`strat_idx` at `t + Δ_md`): strategy observes delayed book and submits actions.
pub fn run_single_strategy(
    mut strategy: Box<dyn LiveStrategy>,
    label: String,
    events: &[NormalizedEvent],
    cfg: &ResearchConfig,
) -> StrategyRunReport {
    let id = strategy.id();
    let p_scale = 10f64.powi(i32::from(cfg.price_decimals));
    let q_scale = 10f64.powi(i32::from(cfg.qty_decimals));
    let bar_every = cfg.bar_every_ticks.max(1);
    let has_batch_flags = events
        .iter()
        .any(|e| e.kind == EventKind::BookDelta && e.is_last_in_batch());

    let mut exch_book = FlatBook::<5>::with_window(32_768);
    let mut exch_bids = Vec::with_capacity(128);
    let mut exch_asks = Vec::with_capacity(128);
    let mut strat_book = (cfg.md_latency_ns > 0).then(|| FlatBook::<5>::with_window(32_768));
    let mut strat_bids = Vec::with_capacity(128);
    let mut strat_asks = Vec::with_capacity(128);

    let mut oms = Oms::new(1024, research_risk_config());
    let mut fill_sim = QueueFillSim::with_capacity(32);
    let kill_switch = KillSwitch::new();
    let mut stats = StatsEngine::new_unbounded(cfg.fees, cfg.horizon_bars, 1.0);
    let mut markout = MarkoutTracker::new(DEFAULT_MARKOUT_HORIZONS_NS);

    let mut inflight: BinaryHeap<Reverse<InflightAction>> = BinaryHeap::new();
    let mut next_inflight_seq = 0u64;
    let mut actions_buf = Vec::with_capacity(16);
    let mut fills_buf = Vec::with_capacity(16);

    let t_end = events.iter().fold(0u64, |acc, e| e.ts_recv_ns.max(acc));
    let mut exch_idx = 0usize;
    let mut strat_idx = 0usize;
    let mut exch_last_ts = 0u64;
    let mut strat_last_ts = 0u64;
    let mut delta_step_counter = 0u64;
    let mut bar_tick_div = 0u64;
    let mut bar_ts_ns = Vec::new();
    let mut bar_event_idx = Vec::new();

    if !events.is_empty() {
        loop {
            let next_exch = events.get(exch_idx).map(|e| e.ts_recv_ns.max(exch_last_ts));
            let next_inflight = inflight.peek().map(|r| r.0.ts_ns);
            let next_strat = events
                .get(strat_idx)
                .map(|e| e.ts_recv_ns.max(strat_last_ts).saturating_add(cfg.md_latency_ns));

            let best = if cfg.md_latency_ns == 0 {
                [
                    next_exch.map(|t| (t, exch_idx, 0u8)),
                    next_inflight.map(|t| (t, usize::MAX, 1u8)),
                    next_strat.map(|t| (t, strat_idx, 2u8)),
                ]
                .into_iter()
                .flatten()
                .min()
                .map(|(t, _, p)| (t, p))
            } else {
                [
                    next_exch.map(|t| (t, 0u8)),
                    next_inflight.map(|t| (t, 1u8)),
                    next_strat.map(|t| (t, 2u8)),
                ]
                .into_iter()
                .flatten()
                .min()
            };

            let Some((now_ns, phase)) = best else {
                break;
            };
            if now_ns > t_end {
                break;
            }

        match phase {
            0 => {
                let ev = &events[exch_idx];
                exch_idx += 1;
                exch_last_ts = now_ns;
                match ev.kind {
                    EventKind::BookReset => {
                        exch_book.clear();
                        exch_bids.clear();
                        exch_asks.clear();
                    }
                    EventKind::SnapshotLevel => match ev.side {
                        Side::Bid => exch_bids.push((ev.price, ev.qty)),
                        Side::Ask => exch_asks.push((ev.price, ev.qty)),
                    },
                    EventKind::SnapshotEnd => {
                        if exch_book.apply_snapshot(&exch_bids, &exch_asks, ev.seq).is_err() {
                            exch_book.clear();
                        }
                        exch_bids.clear();
                        exch_asks.clear();
                        if let Some(mid) = book_mid_usd(&exch_book, p_scale) {
                            markout.on_mid(now_ns, mid);
                        }
                    }
                    EventKind::BookDelta => {
                        fill_sim.on_book_delta(ev.side, ev.price, ev.qty);
                        if has_batch_flags {
                            match ev.side {
                                Side::Bid => exch_bids.push((ev.price, ev.qty)),
                                Side::Ask => exch_asks.push((ev.price, ev.qty)),
                            }
                            if ev.is_last_in_batch() {
                                if exch_book.apply_batch(&exch_bids, &exch_asks).is_ok() {
                                    exch_book.set_last_update_id(ev.seq);
                                } else {
                                    exch_book.clear();
                                }
                                exch_bids.clear();
                                exch_asks.clear();
                                if let Some(mid) = book_mid_usd(&exch_book, p_scale) {
                                    markout.on_mid(now_ns, mid);
                                }
                            }
                        } else {
                            let _ = exch_book.apply_delta(ev.side, ev.price, ev.qty);
                            if let Some(mid) = book_mid_usd(&exch_book, p_scale) {
                                markout.on_mid(now_ns, mid);
                            }
                        }
                    }
                    EventKind::Trade => {
                        fills_buf.clear();
                        fill_sim.on_trade(ev.price, ev.qty, now_ns, &mut fills_buf);
                        record_fills(
                            &mut fills_buf,
                            &mut oms,
                            &mut stats,
                            &mut markout,
                            &exch_book,
                            p_scale,
                            q_scale,
                        );
                        if let Some(mid) = book_mid_usd(&exch_book, p_scale) {
                            markout.on_mid(now_ns, mid);
                        }
                    }
                    EventKind::Heartbeat => {}
                }
            }
            1 => {
                let Some(Reverse(item)) = inflight.pop() else {
                    continue;
                };
                match item.payload {
                    InflightPayload::OrderArrive(req) => {
                        if oms.on_ack(req.cl_ord_id).is_ok() {
                            fills_buf.clear();
                            fill_sim.on_order_arrived(&req, &exch_book, item.ts_ns, &mut fills_buf);
                            record_fills(
                                &mut fills_buf,
                                &mut oms,
                                &mut stats,
                                &mut markout,
                                &exch_book,
                                p_scale,
                                q_scale,
                            );
                        }
                    }
                    InflightPayload::CancelArrive(cid) => {
                        fill_sim.cancel_order(cid);
                        let _ = oms.on_cancel(cid);
                    }
                }
            }
            _ => {
                let ev_idx = strat_idx;
                let ev = &events[strat_idx];
                strat_idx += 1;
                strat_last_ts = ev.ts_recv_ns.max(strat_last_ts);

                let mut trade_for_step: Option<(Side, i64, i64)> = None;
                let mut should_step = false;

                if let Some(sbook) = strat_book.as_mut() {
                    match ev.kind {
                        EventKind::BookReset => {
                            sbook.clear();
                            strat_bids.clear();
                            strat_asks.clear();
                        }
                        EventKind::SnapshotLevel => match ev.side {
                            Side::Bid => strat_bids.push((ev.price, ev.qty)),
                            Side::Ask => strat_asks.push((ev.price, ev.qty)),
                        },
                        EventKind::SnapshotEnd => {
                            if sbook.apply_snapshot(&strat_bids, &strat_asks, ev.seq).is_err() {
                                sbook.clear();
                            }
                            strat_bids.clear();
                            strat_asks.clear();
                        }
                        EventKind::BookDelta => {
                            if has_batch_flags {
                                match ev.side {
                                    Side::Bid => strat_bids.push((ev.price, ev.qty)),
                                    Side::Ask => strat_asks.push((ev.price, ev.qty)),
                                }
                                if ev.is_last_in_batch() {
                                    if sbook.apply_batch(&strat_bids, &strat_asks).is_ok() {
                                        sbook.set_last_update_id(ev.seq);
                                    } else {
                                        sbook.clear();
                                    }
                                    strat_bids.clear();
                                    strat_asks.clear();
                                    should_step = true;
                                }
                            } else {
                                let _ = sbook.apply_delta(ev.side, ev.price, ev.qty);
                                delta_step_counter += 1;
                                if delta_step_counter.is_multiple_of(4) {
                                    should_step = true;
                                }
                            }
                        }
                        EventKind::Trade => {
                            trade_for_step = Some((ev.side, ev.price.0, ev.qty.0));
                            should_step = true;
                        }
                        EventKind::Heartbeat => {}
                    }
                } else {
                    match ev.kind {
                        EventKind::BookDelta => {
                            if has_batch_flags {
                                if ev.is_last_in_batch() {
                                    should_step = true;
                                }
                            } else {
                                delta_step_counter += 1;
                                if delta_step_counter.is_multiple_of(4) {
                                    should_step = true;
                                }
                            }
                        }
                        EventKind::Trade => {
                            trade_for_step = Some((ev.side, ev.price.0, ev.qty.0));
                            should_step = true;
                        }
                        _ => {}
                    }
                }

                if !should_step {
                    continue;
                }

                let view_book = strat_book.as_ref().unwrap_or(&exch_book);
                let Some(snap) = build_snapshot(
                    view_book,
                    trade_for_step,
                    cfg.atm_iv,
                    cfg.gex_long_gamma,
                    cfg.price_decimals,
                    cfg.qty_decimals,
                    p_scale,
                    now_ns,
                ) else {
                    continue;
                };
                let view_mid_x2 = view_book.mid_price_x2();

                actions_buf.clear();
                let sig = strategy.on_tick(&snap, &oms, &mut actions_buf);

                for act in actions_buf.drain(..) {
                    match act {
                        StrategyAction::Cancel(cid) => {
                            if cfg.order_latency_ns == 0 {
                                fill_sim.cancel_order(cid);
                                let _ = oms.on_cancel(cid);
                            } else {
                                inflight.push(Reverse(InflightAction {
                                    ts_ns: now_ns.saturating_add(cfg.order_latency_ns),
                                    seq: next_inflight_seq,
                                    payload: InflightPayload::CancelArrive(cid),
                                }));
                                next_inflight_seq += 1;
                            }
                        }
                        StrategyAction::Submit(req) => {
                            if oms
                                .submit_order(req, view_mid_x2, &kill_switch, now_ns)
                                .is_ok()
                            {
                                if cfg.order_latency_ns == 0 {
                                    if oms.on_ack(req.cl_ord_id).is_ok() {
                                        fills_buf.clear();
                                        fill_sim.on_order_arrived(
                                            &req,
                                            &exch_book,
                                            now_ns,
                                            &mut fills_buf,
                                        );
                                        record_fills(
                                            &mut fills_buf,
                                            &mut oms,
                                            &mut stats,
                                            &mut markout,
                                            &exch_book,
                                            p_scale,
                                            q_scale,
                                        );
                                    }
                                } else {
                                    inflight.push(Reverse(InflightAction {
                                        ts_ns: now_ns.saturating_add(cfg.order_latency_ns),
                                        seq: next_inflight_seq,
                                        payload: InflightPayload::OrderArrive(req),
                                    }));
                                    next_inflight_seq += 1;
                                }
                            }
                        }
                    }
                }

                bar_tick_div = bar_tick_div.wrapping_add(1);
                if bar_tick_div.is_multiple_of(bar_every)
                    && let Some(exch_mid) = book_mid_usd(&exch_book, p_scale)
                {
                    let extra = strategy.extra_mtm_pnl();
                    stats.on_bar(exch_mid, sig, extra);
                    bar_ts_ns.push(now_ns);
                    bar_event_idx.push(ev_idx);
                }
            }
        }
    }
    }

    if let (Some(&t0), Some(&t1)) = (bar_ts_ns.first(), bar_ts_ns.last())
        && bar_ts_ns.len() >= 2
        && t1 > t0
    {
        let elapsed_secs = (t1 - t0) as f64 / 1e9;
        stats.bar_secs = (elapsed_secs / (bar_ts_ns.len() - 1) as f64).max(0.05);
    }

    let bar_returns: Vec<f64> = stats.bar_returns().iter().copied().collect();
    let stats_snap = stats.snapshot(0.0);
    let markout_summary = markout.summary();

    StrategyRunReport {
        id,
        label,
        stats: stats_snap,
        markout: markout_summary,
        bar_returns,
        bar_ts_ns,
        bar_event_idx,
    }
}

/// Evaluates all 5 strategies on `events` in deterministic `StrategyId::ALL` order.
pub fn run_markout_analysis(
    events: &[NormalizedEvent],
    cfg: &ResearchConfig,
) -> Vec<StrategyRunReport> {
    let ids = StrategyId::ALL;
    #[cfg(feature = "parallel")]
    {
        ids.par_iter()
            .map(|&id| run_single_strategy(make_strategy(id), id.label().to_owned(), events, cfg))
            .collect()
    }
    #[cfg(not(feature = "parallel"))]
    {
        ids.iter()
            .map(|&id| run_single_strategy(make_strategy(id), id.label().to_owned(), events, cfg))
            .collect()
    }
}

/// Sweeps symmetric `(Δ_md, Δ_ord) = (L µs, L µs)` across `latencies_us` for `strategy_ids`.
/// Results are collected in fixed `(strategy_ids order, latencies_us order)` for bit-identical
/// determinism regardless of thread scheduling.
pub fn run_latency_decay_sweep(
    events: &[NormalizedEvent],
    strategy_ids: &[StrategyId],
    latencies_us: &[u64],
    base_cfg: &ResearchConfig,
) -> Vec<LatencyDecaySeries> {
    let jobs: Vec<(usize, StrategyId, u64)> = strategy_ids
        .iter()
        .enumerate()
        .flat_map(|(s_idx, &id)| latencies_us.iter().map(move |&lat| (s_idx, id, lat)))
        .collect();

    let eval_job = |(_s_idx, id, lat_us): &(usize, StrategyId, u64)| -> LatencyDecayRow {
        let lat_ns = lat_us.saturating_mul(1_000);
        let cfg = ResearchConfig {
            md_latency_ns: lat_ns,
            order_latency_ns: lat_ns,
            ..*base_cfg
        };
        let rep = run_single_strategy(make_strategy(*id), id.label().to_owned(), events, &cfg);
        let h_1s = &rep.markout.all.horizons[1];
        let adv_sel_1s_bps = (h_1s.resolved_fills > 0).then_some(h_1s.adverse_selection_bps);
        LatencyDecayRow {
            latency_us: *lat_us,
            fills: rep.stats.fills,
            maker_pct: rep.stats.maker_pct,
            gross_pnl_usd: rep.stats.gross_pnl_usd,
            net_pnl_usd: rep.stats.net_pnl_usd,
            spread_capture_bps: rep.markout.all.all_fills_spread_capture_bps,
            adv_sel_1s_bps,
            ic: rep.stats.ic,
            nw_t: rep.stats.nw_t_stat,
            sr_1d: rep.stats.sr_1d,
        }
    };

    #[cfg(feature = "parallel")]
    let rows: Vec<LatencyDecayRow> = jobs.par_iter().map(eval_job).collect();
    #[cfg(not(feature = "parallel"))]
    let rows: Vec<LatencyDecayRow> = jobs.iter().map(eval_job).collect();

    let n_lat = latencies_us.len();
    strategy_ids
        .iter()
        .enumerate()
        .map(|(s_idx, &id)| {
            let start = s_idx * n_lat;
            LatencyDecaySeries {
                id,
                label: id.label().to_owned(),
                rows: rows[start..start + n_lat].to_vec(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lob_core::{FLAG_LAST_IN_BATCH, Price, Qty, SymbolId, Venue};
    use lob_replay::RkyvZstdReader;
    use std::io::Cursor;

    fn load_sample_capture() -> Vec<NormalizedEvent> {
        let bytes = include_bytes!("../../ui-gpui/assets/sample_capture.lobe");
        let reader = RkyvZstdReader::new(Cursor::new(bytes.as_slice())).expect("open sample");
        reader.collect::<Result<Vec<_>, _>>().expect("decode sample")
    }

    #[test]
    fn sample_capture_markout_and_latency_decay_are_bit_deterministic() {
        let events = load_sample_capture();
        let cfg = ResearchConfig::default();

        let r1 = run_markout_analysis(&events, &cfg);
        let r2 = run_markout_analysis(&events, &cfg);
        assert_eq!(r1.len(), 5);
        for (a, b) in r1.iter().zip(r2.iter()) {
            assert_eq!(a.id, b.id);
            assert_eq!(a.stats.fills, b.stats.fills);
            assert_eq!(a.stats.net_pnl_usd.to_bits(), b.stats.net_pnl_usd.to_bits());
            assert_eq!(
                a.markout.all.all_fills_spread_capture_usd.to_bits(),
                b.markout.all.all_fills_spread_capture_usd.to_bits()
            );
            for h in 0..4 {
                assert_eq!(
                    a.markout.all.horizons[h].adverse_selection_usd.to_bits(),
                    b.markout.all.horizons[h].adverse_selection_usd.to_bits()
                );
                assert_eq!(
                    a.markout.all.horizons[h].markout_pnl_usd.to_bits(),
                    b.markout.all.horizons[h].markout_pnl_usd.to_bits()
                );
            }
        }

        let total_fills: u64 = r1.iter().map(|r| r.stats.fills).sum();
        assert!(total_fills > 0, "expected fills across sample_capture.lobe");

        let lats = [0u64, 500, 5_000];
        let d1 = run_latency_decay_sweep(&events, &StrategyId::ALL, &lats, &cfg);
        let d2 = run_latency_decay_sweep(&events, &StrategyId::ALL, &lats, &cfg);
        for (s1, s2) in d1.iter().zip(d2.iter()) {
            assert_eq!(s1.id, s2.id);
            assert_eq!(s1.rows.len(), lats.len());
            for (row1, row2) in s1.rows.iter().zip(s2.rows.iter()) {
                assert_eq!(row1.latency_us, row2.latency_us);
                assert_eq!(row1.fills, row2.fills);
                assert_eq!(row1.gross_pnl_usd.to_bits(), row2.gross_pnl_usd.to_bits());
                assert_eq!(row1.net_pnl_usd.to_bits(), row2.net_pnl_usd.to_bits());
                assert_eq!(
                    row1.spread_capture_bps.to_bits(),
                    row2.spread_capture_bps.to_bits()
                );
                assert_eq!(
                    row1.adv_sel_1s_bps.map(f64::to_bits),
                    row2.adv_sel_1s_bps.map(f64::to_bits)
                );
                assert_eq!(row1.ic.map(f64::to_bits), row2.ic.map(f64::to_bits));
                assert_eq!(row1.nw_t.map(f64::to_bits), row2.nw_t.map(f64::to_bits));
                assert_eq!(row1.sr_1d.map(f64::to_bits), row2.sr_1d.map(f64::to_bits));
            }
        }
    }

    #[test]
    fn higher_latency_suffers_stale_cancel_pick_off() {
        /// Minimal maker that posts a passive bid at t=0 and cancels as soon as it sees bid drop.
        struct CancelOnDropMaker {
            cid: Option<ClOrdId>,
            canceled: bool,
        }
        impl LiveStrategy for CancelOnDropMaker {
            fn id(&self) -> StrategyId {
                StrategyId::AvellanedaStoikov
            }
            fn on_tick(
                &mut self,
                snap: &MarketSnapshot,
                _oms: &Oms,
                out: &mut Vec<StrategyAction>,
            ) -> f64 {
                match self.cid {
                    None => {
                        let id = ClOrdId(1);
                        self.cid = Some(id);
                        out.push(StrategyAction::Submit(OrderRequest {
                            cl_ord_id: id,
                            symbol_id: SymbolId(1),
                            side: Side::Bid,
                            price: Price(100_000),
                            qty: Qty(100),
                        }));
                    }
                    Some(id) if !self.canceled && snap.best_bid < 100_000 => {
                        self.canceled = true;
                        out.push(StrategyAction::Cancel(id));
                    }
                    Some(_) => {}
                }
                0.0
            }
            fn reset(&mut self) {
                self.cid = None;
                self.canceled = false;
            }
        }

        let mk = |kind, ts_ns, seq, side, price, qty, flags| NormalizedEvent {
            ts_exchange_ns: ts_ns,
            ts_recv_ns: ts_ns,
            seq,
            prev_seq: seq.saturating_sub(1),
            price: Price(price),
            qty: Qty(qty),
            symbol_id: SymbolId(1),
            kind,
            side,
            venue: Venue::BinanceUsdm,
            flags,
            _pad: [0u8; 8],
        };

        // Post at t=1ms (both fast and 5ms-latency orders rest before drop at t=15ms).
        let events = vec![
            mk(EventKind::SnapshotLevel, 0, 1, Side::Bid, 100_000, 100, 0),
            mk(EventKind::SnapshotLevel, 0, 1, Side::Ask, 100_010, 100, 0),
            mk(EventKind::SnapshotEnd, 0, 1, Side::Bid, 0, 0, FLAG_LAST_IN_BATCH),
            mk(EventKind::BookDelta, 1_000_000, 2, Side::Bid, 100_000, 100, FLAG_LAST_IN_BATCH),
            // Drop at t=15ms (both orders are already resting).
            mk(EventKind::BookDelta, 15_000_000, 3, Side::Bid, 100_000, 0, 0),
            mk(EventKind::BookDelta, 15_000_000, 3, Side::Bid, 99_980, 100, 0),
            mk(EventKind::BookDelta, 15_000_000, 3, Side::Ask, 100_010, 0, 0),
            mk(EventKind::BookDelta, 15_000_000, 3, Side::Ask, 99_990, 100, FLAG_LAST_IN_BATCH),
            // Toxic sweep at t=16ms (fast canceled at 15ms; slow cancel won't arrive until 25ms).
            mk(EventKind::Trade, 16_000_000, 4, Side::Ask, 99_980, 200, 0),
        ];

        let cfg_fast = ResearchConfig {
            md_latency_ns: 0,
            order_latency_ns: 0,
            ..ResearchConfig::default()
        };
        let cfg_slow = ResearchConfig {
            md_latency_ns: 5_000_000,
            order_latency_ns: 5_000_000,
            ..ResearchConfig::default()
        };

        let fast = run_single_strategy(
            Box::new(CancelOnDropMaker { cid: None, canceled: false }),
            "fast".to_owned(),
            &events,
            &cfg_fast,
        );
        let slow = run_single_strategy(
            Box::new(CancelOnDropMaker { cid: None, canceled: false }),
            "slow".to_owned(),
            &events,
            &cfg_slow,
        );
        assert_eq!(fast.stats.fills, 0, "zero-latency maker must avoid toxic sweep");
        assert_eq!(slow.stats.fills, 1, "5ms-latency maker must get picked off");
    }

    #[test]
    fn no_phantom_fills_or_bars_after_capture_end() {
        let events = load_sample_capture();
        let t_end = events.iter().fold(0u64, |acc, e| e.ts_recv_ns.max(acc));
        let cfg = ResearchConfig {
            md_latency_ns: 50_000_000,
            order_latency_ns: 50_000_000,
            ..ResearchConfig::default()
        };
        let reports = run_markout_analysis(&events, &cfg);
        for rep in &reports {
            assert!(
                rep.bar_ts_ns.iter().all(|&ts| ts <= t_end),
                "{} emitted bar past t_end",
                rep.label
            );
        }
    }
}
