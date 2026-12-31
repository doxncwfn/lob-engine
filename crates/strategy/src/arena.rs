use crate::stats::{FeeModel, StatsEngine, StatsSnapshot, expected_max_sr_benchmark};
use crate::strategies::{
    AvellanedaStoikovStrategy, Black76GammaScalpStrategy, BottleneckProbe, IchimokuRegimeStrategy,
    ItoAttribution, KalmanOuStrategy, LiveStrategy, MarketSnapshot, OfiMicroStrategy, StrategyId,
    run_bottleneck_probe,
};
use lob_book::{BookLevel, FlatBook, L2Book};
use lob_core::{EventKind, NormalizedEvent, Price, Qty, Side};
use lob_oms::{FillEvent, KillSwitch, Oms, RiskConfig};
use lob_replay::{QueueFillSim, StrategyAction};

struct Lane {
    strategy: Box<dyn LiveStrategy>,
    oms: Oms,
    fill_sim: QueueFillSim,
    kill_switch: KillSwitch,
    stats: StatsEngine,
    enabled: bool,
    last_signal: f64,
    last_compute_ns: u64,
    ewma_compute_ns: f64,
    max_compute_ns: u64,
    ticks: u64,
    actions_buf: Vec<StrategyAction>,
    fills_buf: Vec<FillEvent>,
}

impl Lane {
    fn new(strategy: Box<dyn LiveStrategy>, fees: FeeModel, horizon_bars: usize) -> Self {
        let risk = RiskConfig {
            max_order_qty: 500_000,
            max_position: 2_000_000,
            max_order_notional: i128::MAX / 4,
            max_position_notional: i128::MAX / 4,
            max_mid_deviation_bps: 500,
            rate_limit_per_sec: 10_000,
            rate_limit_burst: 5_000,
        };
        Self {
            strategy,
            oms: Oms::new(64, risk),
            fill_sim: QueueFillSim::with_capacity(32),
            kill_switch: KillSwitch::new(),
            stats: StatsEngine::new(fees, horizon_bars, 1.0),
            enabled: true,
            last_signal: 0.0,
            last_compute_ns: 0,
            ewma_compute_ns: 0.0,
            max_compute_ns: 0,
            ticks: 0,
            actions_buf: Vec::with_capacity(16),
            fills_buf: Vec::with_capacity(16),
        }
    }

    fn reset(&mut self) {
        self.strategy.reset();
        let fees = self.stats.fees;
        let h = self.stats.horizon_bars;
        let bs = self.stats.bar_secs;
        self.oms = Oms::new(64, *self.oms.risk_config());
        self.fill_sim = QueueFillSim::with_capacity(32);
        self.stats = StatsEngine::new(fees, h, bs);
        self.last_signal = 0.0;
        self.last_compute_ns = 0;
        self.ewma_compute_ns = 0.0;
        self.max_compute_ns = 0;
        self.ticks = 0;
        self.actions_buf.clear();
        self.fills_buf.clear();
    }
}

#[derive(Clone, Debug)]
pub struct LaneSnapshot {
    pub id: StrategyId,
    pub enabled: bool,
    pub last_signal: f64,
    pub last_compute_ns: u64,
    pub ewma_compute_ns: f64,
    pub max_compute_ns: u64,
    pub ticks: u64,
    pub ito: Option<ItoAttribution>,
    pub stats: StatsSnapshot,
}

#[derive(Clone, Debug)]
pub struct ArenaSnapshot {
    pub lanes: Vec<LaneSnapshot>,
    pub sr_benchmark: f64,
    pub probe_last_ns: u64,
    pub probe: BottleneckProbe,
}

/// Runs all 5 strategies simultaneously on the exact same L2/trade stream with isolated
/// `Oms`, `QueueFillSim`, `StatsEngine`, and per-lane latency tracking.
pub struct StrategyArena {
    lanes: Vec<Lane>,
    pub probe: BottleneckProbe,
    pub probe_last_ns: u64,
    bar_tick_div: u64,
    bar_every_ticks: u64,
}

impl Default for StrategyArena {
    fn default() -> Self {
        Self::new(FeeModel::default(), 10)
    }
}

impl StrategyArena {
    pub fn new(fees: FeeModel, horizon_bars: usize) -> Self {
        let lanes = vec![
            Lane::new(Box::new(OfiMicroStrategy::new()), fees, horizon_bars),
            Lane::new(Box::new(AvellanedaStoikovStrategy::new()), fees, horizon_bars),
            Lane::new(Box::new(IchimokuRegimeStrategy::new()), fees, horizon_bars),
            Lane::new(Box::new(Black76GammaScalpStrategy::new()), fees, horizon_bars),
            Lane::new(Box::new(KalmanOuStrategy::new()), fees, horizon_bars),
        ];
        Self {
            lanes,
            probe: BottleneckProbe::Off,
            probe_last_ns: 0,
            bar_tick_div: 0,
            bar_every_ticks: 4,
        }
    }

    pub fn set_enabled(&mut self, idx: usize, enabled: bool) {
        if let Some(lane) = self.lanes.get_mut(idx) {
            lane.enabled = enabled;
        }
    }

    pub fn is_enabled(&self, idx: usize) -> bool {
        self.lanes.get(idx).map(|l| l.enabled).unwrap_or(false)
    }

    pub fn set_fees(&mut self, fees: FeeModel) {
        for lane in &mut self.lanes {
            lane.stats.fees = fees;
        }
    }

    pub fn set_horizon(&mut self, horizon_bars: usize) {
        for lane in &mut self.lanes {
            lane.stats.horizon_bars = horizon_bars.max(1);
        }
    }

    pub fn set_bar_secs(&mut self, bar_secs: f64) {
        let bs = bar_secs.max(0.05);
        for lane in &mut self.lanes {
            lane.stats.bar_secs = bs;
        }
    }

    pub fn reset(&mut self) {
        for lane in &mut self.lanes {
            lane.reset();
        }
        self.probe_last_ns = 0;
        self.bar_tick_div = 0;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_step(
        &mut self,
        book: &dyn L2Book,
        trade: Option<(Side, i64, i64)>,
        atm_iv: f64,
        gex_long_gamma: bool,
        pdec: u8,
        qdec: u8,
        now_ns: u64,
        clock_ns: impl Fn() -> u64,
    ) {
        let trades = trade.into_iter().collect::<Vec<_>>();
        self.on_step_trades(book, &trades, atm_iv, gex_long_gamma, pdec, qdec, now_ns, clock_ns);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_step_trades(
        &mut self,
        book: &dyn L2Book,
        trades: &[(Side, i64, i64)],
        atm_iv: f64,
        gex_long_gamma: bool,
        pdec: u8,
        qdec: u8,
        now_ns: u64,
        clock_ns: impl Fn() -> u64,
    ) {
        let (Some(bb), Some(ba)) = (book.best_bid(), book.best_ask()) else {
            return;
        };
        let trade = trades.last().copied();
        let p_scale = 10f64.powi(i32::from(pdec));
        let q_scale = 10f64.powi(i32::from(qdec));
        let mid_x2 = book.mid_price_x2();
        let mid_usd = (bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale;
        let micro_usd = book
            .microprice_scaled()
            .map(|m| (m as f64) / (1_000_000.0 * p_scale))
            .unwrap_or(mid_usd);

        let mut bid_buf = [BookLevel::default(); 5];
        let mut ask_buf = [BookLevel::default(); 5];
        let nb = book.top_k_levels(Side::Bid, &mut bid_buf);
        let na = book.top_k_levels(Side::Ask, &mut ask_buf);
        let mut top_bids = [(0i64, 0i64); 5];
        let mut top_asks = [(0i64, 0i64); 5];
        for (i, lvl) in bid_buf.iter().take(nb).enumerate() {
            top_bids[i] = (lvl.price.0, lvl.qty.0);
        }
        for (i, lvl) in ask_buf.iter().take(na).enumerate() {
            top_asks[i] = (lvl.price.0, lvl.qty.0);
        }

        let snap = MarketSnapshot {
            ts_ns: now_ns,
            best_bid: bb.price.0,
            best_ask: ba.price.0,
            best_bid_qty: bb.qty.0,
            best_ask_qty: ba.qty.0,
            top_bids,
            top_asks,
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
        };

        // Optional intentional bottleneck probe.
        if self.probe != BottleneckProbe::Off {
            let pt0 = clock_ns();
            let _ = std::hint::black_box(run_bottleneck_probe(
                self.probe,
                mid_usd,
                atm_iv,
                self.bar_tick_div,
            ));
            self.probe_last_ns = clock_ns().saturating_sub(pt0);
        } else {
            self.probe_last_ns = 0;
        }

        self.bar_tick_div = self.bar_tick_div.wrapping_add(1);
        let emit_bar = self.bar_tick_div.is_multiple_of(self.bar_every_ticks);

        for lane in &mut self.lanes {
            if !lane.enabled {
                continue;
            }
            // Feed only new trades (in FIFO order) into conservative queue fill sim.
            lane.fills_buf.clear();
            for &(_side, px, qty) in trades {
                lane.fill_sim
                    .on_trade(Price(px), Qty(qty), now_ns, &mut lane.fills_buf);
            }
            lane.fill_sim.on_book_delta(Side::Bid, bb.price, bb.qty);
            lane.fill_sim.on_book_delta(Side::Ask, ba.price, ba.qty);

            for f in lane.fills_buf.drain(..) {
                if lane
                    .oms
                    .on_fill(f.cl_ord_id, f.price, f.qty, f.ts_ns, f.is_maker)
                    .is_ok()
                {
                    lane.stats.on_fill(
                        f.side,
                        (f.price.0 as f64) / p_scale,
                        (f.qty.0 as f64) / q_scale,
                        f.is_maker,
                    );
                }
            }

            // Timed strategy evaluation.
            lane.actions_buf.clear();
            let t0 = clock_ns();
            let sig = lane
                .strategy
                .on_tick(&snap, &lane.oms, &mut lane.actions_buf);
            let elapsed = clock_ns().saturating_sub(t0);
            lane.last_compute_ns = elapsed;
            lane.ewma_compute_ns = if lane.ticks == 0 {
                elapsed as f64
            } else {
                0.85 * lane.ewma_compute_ns + 0.15 * elapsed as f64
            };
            if elapsed > lane.max_compute_ns {
                lane.max_compute_ns = elapsed;
            }
            lane.last_signal = sig;
            lane.ticks = lane.ticks.saturating_add(1);

            for act in lane.actions_buf.drain(..) {
                match act {
                    StrategyAction::Cancel(id) => {
                        let _ = lane.oms.on_cancel(id);
                        lane.fill_sim.cancel_order(id);
                    }
                    StrategyAction::Submit(req) => {
                        if lane
                            .oms
                            .submit_order(req, mid_x2, &lane.kill_switch, now_ns)
                            .is_ok()
                        {
                            let _ = lane.oms.on_ack(req.cl_ord_id);
                            lane.fills_buf.clear();
                            lane.fill_sim
                                .on_order_arrived(&req, book, now_ns, &mut lane.fills_buf);
                            for f in lane.fills_buf.drain(..) {
                                if lane
                                    .oms
                                    .on_fill(f.cl_ord_id, f.price, f.qty, f.ts_ns, f.is_maker)
                                    .is_ok()
                                {
                                    lane.stats.on_fill(
                                        f.side,
                                        (f.price.0 as f64) / p_scale,
                                        (f.qty.0 as f64) / q_scale,
                                        f.is_maker,
                                    );
                                }
                            }
                        }
                    }
                }
            }

            if emit_bar {
                let extra = lane.strategy.extra_mtm_pnl();
                lane.stats.on_bar(mid_usd, sig, extra);
            }
        }
    }

    /// Deterministically fast-forwards a `.lobe` normalized event stream through all lanes.
    pub fn run_replay_events(
        &mut self,
        events: &[NormalizedEvent],
        pdec: u8,
        qdec: u8,
        atm_iv: f64,
        gex_long_gamma: bool,
    ) {
        self.reset();
        let mut book = FlatBook::<5>::with_window(32_768);
        let mut snap_bids = Vec::with_capacity(128);
        let mut snap_asks = Vec::with_capacity(128);
        let mut step_counter = 0u64;
        let mut first_step_ts: Option<u64> = None;
        let mut last_step_ts: u64 = 0;

        for ev in events {
            match ev.kind {
                EventKind::BookReset => {
                    book.clear();
                    snap_bids.clear();
                    snap_asks.clear();
                }
                EventKind::SnapshotLevel => match ev.side {
                    Side::Bid => snap_bids.push((ev.price, ev.qty)),
                    Side::Ask => snap_asks.push((ev.price, ev.qty)),
                },
                EventKind::SnapshotEnd => {
                    let _ = book.apply_snapshot(&snap_bids, &snap_asks, ev.seq);
                    snap_bids.clear();
                    snap_asks.clear();
                }
                EventKind::BookDelta => {
                    let _ = book.apply_delta(ev.side, ev.price, ev.qty);
                    step_counter += 1;
                    if step_counter.is_multiple_of(4) {
                        first_step_ts.get_or_insert(ev.ts_recv_ns);
                        last_step_ts = ev.ts_recv_ns;
                        self.on_step(
                            &book,
                            None,
                            atm_iv,
                            gex_long_gamma,
                            pdec,
                            qdec,
                            ev.ts_recv_ns,
                            || 0,
                        );
                    }
                }
                EventKind::Trade => {
                    first_step_ts.get_or_insert(ev.ts_recv_ns);
                    last_step_ts = ev.ts_recv_ns;
                    self.on_step(
                        &book,
                        Some((ev.side, ev.price.0, ev.qty.0)),
                        atm_iv,
                        gex_long_gamma,
                        pdec,
                        qdec,
                        ev.ts_recv_ns,
                        || 0,
                    );
                }
                EventKind::Heartbeat => {}
            }
        }

        if let Some(t0) = first_step_ts {
            let bars = self.lanes.iter().map(|l| l.stats.snapshot(0.0).bars).max().unwrap_or(0);
            if bars >= 2 && last_step_ts > t0 {
                let elapsed_secs = (last_step_ts - t0) as f64 / 1e9;
                self.set_bar_secs(elapsed_secs / (bars - 1) as f64);
            }
        }
    }

    pub fn snapshot(&self) -> ArenaSnapshot {
        let srs: Vec<f64> = self
            .lanes
            .iter()
            .filter(|l| l.enabled)
            .filter_map(|l| l.stats.sr_bar())
            .collect();
        let sr_var = if srs.len() >= 2 {
            let m = srs.iter().sum::<f64>() / srs.len() as f64;
            srs.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / (srs.len() as f64 - 1.0)
        } else {
            0.0
        };
        let sr_benchmark = expected_max_sr_benchmark(srs.len().max(1), sr_var);

        let lanes = self
            .lanes
            .iter()
            .map(|l| {
                let stats = l.stats.snapshot(sr_benchmark);
                let ito = l.strategy.ito_attribution().map(|mut a| {
                    a.hedge_pnl = stats.net_pnl_usd - a.option_mtm;
                    a
                });
                LaneSnapshot {
                    id: l.strategy.id(),
                    enabled: l.enabled,
                    last_signal: l.last_signal,
                    last_compute_ns: l.last_compute_ns,
                    ewma_compute_ns: l.ewma_compute_ns,
                    max_compute_ns: l.max_compute_ns,
                    ticks: l.ticks,
                    ito,
                    stats,
                }
            })
            .collect();

        ArenaSnapshot {
            lanes,
            sr_benchmark,
            probe_last_ns: self.probe_last_ns,
            probe: self.probe,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lob_core::{SymbolId, Venue};

    #[allow(clippy::too_many_arguments)]
    fn mk_ev(
        kind: EventKind,
        venue: Venue,
        symbol_id: SymbolId,
        side: Side,
        price: Price,
        qty: Qty,
        ts_exchange_ns: u64,
        ts_recv_ns: u64,
        seq: u64,
        flags: u8,
    ) -> NormalizedEvent {
        NormalizedEvent {
            ts_exchange_ns,
            ts_recv_ns,
            seq,
            prev_seq: seq.saturating_sub(1),
            price,
            qty,
            symbol_id,
            kind,
            side,
            venue,
            flags,
            _pad: [0u8; 8],
        }
    }

    fn make_synthetic_stream(n_steps: usize) -> Vec<NormalizedEvent> {
        let mut out = Vec::with_capacity(n_steps * 3 + 32);
        let mid0 = 9_500_000i64;
        for i in 1..=10i64 {
            out.push(mk_ev(
                EventKind::SnapshotLevel,
                Venue::BinanceUsdm,
                SymbolId(1),
                Side::Bid,
                Price(mid0 - i * 10),
                Qty(1_000),
                1,
                1,
                1,
                0,
            ));
            out.push(mk_ev(
                EventKind::SnapshotLevel,
                Venue::BinanceUsdm,
                SymbolId(1),
                Side::Ask,
                Price(mid0 + i * 10),
                Qty(1_000),
                1,
                1,
                1,
                0,
            ));
        }
        out.push(mk_ev(
            EventKind::SnapshotEnd,
            Venue::BinanceUsdm,
            SymbolId(1),
            Side::Bid,
            Price(0),
            Qty::ZERO,
            1,
            1,
            1,
            0,
        ));
        let mut mid = mid0;
        for i in 0..n_steps {
            let ts = (i as u64 + 1) * 100_000_000;
            let dir = if (i / 18) % 2 == 0 { 10 } else { -10 };
            let old_mid = mid;
            mid += dir;
            if dir > 0 {
                out.push(mk_ev(
                    EventKind::BookDelta,
                    Venue::BinanceUsdm,
                    SymbolId(1),
                    Side::Ask,
                    Price(old_mid + 10),
                    Qty::ZERO,
                    ts,
                    ts,
                    i as u64 + 2,
                    0,
                ));
                out.push(mk_ev(
                    EventKind::BookDelta,
                    Venue::BinanceUsdm,
                    SymbolId(1),
                    Side::Bid,
                    Price(mid - 10),
                    Qty(600 + (i as i64 % 5) * 200),
                    ts,
                    ts,
                    i as u64 + 2,
                    0,
                ));
                out.push(mk_ev(
                    EventKind::BookDelta,
                    Venue::BinanceUsdm,
                    SymbolId(1),
                    Side::Ask,
                    Price(mid + 10),
                    Qty(450 + (i as i64 % 7) * 150),
                    ts,
                    ts,
                    i as u64 + 2,
                    0,
                ));
            } else {
                out.push(mk_ev(
                    EventKind::BookDelta,
                    Venue::BinanceUsdm,
                    SymbolId(1),
                    Side::Bid,
                    Price(old_mid - 10),
                    Qty::ZERO,
                    ts,
                    ts,
                    i as u64 + 2,
                    0,
                ));
                out.push(mk_ev(
                    EventKind::BookDelta,
                    Venue::BinanceUsdm,
                    SymbolId(1),
                    Side::Ask,
                    Price(mid + 10),
                    Qty(600 + (i as i64 % 5) * 200),
                    ts,
                    ts,
                    i as u64 + 2,
                    0,
                ));
                out.push(mk_ev(
                    EventKind::BookDelta,
                    Venue::BinanceUsdm,
                    SymbolId(1),
                    Side::Bid,
                    Price(mid - 10),
                    Qty(450 + (i as i64 % 7) * 150),
                    ts,
                    ts,
                    i as u64 + 2,
                    0,
                ));
            }
            let is_buy = dir > 0;
            out.push(mk_ev(
                EventKind::Trade,
                Venue::BinanceUsdm,
                SymbolId(1),
                if is_buy { Side::Bid } else { Side::Ask },
                Price(if is_buy { mid + 10 } else { mid - 10 }),
                Qty(350),
                ts,
                ts,
                i as u64 + 2,
                0,
            ));
        }
        out
    }

    #[test]
    fn arena_replay_is_deterministic_across_runs() {
        let events = make_synthetic_stream(400);
        let mut a1 = StrategyArena::default();
        let mut a2 = StrategyArena::default();
        a1.run_replay_events(&events, 2, 3, 0.58, false);
        a2.run_replay_events(&events, 2, 3, 0.58, false);
        let s1 = a1.snapshot();
        let s2 = a2.snapshot();
        for (l1, l2) in s1.lanes.iter().zip(s2.lanes.iter()) {
            assert_eq!(l1.id, l2.id);
            assert_eq!(l1.stats.fills, l2.stats.fills);
            assert_eq!(l1.stats.net_pnl_usd.to_bits(), l2.stats.net_pnl_usd.to_bits());
            assert_eq!(l1.stats.bars, l2.stats.bars);
        }
    }

    #[test]
    fn all_five_strategies_generate_signals_and_fills_on_synthetic_stream() {
        let events = make_synthetic_stream(600);
        let mut arena = StrategyArena::default();
        arena.run_replay_events(&events, 2, 3, 0.58, false);
        let snap = arena.snapshot();
        assert_eq!(snap.lanes.len(), 5);
        for lane in &snap.lanes {
            assert!(lane.ticks > 100, "{} ticks={}", lane.id.label(), lane.ticks);
            assert!(
                lane.stats.bars >= 120,
                "{} bars={}",
                lane.id.label(),
                lane.stats.bars
            );
            assert!(
                lane.stats.net_pnl_usd.is_finite(),
                "{} NaN PnL",
                lane.id.label()
            );
            assert!(
                lane.stats.fills > 0,
                "{} had 0 fills",
                lane.id.label()
            );
        }
        let b76 = &snap.lanes[StrategyId::Black76GammaScalp.idx()];
        let ito = b76.ito.expect("ito attribution");
        assert!(ito.gamma_pnl >= 0.0);
        assert!(ito.theta_pnl <= 0.0);
        let ito_sum = ito.delta_pnl + ito.gamma_pnl + ito.theta_pnl + ito.vega_pnl;
        assert!(
            (ito_sum - ito.option_mtm).abs() < 1.0,
            "ito_sum={ito_sum} opt_mtm={}",
            ito.option_mtm
        );
    }

    #[test]
    fn empty_trades_do_not_fake_fill_and_as_skews_inventory() {
        let mut book = FlatBook::<5>::with_window(32_768);
        book.apply_snapshot(
            &[(Price(483_000), Qty(1_000))],
            &[(Price(483_020), Qty(1_000))],
            1,
        )
        .unwrap();
        let mut arena = StrategyArena::default();
        for i in 0..30u64 {
            arena.on_step_trades(&book, &[], 0.58, false, 1, 3, (i + 1) * 80_000_000, || 0);
        }
        let snap = arena.snapshot();
        for lane in &snap.lanes {
            assert_eq!(
                lane.stats.maker_fills,
                0,
                "{} fake-filled passive maker without trades",
                lane.id.label()
            );
        }

        // Verify Avellaneda-Stoikov skews bid/ask lower when holding long inventory.
        let mut strat = AvellanedaStoikovStrategy::new();
        let risk = RiskConfig {
            max_order_qty: 500_000,
            max_position: 2_000_000,
            max_order_notional: i128::MAX / 4,
            max_position_notional: i128::MAX / 4,
            max_mid_deviation_bps: 500,
            rate_limit_per_sec: 10_000,
            rate_limit_burst: 5_000,
        };
        let ks = KillSwitch::new();
        let mut oms_long = Oms::new(16, risk);
        let req = lob_oms::OrderRequest {
            cl_ord_id: lob_oms::ClOrdId(99),
            symbol_id: lob_core::SymbolId(1),
            side: Side::Bid,
            price: Price(483_000),
            qty: Qty(2_000),
        };
        oms_long.submit_order(req, Some(966_020), &ks, 1).unwrap();
        oms_long.on_ack(req.cl_ord_id).unwrap();
        oms_long
            .on_fill(req.cl_ord_id, Price(483_000), Qty(2_000), 2, true)
            .unwrap();
        let msnap = MarketSnapshot {
            ts_ns: 1_000_000_000,
            best_bid: 483_000,
            best_ask: 483_020,
            best_bid_qty: 1_000,
            best_ask_qty: 1_000,
            top_bids: [(483_000, 1_000), (0, 0), (0, 0), (0, 0), (0, 0)],
            top_asks: [(483_020, 1_000), (0, 0), (0, 0), (0, 0), (0, 0)],
            mid_usd: 48_301.0,
            micro_usd: 48_301.0,
            obi_ppm: 0,
            last_trade_px: None,
            last_trade_qty: 0,
            last_trade_is_buy: true,
            atm_iv: 0.58,
            gex_long_gamma: false,
            pdec: 1,
            qdec: 3,
        };
        let mut acts = Vec::new();
        let sig_long = strat.on_tick(&msnap, &oms_long, &mut acts);
        assert!(sig_long < -0.01, "expected negative skew signal, got {sig_long}");
    }

    #[test]
    fn hyperliquid_qdec5_sizes_lots_and_bounds_position() {
        let mut book = FlatBook::<5>::with_window(32_768);
        let bids = [(Price(483_000), Qty(100_000)), (Price(482_990), Qty(100_000))];
        let asks = [(Price(483_010), Qty(100_000)), (Price(483_020), Qty(100_000))];
        book.apply_snapshot(&bids, &asks, 1).unwrap();

        let mut arena = StrategyArena::default();
        for i in 0..80u64 {
            let ts = (i + 1) * 100_000_000;
            let tr_px = if i.is_multiple_of(2) { 483_000 } else { 483_010 };
            let tr_side = if i.is_multiple_of(2) { Side::Ask } else { Side::Bid };
            arena.on_step(&book, Some((tr_side, tr_px, 50_000)), 0.58, false, 1, 5, ts, || 0);
        }
        let snap = arena.snapshot();
        let any_filled = snap.lanes.iter().any(|l| l.stats.fills > 0);
        assert!(any_filled, "expected fills at qdec=5");
        for lane in &snap.lanes {
            assert!(
                lane.stats.position_btc.abs() <= 2.001,
                "{} pos_btc={}",
                lane.id.label(),
                lane.stats.position_btc
            );
        }
    }
}
