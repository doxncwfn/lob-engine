use crate::markout::{DEFAULT_MARKOUT_HORIZONS_NS, MarkoutTracker};
use crate::overfit::{
    SplitConfig, SweepReport, SweepTarget, SweepTrialSummary, compute_cscv_pbo,
    compute_multi_trial_dsr,
};
use crate::research::{
    FeeSweepRow, FeeSweepSeries, LatencyDecayRow, LatencyDecaySeries, ResearchConfig,
    StrategyRunReport,
};
use crate::stats::{FeeModel, StatsEngine, StatsSnapshot};
use crate::strategies::{MarketSnapshot, OfiDefensiveMmStrategy, LiveStrategy, StrategyId};
use lob_book::{BookLevel, FlatBook, L2Book};
use lob_core::{EventKind, NormalizedEvent, Price, Qty, Side, SymbolId, Venue};
use lob_oms::{ClOrdId, FillEvent, KillSwitch, Oms, OrderRequest, OrderState, RiskConfig};
use lob_replay::{QueueFillSim, StrategyAction};
#[cfg(feature = "parallel")]
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};

/// Default cross-venue lead-lag horizons in nanoseconds: `+10ms`, `+50ms`, `+100ms`, `+500ms`, `+1s`.
pub const DEFAULT_LEAD_LAG_HORIZONS_NS: [u64; 5] = [
    10_000_000,
    50_000_000,
    100_000_000,
    500_000_000,
    1_000_000_000,
];

/// Display labels matching [`DEFAULT_LEAD_LAG_HORIZONS_NS`].
pub const DEFAULT_LEAD_LAG_LABELS: [&str; 5] = ["+10ms", "+50ms", "+100ms", "+500ms", "+1s"];

/// Cross-venue `IC / ICIR` stats at a single strict event-time forward horizon.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct LeadLagHorizonStats {
    pub horizon_ns: u64,
    pub samples: usize,
    pub mid_ic: Option<f64>,
    pub mid_icir: Option<f64>,
    pub ofi_ic: Option<f64>,
    pub ofi_icir: Option<f64>,
}

/// Directional lead-lag report (`leader -> laggard`).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LeadLagDirectionReport {
    pub leader: Venue,
    pub laggard: Venue,
    pub horizons: [LeadLagHorizonStats; 5],
}

/// Bidirectional Binance USD-M vs Hyperliquid lead-lag summary.
#[derive(Clone, Debug, PartialEq)]
pub struct CrossVenueLeadLagReport {
    pub total_events: usize,
    pub binance_events: u64,
    pub hyperliquid_events: u64,
    pub duration_s: f64,
    pub mean_basis_bps: f64,
    pub median_basis_bps: f64,
    pub bn_to_hl: LeadLagDirectionReport,
    pub hl_to_bn: LeadLagDirectionReport,
}

/// Compact leader-venue state passed into [`CrossVenueDefensiveMmStrategy`].
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct LeaderSignalState {
    pub mid_usd: f64,
    pub ret_bps: f64,
    pub ofi_ewma: f64,
    pub last_ts_ns: u64,
}

/// Tunable parameters for [`CrossVenueDefensiveMmStrategy`].
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct CrossVenueMmParams {
    pub leader_skew_weight: f64,
    pub leader_cancel_bps: f64,
    pub leader_ofi_thresh: f64,
    pub local_vpin_thresh: f64,
    pub max_leader_age_ns: u64,
    pub basis_ewma_alpha: f64,
    pub alpha_skew_bps: f64,
    pub queue_depl_ratio: f64,
    pub min_half_ticks: i64,
    pub gamma_rel: f64,
    pub kappa_rel: f64,
    pub tau_ticks: f64,
    pub vpin_alpha: f64,
    pub ofi_alpha: f64,
    pub toxic_sig_thresh: f64,
    pub inv_flatten_btc: f64,
    pub cross_sig_thresh: f64,
    pub cooldown: u32,
}

impl Default for CrossVenueMmParams {
    fn default() -> Self {
        Self {
            leader_skew_weight: 1.5,
            leader_cancel_bps: 0.8,
            leader_ofi_thresh: 0.50,
            local_vpin_thresh: 0.45,
            max_leader_age_ns: 2_000_000_000,
            basis_ewma_alpha: 0.005,
            alpha_skew_bps: 0.75,
            queue_depl_ratio: 0.60,
            min_half_ticks: 2,
            gamma_rel: 5.0,
            kappa_rel: 150_000.0,
            tau_ticks: 300.0,
            vpin_alpha: 0.25,
            ofi_alpha: 0.20,
            toxic_sig_thresh: 0.35,
            inv_flatten_btc: 0.40,
            cross_sig_thresh: 1.25,
            cooldown: 1,
        }
    }
}

impl CrossVenueMmParams {
    /// Deterministic 54-config grid (`3 x 3 x 3 x 2`).
    pub fn sweep_grid() -> Vec<Self> {
        let mut out = Vec::with_capacity(54);
        for &leader_skew_weight in &[0.5, 1.5, 3.0] {
            for &leader_cancel_bps in &[0.3, 0.8, 1.5] {
                for &leader_ofi_thresh in &[0.25, 0.50, 0.80] {
                    for &local_vpin_thresh in &[0.35, 0.60] {
                        out.push(Self {
                            leader_skew_weight,
                            leader_cancel_bps,
                            leader_ofi_thresh,
                            local_vpin_thresh,
                            ..Self::default()
                        });
                    }
                }
            }
        }
        out
    }

    pub fn label(&self) -> String {
        format!(
            "XDMM(lw={:.1},lc={:.1},lo={:.2},vp={:.2})",
            self.leader_skew_weight,
            self.leader_cancel_bps,
            self.leader_ofi_thresh,
            self.local_vpin_thresh
        )
    }
}

#[inline]
fn btc_to_lots(btc: f64, qdec: u8) -> i64 {
    (btc * 10f64.powi(i32::from(qdec))).round().max(1.0) as i64
}

#[inline]
fn replace_side_order(
    slot: &mut Option<(ClOrdId, Price)>,
    next_id: &mut u64,
    oms: &Oms,
    side: Side,
    price: i64,
    qty: i64,
    out: &mut Vec<StrategyAction>,
) {
    if let Some((id, px)) = *slot {
        match oms.get_active(id) {
            None => *slot = None,
            Some(ord) if ord.state == OrderState::PendingNew => return,
            Some(ord) if ord.side == side && px.0 == price => return,
            Some(_) => {
                out.push(StrategyAction::Cancel(id));
                *slot = None;
            }
        }
    }
    if qty <= 0 {
        return;
    }
    let cid = ClOrdId(*next_id);
    *next_id += 1;
    let p = Price(price);
    *slot = Some((cid, p));
    out.push(StrategyAction::Submit(OrderRequest {
        cl_ord_id: cid,
        symbol_id: SymbolId(1),
        side,
        price: p,
        qty: Qty(qty),
    }));
}

#[inline]
fn cancel_side_order(slot: &mut Option<(ClOrdId, Price)>, oms: &Oms, out: &mut Vec<StrategyAction>) {
    if let Some((id, _)) = slot.take()
        && oms.get_active(id).is_some()
    {
        out.push(StrategyAction::Cancel(id));
    }
}

/// Cross-venue defensive market maker combining local OFI/VPIN/queue-depletion defense
/// with leader-venue mid return, OFI burst, and demeaned basis innovation triggers.
pub struct CrossVenueDefensiveMmStrategy {
    params: CrossVenueMmParams,
    next_id: u64,
    prev_mid: Option<f64>,
    prev_bb: Option<(i64, i64)>,
    prev_ba: Option<(i64, i64)>,
    ewma_var: f64,
    ofi_ewma: f64,
    ewma_signed_vol: f64,
    ewma_abs_vol: f64,
    ewma_basis_bps: Option<f64>,
    last_basis_ts_ns: Option<u64>,
    active_bid: Option<(ClOrdId, Price)>,
    active_ask: Option<(ClOrdId, Price)>,
    cooldown: u32,
    bid_pull_cd: u32,
    ask_pull_cd: u32,
}

impl CrossVenueDefensiveMmStrategy {
    pub fn with_params(params: CrossVenueMmParams) -> Self {
        Self {
            params,
            next_id: 1,
            prev_mid: None,
            prev_bb: None,
            prev_ba: None,
            ewma_var: 1e-8,
            ofi_ewma: 0.0,
            ewma_signed_vol: 0.0,
            ewma_abs_vol: 0.0,
            ewma_basis_bps: None,
            last_basis_ts_ns: None,
            active_bid: None,
            active_ask: None,
            cooldown: 0,
            bid_pull_cd: 0,
            ask_pull_cd: 0,
        }
    }

    /// Wall-clock time-decayed basis EWMA (`tau = 15s`) so basis half-life is invariant
    /// to venue message-rate asymmetry and never double-decays at identical timestamps.
    fn update_basis_innov(&mut self, ts_ns: u64, laggard_mid_usd: f64, leader_mid_usd: f64) -> f64 {
        let raw_basis_bps = (leader_mid_usd - laggard_mid_usd) / laggard_mid_usd * 10_000.0;
        let ewma_basis = match (self.ewma_basis_bps, self.last_basis_ts_ns) {
            (Some(prev), Some(prev_ts)) => {
                let dt_ns = ts_ns.saturating_sub(prev_ts);
                if dt_ns == 0 {
                    prev
                } else {
                    let dt_s = (dt_ns as f64) * 1e-9;
                    let tau_s = (0.075 / self.params.basis_ewma_alpha.clamp(1e-5, 1.0)).clamp(1.0, 300.0);
                    let alpha = (1.0 - (-dt_s / tau_s).exp()).clamp(0.0, 1.0);
                    (1.0 - alpha) * prev + alpha * raw_basis_bps
                }
            }
            _ => raw_basis_bps,
        };
        self.ewma_basis_bps = Some(ewma_basis);
        self.last_basis_ts_ns = Some(self.last_basis_ts_ns.map_or(ts_ns, |p| p.max(ts_ns)));
        (raw_basis_bps - ewma_basis).clamp(-25.0, 25.0)
    }

    /// Evaluates leader-venue toxic-flow updates without mutating local laggard EWMAs,
    /// cooldowns, or queue state (preserving exact cadence parity with single-venue `DMM`).
    pub fn on_leader_update(
        &mut self,
        laggard_ts_ns: u64,
        laggard_mid_usd: f64,
        leader: &LeaderSignalState,
        oms: &Oms,
        out: &mut Vec<StrategyAction>,
    ) {
        if leader.mid_usd <= 0.0
            || laggard_mid_usd <= 0.0
            || laggard_ts_ns.saturating_sub(leader.last_ts_ns) > self.params.max_leader_age_ns
        {
            return;
        }
        let basis_innov_bps = self.update_basis_innov(laggard_ts_ns, laggard_mid_usd, leader.mid_usd);

        if leader.ret_bps <= -self.params.leader_cancel_bps
            || basis_innov_bps <= -self.params.leader_cancel_bps
            || leader.ofi_ewma <= -self.params.leader_ofi_thresh
        {
            cancel_side_order(&mut self.active_bid, oms, out);
            self.bid_pull_cd = 2;
        }
        if leader.ret_bps >= self.params.leader_cancel_bps
            || basis_innov_bps >= self.params.leader_cancel_bps
            || leader.ofi_ewma >= self.params.leader_ofi_thresh
        {
            cancel_side_order(&mut self.active_ask, oms, out);
            self.ask_pull_cd = 2;
        }
    }

    pub fn on_tick_with_leader(
        &mut self,
        snap: &MarketSnapshot,
        leader: Option<&LeaderSignalState>,
        oms: &Oms,
        out: &mut Vec<StrategyAction>,
    ) -> f64 {
        let scale = 10f64.powi(i32::from(snap.pdec));
        let q_scale = 10f64.powi(i32::from(snap.qdec));

        if let Some(pm) = self.prev_mid
            && pm > 0.0
        {
            let ret = (snap.mid_usd - pm) / pm;
            self.ewma_var = (0.94 * self.ewma_var + 0.06 * ret * ret).max(1e-10);
        }
        self.prev_mid = Some(snap.mid_usd);

        let mut ofi = 0.0;
        let mut bid_depl = false;
        if let Some((p_bb, q_bb)) = self.prev_bb {
            if snap.best_bid > p_bb {
                ofi += snap.best_bid_qty as f64;
            } else if snap.best_bid == p_bb {
                ofi += (snap.best_bid_qty - q_bb) as f64;
                if q_bb > 0
                    && (snap.best_bid_qty as f64) <= (q_bb as f64) * self.params.queue_depl_ratio
                {
                    bid_depl = true;
                }
            } else {
                ofi -= q_bb as f64;
                bid_depl = true;
            }
        }
        let mut ask_depl = false;
        if let Some((p_ba, q_ba)) = self.prev_ba {
            if snap.best_ask < p_ba {
                ofi -= snap.best_ask_qty as f64;
            } else if snap.best_ask == p_ba {
                ofi -= (snap.best_ask_qty - q_ba) as f64;
                if q_ba > 0
                    && (snap.best_ask_qty as f64) <= (q_ba as f64) * self.params.queue_depl_ratio
                {
                    ask_depl = true;
                }
            } else {
                ofi += q_ba as f64;
                ask_depl = true;
            }
        }
        self.prev_bb = Some((snap.best_bid, snap.best_bid_qty));
        self.prev_ba = Some((snap.best_ask, snap.best_ask_qty));

        let trade_push = if snap.last_trade_px.is_some() && snap.last_trade_qty > 0 {
            let s = if snap.last_trade_is_buy { 1.0 } else { -1.0 };
            let qty = snap.last_trade_qty as f64;
            let va = self.params.vpin_alpha;
            self.ewma_signed_vol = (1.0 - va) * self.ewma_signed_vol + va * (s * qty);
            self.ewma_abs_vol = (1.0 - va) * self.ewma_abs_vol + va * qty;
            s * qty
        } else {
            self.ewma_signed_vol *= 0.99;
            0.0
        };
        let vpin_imb = if self.ewma_abs_vol > 1e-9 {
            (self.ewma_signed_vol / self.ewma_abs_vol).clamp(-1.0, 1.0)
        } else {
            0.0
        };

        let norm = (snap.best_bid_qty + snap.best_ask_qty).max(1) as f64;
        let oa = self.params.ofi_alpha;
        self.ofi_ewma = (1.0 - oa) * self.ofi_ewma + oa * ((ofi + 0.5 * trade_push) / norm);

        let spread_usd = (((snap.best_ask - snap.best_bid).max(1) as f64) / scale).max(1e-6);
        let micro_sig = ((snap.micro_usd - snap.mid_usd) / spread_usd).clamp(-1.0, 1.0);
        let obi_sig = (snap.obi_ppm as f64 / 1_000_000.0).clamp(-1.0, 1.0);
        let local_sig = (0.45 * self.ofi_ewma + 0.35 * micro_sig + 0.20 * obi_sig).clamp(-2.0, 2.0);

        let mut leader_impulse = 0.0;
        let mut leader_bid_unsafe = false;
        let mut leader_ask_unsafe = false;
        if let Some(ls) = leader
            && ls.mid_usd > 0.0
            && snap.mid_usd > 0.0
            && snap.ts_ns.saturating_sub(ls.last_ts_ns) <= self.params.max_leader_age_ns
        {
            let basis_innov_bps = self.update_basis_innov(snap.ts_ns, snap.mid_usd, ls.mid_usd);
            leader_impulse =
                (ls.ret_bps + 0.5 * basis_innov_bps + 0.5 * ls.ofi_ewma).clamp(-10.0, 10.0);

            leader_bid_unsafe = ls.ret_bps <= -self.params.leader_cancel_bps
                || basis_innov_bps <= -self.params.leader_cancel_bps
                || ls.ofi_ewma <= -self.params.leader_ofi_thresh;
            leader_ask_unsafe = ls.ret_bps >= self.params.leader_cancel_bps
                || basis_innov_bps >= self.params.leader_cancel_bps
                || ls.ofi_ewma >= self.params.leader_ofi_thresh;
        }

        let signal = (local_sig + 0.35 * leader_impulse).clamp(-4.0, 4.0);
        let bid_unsafe = bid_depl
            || vpin_imb <= -self.params.local_vpin_thresh
            || local_sig <= -self.params.toxic_sig_thresh
            || leader_bid_unsafe;
        let ask_unsafe = ask_depl
            || vpin_imb >= self.params.local_vpin_thresh
            || local_sig >= self.params.toxic_sig_thresh
            || leader_ask_unsafe;

        if bid_unsafe {
            cancel_side_order(&mut self.active_bid, oms, out);
            self.bid_pull_cd = 2;
        } else if self.bid_pull_cd > 0 {
            self.bid_pull_cd -= 1;
        }
        if ask_unsafe {
            cancel_side_order(&mut self.active_ask, oms, out);
            self.ask_pull_cd = 2;
        } else if self.ask_pull_cd > 0 {
            self.ask_pull_cd -= 1;
        }
        let bid_blocked = bid_unsafe || self.bid_pull_cd > 0;
        let ask_blocked = ask_unsafe || self.ask_pull_cd > 0;

        let pos = oms.net_position();
        let q_btc = (pos as f64) / q_scale;
        let quote_qty = btc_to_lots(0.2, snap.qdec);
        let max_pos = btc_to_lots(2.0, snap.qdec);

        if q_btc > self.params.inv_flatten_btc && signal < -self.params.cross_sig_thresh {
            cancel_side_order(&mut self.active_bid, oms, out);
            let qty = pos.min(quote_qty).max(1);
            replace_side_order(
                &mut self.active_ask,
                &mut self.next_id,
                oms,
                Side::Ask,
                snap.best_bid,
                qty,
                out,
            );
            return signal;
        }
        if q_btc < -self.params.inv_flatten_btc && signal > self.params.cross_sig_thresh {
            cancel_side_order(&mut self.active_ask, oms, out);
            let qty = (-pos).min(quote_qty).max(1);
            replace_side_order(
                &mut self.active_bid,
                &mut self.next_id,
                oms,
                Side::Bid,
                snap.best_ask,
                qty,
                out,
            );
            return signal;
        }

        if self.cooldown > 0 {
            self.cooldown -= 1;
            return signal;
        }
        self.cooldown = self.params.cooldown;

        let mid_safe = snap.mid_usd.max(1e-6);
        let gamma = self.params.gamma_rel / mid_safe;
        let kappa = self.params.kappa_rel / mid_safe;
        let sigma_usd_sq = self.ewma_var * mid_safe * mid_safe;
        let inv_skew_usd = (q_btc * gamma * sigma_usd_sq * self.params.tau_ticks)
            .clamp(-10.0 / scale, 10.0 / scale);
        let alpha_skew_usd = self.params.alpha_skew_bps * 1e-4 * mid_safe * local_sig;
        let leader_skew_usd = self.params.leader_skew_weight * leader_impulse * 1e-4 * mid_safe;
        let reservation_usd = snap.mid_usd + alpha_skew_usd + leader_skew_usd - inv_skew_usd;
        let opt_spread_usd = (gamma * sigma_usd_sq * self.params.tau_ticks
            + (2.0 / gamma) * (1.0 + gamma / kappa).ln())
        .max(2.0 / scale);
        let min_ht = self.params.min_half_ticks.max(1) as f64;
        let half_ticks = (0.5 * opt_spread_usd * scale).round().clamp(min_ht, 15.0) as i64;
        let res_ticks = (reservation_usd * scale).round() as i64;

        let bid_px = (res_ticks - half_ticks).clamp(snap.best_bid - 15, snap.best_bid);
        let ask_px = (res_ticks + half_ticks).clamp(snap.best_ask, snap.best_ask + 15);

        if !bid_blocked && pos < max_pos {
            let qty = quote_qty.min(max_pos - pos);
            replace_side_order(
                &mut self.active_bid,
                &mut self.next_id,
                oms,
                Side::Bid,
                bid_px,
                qty,
                out,
            );
        }
        if !ask_blocked && pos > -max_pos {
            let qty = quote_qty.min(max_pos + pos);
            replace_side_order(
                &mut self.active_ask,
                &mut self.next_id,
                oms,
                Side::Ask,
                ask_px,
                qty,
                out,
            );
        }

        signal
    }
}

struct VenueBookState {
    book: FlatBook<5>,
    bids: Vec<(Price, Qty)>,
    asks: Vec<(Price, Qty)>,
    has_batch_flags: bool,
    prev_bb: Option<(i64, i64)>,
    prev_ba: Option<(i64, i64)>,
    prev_mid: Option<f64>,
    signal: LeaderSignalState,
}

impl VenueBookState {
    fn new(has_batch_flags: bool) -> Self {
        Self {
            book: FlatBook::<5>::with_window(32_768),
            bids: Vec::with_capacity(128),
            asks: Vec::with_capacity(128),
            has_batch_flags,
            prev_bb: None,
            prev_ba: None,
            prev_mid: None,
            signal: LeaderSignalState::default(),
        }
    }

    fn reset_signal(&mut self) {
        self.prev_bb = None;
        self.prev_ba = None;
        self.prev_mid = None;
        self.signal = LeaderSignalState::default();
    }

    /// Applies one event for this venue. Returns `(book_updated, trade_opt, was_reset)`.
    fn apply(&mut self, ev: &NormalizedEvent, ts_ns: u64, p_scale: f64) -> (bool, Option<(Side, i64, i64)>, bool) {
        match ev.kind {
            EventKind::BookReset => {
                self.book.clear();
                self.bids.clear();
                self.asks.clear();
                // Hyperliquid emits `BookReset` before every normal `l2Book` snapshot replacement;
                // only true disconnect/resync resets (e.g., Binance) should wipe signal history.
                let is_hard_reset = ev.venue != Venue::Hyperliquid;
                if is_hard_reset {
                    self.reset_signal();
                }
                (false, None, is_hard_reset)
            }
            EventKind::SnapshotLevel => {
                match ev.side {
                    Side::Bid => self.bids.push((ev.price, ev.qty)),
                    Side::Ask => self.asks.push((ev.price, ev.qty)),
                }
                (false, None, false)
            }
            EventKind::SnapshotEnd => {
                if self.book.apply_snapshot(&self.bids, &self.asks, ev.seq).is_err() {
                    self.book.clear();
                }
                self.bids.clear();
                self.asks.clear();
                self.update_signal(ts_ns, None, p_scale);
                (true, None, false)
            }
            EventKind::BookDelta => {
                if self.has_batch_flags {
                    match ev.side {
                        Side::Bid => self.bids.push((ev.price, ev.qty)),
                        Side::Ask => self.asks.push((ev.price, ev.qty)),
                    }
                    if ev.is_last_in_batch() {
                        if self.book.apply_batch(&self.bids, &self.asks).is_ok() {
                            self.book.set_last_update_id(ev.seq);
                        } else {
                            self.book.clear();
                        }
                        self.bids.clear();
                        self.asks.clear();
                        self.update_signal(ts_ns, None, p_scale);
                        (true, None, false)
                    } else {
                        (false, None, false)
                    }
                } else {
                    let _ = self.book.apply_delta(ev.side, ev.price, ev.qty);
                    self.update_signal(ts_ns, None, p_scale);
                    (true, None, false)
                }
            }
            EventKind::Trade => {
                self.update_signal(ts_ns, Some((ev.side, ev.qty.0)), p_scale);
                (true, Some((ev.side, ev.price.0, ev.qty.0)), false)
            }
            EventKind::Heartbeat => (false, None, false),
        }
    }

    fn mid_usd(&self, p_scale: f64) -> Option<f64> {
        let (bb, ba) = (self.book.best_bid()?, self.book.best_ask()?);
        if bb.price.0 > 0 && ba.price.0 > bb.price.0 {
            Some((bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale)
        } else {
            None
        }
    }

    fn update_signal(&mut self, ts_ns: u64, trade: Option<(Side, i64)>, p_scale: f64) {
        let (Some(bb), Some(ba)) = (self.book.best_bid(), self.book.best_ask()) else {
            return;
        };
        let mid_usd = (bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale;
        if mid_usd <= 0.0 || !mid_usd.is_finite() {
            return;
        }
        let ret_inst_bps = match self.prev_mid {
            Some(pm) if pm > 0.0 => ((mid_usd - pm) / pm * 10_000.0).clamp(-50.0, 50.0),
            _ => 0.0,
        };
        self.prev_mid = Some(mid_usd);

        let mut ofi = 0.0;
        if let Some((p_bb, q_bb)) = self.prev_bb {
            if bb.price.0 > p_bb {
                ofi += bb.qty.0 as f64;
            } else if bb.price.0 == p_bb {
                ofi += (bb.qty.0 - q_bb) as f64;
            } else {
                ofi -= q_bb as f64;
            }
        }
        if let Some((p_ba, q_ba)) = self.prev_ba {
            if ba.price.0 < p_ba {
                ofi -= ba.qty.0 as f64;
            } else if ba.price.0 == p_ba {
                ofi -= (ba.qty.0 - q_ba) as f64;
            } else {
                ofi += q_ba as f64;
            }
        }
        self.prev_bb = Some((bb.price.0, bb.qty.0));
        self.prev_ba = Some((ba.price.0, ba.qty.0));

        let trade_push = match trade {
            Some((Side::Bid, q)) => q as f64,
            Some((Side::Ask, q)) => -(q as f64),
            None => 0.0,
        };
        let norm = (bb.qty.0 + ba.qty.0).max(1) as f64;
        self.signal.mid_usd = mid_usd;
        // Only update/decay mid-return EWMA on book updates (trades do not change BBO mid).
        if trade.is_none() {
            self.signal.ret_bps = 0.65 * self.signal.ret_bps + 0.35 * ret_inst_bps;
        }
        self.signal.ofi_ewma =
            0.80 * self.signal.ofi_ewma + 0.20 * ((ofi + 0.5 * trade_push) / norm);
        self.signal.last_ts_ns = ts_ns;
    }
}

fn pearson_slice(pairs: &[(f64, f64)]) -> Option<f64> {
    if pairs.len() < 4 {
        return None;
    }
    let n = pairs.len() as f64;
    let mx = pairs.iter().map(|p| p.0).sum::<f64>() / n;
    let my = pairs.iter().map(|p| p.1).sum::<f64>() / n;
    let mut num = 0.0;
    let mut dx2 = 0.0;
    let mut dy2 = 0.0;
    for &(x, y) in pairs {
        let dx = x - mx;
        let dy = y - my;
        num += dx * dy;
        dx2 += dx * dx;
        dy2 += dy * dy;
    }
    let den = (dx2 * dy2).sqrt();
    if den <= 1e-18 {
        None
    } else {
        Some((num / den).clamp(-1.0, 1.0))
    }
}

fn ic_and_icir(resolved: &[(f64, f64)]) -> (Option<f64>, Option<f64>) {
    if resolved.len() < 30 {
        return (None, None);
    }
    let ic = pearson_slice(resolved);
    let block_size = (resolved.len() / 20).max(15);
    let mut block_ics = Vec::new();
    for chunk in resolved.chunks_exact(block_size) {
        if let Some(c) = pearson_slice(chunk) {
            block_ics.push(c);
        }
    }
    let icir = if block_ics.len() >= 2 {
        let m = block_ics.iter().sum::<f64>() / block_ics.len() as f64;
        let v = block_ics.iter().map(|x| (x - m) * (x - m)).sum::<f64>()
            / (block_ics.len() as f64 - 1.0);
        (v > 1e-12).then_some(m / v.sqrt())
    } else {
        None
    };
    (ic, icir)
}

#[derive(Default)]
struct DirectionTracker {
    pending: [VecDeque<(u64, f64, f64, f64)>; 5],
    mid_resolved: [Vec<(f64, f64)>; 5],
    ofi_resolved: [Vec<(f64, f64)>; 5],
}

impl DirectionTracker {
    fn clear_pending(&mut self) {
        for q in &mut self.pending {
            q.clear();
        }
    }

    fn push_signal(&mut self, ts_ns: u64, laggard_mid: f64, leader_ret_bps: f64, leader_ofi: f64) {
        if laggard_mid <= 0.0 || !laggard_mid.is_finite() {
            return;
        }
        for q in &mut self.pending {
            q.push_back((ts_ns, laggard_mid, leader_ret_bps, leader_ofi));
        }
    }

    fn resolve(&mut self, ts_ns: u64, laggard_mid: f64) {
        if laggard_mid <= 0.0 || !laggard_mid.is_finite() {
            return;
        }
        for (h, &h_ns) in DEFAULT_LEAD_LAG_HORIZONS_NS.iter().enumerate() {
            while let Some(&(t0, m0, r_lead, o_lead)) = self.pending[h].front() {
                if t0.saturating_add(h_ns) <= ts_ns {
                    self.pending[h].pop_front();
                    let fwd_ret = (laggard_mid - m0) / m0;
                    self.mid_resolved[h].push((r_lead, fwd_ret));
                    self.ofi_resolved[h].push((o_lead, fwd_ret));
                } else {
                    break;
                }
            }
        }
    }

    fn finalize(self, leader: Venue, laggard: Venue) -> LeadLagDirectionReport {
        let horizons = std::array::from_fn(|h| {
            let (mid_ic, mid_icir) = ic_and_icir(&self.mid_resolved[h]);
            let (ofi_ic, ofi_icir) = ic_and_icir(&self.ofi_resolved[h]);
            LeadLagHorizonStats {
                horizon_ns: DEFAULT_LEAD_LAG_HORIZONS_NS[h],
                samples: self.mid_resolved[h].len(),
                mid_ic,
                mid_icir,
                ofi_ic,
                ofi_icir,
            }
        });
        LeadLagDirectionReport {
            leader,
            laggard,
            horizons,
        }
    }
}

/// Measures empirical bidirectional cross-venue lead-lag `IC / ICIR` (`BN -> HL` and `HL -> BN`)
/// strictly on `ts_recv_ns` with zero look-ahead.
pub fn analyze_cross_venue_lead_lag(
    events: &[NormalizedEvent],
    cfg: &ResearchConfig,
) -> CrossVenueLeadLagReport {
    let p_scale = 10f64.powi(i32::from(cfg.price_decimals));
    let bn_batch = events
        .iter()
        .any(|e| e.venue == Venue::BinanceUsdm && e.kind == EventKind::BookDelta && e.is_last_in_batch());
    let hl_batch = events
        .iter()
        .any(|e| e.venue == Venue::Hyperliquid && e.kind == EventKind::BookDelta && e.is_last_in_batch());

    let mut bn = VenueBookState::new(bn_batch);
    let mut hl = VenueBookState::new(hl_batch);
    let mut bn_to_hl = DirectionTracker::default();
    let mut hl_to_bn = DirectionTracker::default();
    let mut basis_bps_samples = Vec::new();

    let mut bn_events = 0u64;
    let mut hl_events = 0u64;
    let mut first_ts: Option<u64> = None;
    let mut last_ts = 0u64;

    for ev in events {
        let ts = ev.ts_recv_ns.max(last_ts);
        first_ts.get_or_insert(ts);
        last_ts = ts;

        match ev.venue {
            Venue::BinanceUsdm => {
                bn_events += 1;
                let (updated, trade_opt, was_reset) = bn.apply(ev, ts, p_scale);
                if was_reset {
                    bn_to_hl.clear_pending();
                    hl_to_bn.clear_pending();
                } else if updated
                    && let Some(bn_mid) = bn.mid_usd(p_scale)
                {
                    if trade_opt.is_none() {
                        hl_to_bn.resolve(ts, bn_mid);
                    }
                    if let Some(hl_mid) = hl.mid_usd(p_scale) {
                        if trade_opt.is_none() {
                            let basis = (bn_mid - hl_mid) / hl_mid * 10_000.0;
                            if basis.is_finite() {
                                basis_bps_samples.push(basis);
                            }
                        }
                        bn_to_hl.push_signal(
                            ts,
                            hl_mid,
                            bn.signal.ret_bps,
                            bn.signal.ofi_ewma,
                        );
                    }
                }
            }
            Venue::Hyperliquid => {
                hl_events += 1;
                let (updated, trade_opt, was_reset) = hl.apply(ev, ts, p_scale);
                if was_reset {
                    bn_to_hl.clear_pending();
                    hl_to_bn.clear_pending();
                } else if updated
                    && let Some(hl_mid) = hl.mid_usd(p_scale)
                {
                    if trade_opt.is_none() {
                        bn_to_hl.resolve(ts, hl_mid);
                    }
                    if let Some(bn_mid) = bn.mid_usd(p_scale) {
                        if trade_opt.is_none() {
                            let basis = (bn_mid - hl_mid) / hl_mid * 10_000.0;
                            if basis.is_finite() {
                                basis_bps_samples.push(basis);
                            }
                        }
                        hl_to_bn.push_signal(
                            ts,
                            bn_mid,
                            hl.signal.ret_bps,
                            hl.signal.ofi_ewma,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    let duration_s = first_ts
        .map(|t0| last_ts.saturating_sub(t0) as f64 / 1e9)
        .unwrap_or(0.0);
    let mean_basis_bps = if basis_bps_samples.is_empty() {
        0.0
    } else {
        basis_bps_samples.iter().sum::<f64>() / basis_bps_samples.len() as f64
    };
    let median_basis_bps = if basis_bps_samples.is_empty() {
        0.0
    } else {
        basis_bps_samples.sort_by(|a, b| a.total_cmp(b));
        let mid = basis_bps_samples.len() / 2;
        if basis_bps_samples.len().is_multiple_of(2) {
            0.5 * (basis_bps_samples[mid - 1] + basis_bps_samples[mid])
        } else {
            basis_bps_samples[mid]
        }
    };

    CrossVenueLeadLagReport {
        total_events: events.len(),
        binance_events: bn_events,
        hyperliquid_events: hl_events,
        duration_s,
        mean_basis_bps,
        median_basis_bps,
        bn_to_hl: bn_to_hl.finalize(Venue::BinanceUsdm, Venue::Hyperliquid),
        hl_to_bn: hl_to_bn.finalize(Venue::Hyperliquid, Venue::BinanceUsdm),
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
    let mid_opt = match (exch_book.best_bid(), exch_book.best_ask()) {
        (Some(bb), Some(ba)) => Some((bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale),
        _ => None,
    };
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
            markout.on_fill(
                f.ts_ns,
                f.side,
                fill_px,
                mid_opt.unwrap_or(fill_px),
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

    Some(MarketSnapshot {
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
    })
}

fn run_dual_venue_sim(
    events: &[NormalizedEvent],
    laggard_venue: Venue,
    leader_venue: Venue,
    use_leader: bool,
    params: CrossVenueMmParams,
    label: String,
    cfg: &ResearchConfig,
) -> StrategyRunReport {
    let p_scale = 10f64.powi(i32::from(cfg.price_decimals));
    let q_scale = 10f64.powi(i32::from(cfg.qty_decimals));
    let bar_every = cfg.bar_every_ticks.max(1);

    let lag_batch = events
        .iter()
        .any(|e| e.venue == laggard_venue && e.kind == EventKind::BookDelta && e.is_last_in_batch());
    let lead_batch = events
        .iter()
        .any(|e| e.venue == leader_venue && e.kind == EventKind::BookDelta && e.is_last_in_batch());

    let mut exch_book = FlatBook::<5>::with_window(32_768);
    let mut exch_bids = Vec::with_capacity(128);
    let mut exch_asks = Vec::with_capacity(128);
    let mut strat_book = (cfg.md_latency_ns > 0).then(|| FlatBook::<5>::with_window(32_768));
    let mut strat_bids = Vec::with_capacity(128);
    let mut strat_asks = Vec::with_capacity(128);
    let mut leader_state = VenueBookState::new(lead_batch);

    let mut oms = Oms::new(1024, research_risk_config());
    let mut fill_sim = QueueFillSim::with_capacity(32);
    let kill_switch = KillSwitch::new();
    let mut stats = StatsEngine::new_unbounded(cfg.fees, cfg.horizon_bars, 1.0);
    let mut markout = MarkoutTracker::new(DEFAULT_MARKOUT_HORIZONS_NS);

    let mut cross_strat = CrossVenueDefensiveMmStrategy::with_params(params);
    let mut single_strat = OfiDefensiveMmStrategy::new();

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
                    if ev.venue != laggard_venue {
                        continue;
                    }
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
                            fill_sim.on_book_snapshot(&exch_book);
                            if let (Some(bb), Some(ba)) = (exch_book.best_bid(), exch_book.best_ask())
                            {
                                let mid = (bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale;
                                markout.on_mid(now_ns, mid);
                            }
                        }
                        EventKind::BookDelta => {
                            fill_sim.on_book_delta(ev.side, ev.price, ev.qty);
                            if lag_batch {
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
                                    if let (Some(bb), Some(ba)) =
                                        (exch_book.best_bid(), exch_book.best_ask())
                                    {
                                        let mid =
                                            (bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale;
                                        markout.on_mid(now_ns, mid);
                                    }
                                }
                            } else {
                                let _ = exch_book.apply_delta(ev.side, ev.price, ev.qty);
                                if let (Some(bb), Some(ba)) =
                                    (exch_book.best_bid(), exch_book.best_ask())
                                {
                                    let mid =
                                        (bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale;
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
                            if let (Some(bb), Some(ba)) =
                                (exch_book.best_bid(), exch_book.best_ask())
                            {
                                let mid = (bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale;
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
                                fill_sim.on_order_arrived(
                                    &req,
                                    &exch_book,
                                    item.ts_ns,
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

                    // Leader-venue events update the strategy's leader view strictly at t + Δ_md.
                    if ev.venue == leader_venue {
                        if use_leader {
                            let (updated, _, _) = leader_state.apply(ev, now_ns, p_scale);
                            if !updated {
                                continue;
                            }
                        } else {
                            continue;
                        }
                    }
                    if ev.venue != laggard_venue && !(use_leader && ev.venue == leader_venue) {
                        continue;
                    }

                    let mut trade_for_step: Option<(Side, i64, i64)> = None;
                    let mut should_step = false;

                    if ev.venue == laggard_venue {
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
                                    if sbook
                                        .apply_snapshot(&strat_bids, &strat_asks, ev.seq)
                                        .is_err()
                                    {
                                        sbook.clear();
                                    }
                                    strat_bids.clear();
                                    strat_asks.clear();
                                    should_step = true;
                                }
                                EventKind::BookDelta => {
                                    if lag_batch {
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
                                EventKind::SnapshotEnd => {
                                    should_step = true;
                                }
                                EventKind::BookDelta => {
                                    if lag_batch {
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
                    } else {
                        // Leader-venue book update triggers reactive quoting check immediately.
                        should_step = true;
                    }

                    if !should_step {
                        continue;
                    }

                    let view_book = strat_book.as_ref().unwrap_or(&exch_book);
                    let view_mid_x2 = view_book.mid_price_x2();

                    actions_buf.clear();
                    let mut sig = 0.0;
                    if ev.venue == leader_venue {
                        if let (Some(bb), Some(ba)) = (view_book.best_bid(), view_book.best_ask())
                            && bb.price.0 > 0
                            && ba.price.0 > bb.price.0
                        {
                            let lag_mid =
                                (bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale;
                            cross_strat.on_leader_update(
                                now_ns,
                                lag_mid,
                                &leader_state.signal,
                                &oms,
                                &mut actions_buf,
                            );
                        }
                    } else {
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
                        sig = if use_leader {
                            let leader_opt =
                                (leader_state.signal.mid_usd > 0.0).then_some(&leader_state.signal);
                            cross_strat.on_tick_with_leader(
                                &snap,
                                leader_opt,
                                &oms,
                                &mut actions_buf,
                            )
                        } else {
                            single_strat.on_tick(&snap, &oms, &mut actions_buf)
                        };
                    }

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

                    // Sample strategy evaluation bars strictly on laggard ticks so single-venue
                    // and cross-venue reports share aligned bar counts for apples-to-apples stats.
                    if ev.venue == laggard_venue {
                        bar_tick_div = bar_tick_div.wrapping_add(1);
                        if bar_tick_div.is_multiple_of(bar_every)
                            && let (Some(bb), Some(ba)) =
                                (exch_book.best_bid(), exch_book.best_ask())
                        {
                            let exch_mid =
                                (bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale;
                            stats.on_bar(exch_mid, sig, 0.0);
                            bar_ts_ns.push(now_ns);
                            bar_event_idx.push(ev_idx);
                        }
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

    if let (Some(bb), Some(ba)) = (exch_book.best_bid(), exch_book.best_ask())
        && bb.price.0 > 0
        && ba.price.0 > bb.price.0
    {
        let mid = (bb.price.0 as f64 + ba.price.0 as f64) * 0.5 / p_scale;
        stats.update_mark_mid(mid, 0.0);
    }
    let bar_returns: Vec<f64> = stats.bar_returns().iter().copied().collect();
    StrategyRunReport {
        id: StrategyId::OfiDefensiveMm,
        label,
        stats: stats.snapshot(0.0),
        markout: markout.summary(),
        bar_returns,
        bar_ts_ns,
        bar_event_idx,
    }
}

/// Evaluates [`CrossVenueDefensiveMmStrategy`] on `laggard_venue` using `leader_venue` signals.
pub fn run_cross_venue_strategy(
    events: &[NormalizedEvent],
    laggard_venue: Venue,
    leader_venue: Venue,
    params: CrossVenueMmParams,
    cfg: &ResearchConfig,
) -> StrategyRunReport {
    run_dual_venue_sim(
        events,
        laggard_venue,
        leader_venue,
        true,
        params,
        "Cross-Venue DMM".to_owned(),
        cfg,
    )
}

/// Evaluates single-venue [`OfiDefensiveMmStrategy`] on the exact same `laggard_venue` stream.
pub fn run_single_venue_on_laggard(
    events: &[NormalizedEvent],
    laggard_venue: Venue,
    leader_venue: Venue,
    cfg: &ResearchConfig,
) -> StrategyRunReport {
    run_dual_venue_sim(
        events,
        laggard_venue,
        leader_venue,
        false,
        CrossVenueMmParams::default(),
        "Single-Venue DMM".to_owned(),
        cfg,
    )
}

/// Compares single-venue `DMM` vs `Cross-Venue DMM` across symmetric latency values.
pub fn run_cross_venue_latency_decay(
    events: &[NormalizedEvent],
    laggard_venue: Venue,
    leader_venue: Venue,
    params: CrossVenueMmParams,
    latencies_us: &[u64],
    base_cfg: &ResearchConfig,
) -> (LatencyDecaySeries, LatencyDecaySeries) {
    let eval_one = |use_leader: bool, lat_us: u64| -> LatencyDecayRow {
        let lat_ns = lat_us.saturating_mul(1_000);
        let cfg = ResearchConfig {
            md_latency_ns: lat_ns,
            order_latency_ns: lat_ns,
            ..*base_cfg
        };
        let rep = if use_leader {
            run_cross_venue_strategy(events, laggard_venue, leader_venue, params, &cfg)
        } else {
            run_single_venue_on_laggard(events, laggard_venue, leader_venue, &cfg)
        };
        let h_1s = &rep.markout.all.horizons[1];
        LatencyDecayRow {
            latency_us: lat_us,
            fills: rep.stats.fills,
            maker_pct: rep.stats.maker_pct,
            gross_pnl_usd: rep.stats.gross_pnl_usd,
            net_pnl_usd: rep.stats.net_pnl_usd,
            spread_capture_bps: rep.markout.all.all_fills_spread_capture_bps,
            adv_sel_1s_bps: (h_1s.resolved_fills > 0).then_some(h_1s.adverse_selection_bps),
            ic: rep.stats.ic,
            nw_t: rep.stats.nw_t_stat,
            sr_1d: rep.stats.sr_1d,
        }
    };

    let jobs: Vec<(bool, u64)> = [false, true]
        .into_iter()
        .flat_map(|ul| latencies_us.iter().map(move |&l| (ul, l)))
        .collect();
    #[cfg(feature = "parallel")]
    let rows: Vec<LatencyDecayRow> = jobs.par_iter().map(|&(u, l)| eval_one(u, l)).collect();
    #[cfg(not(feature = "parallel"))]
    let rows: Vec<LatencyDecayRow> = jobs.iter().map(|&(u, l)| eval_one(u, l)).collect();

    let n = latencies_us.len();
    (
        LatencyDecaySeries {
            id: StrategyId::OfiDefensiveMm,
            label: "Single-Venue DMM".to_owned(),
            rows: rows[..n].to_vec(),
        },
        LatencyDecaySeries {
            id: StrategyId::OfiDefensiveMm,
            label: "Cross-Venue DMM".to_owned(),
            rows: rows[n..].to_vec(),
        },
    )
}

/// Compares single-venue `DMM` vs `Cross-Venue DMM` across maker fee/rebate bps.
pub fn run_cross_venue_fee_sweep(
    events: &[NormalizedEvent],
    laggard_venue: Venue,
    leader_venue: Venue,
    params: CrossVenueMmParams,
    maker_bps_grid: &[f64],
    taker_bps: f64,
    base_cfg: &ResearchConfig,
) -> (FeeSweepSeries, FeeSweepSeries) {
    let eval_one = |use_leader: bool, maker_bps: f64| -> FeeSweepRow {
        let cfg = ResearchConfig {
            fees: FeeModel {
                maker_bps,
                taker_bps,
            },
            ..*base_cfg
        };
        let rep = if use_leader {
            run_cross_venue_strategy(events, laggard_venue, leader_venue, params, &cfg)
        } else {
            run_single_venue_on_laggard(events, laggard_venue, leader_venue, &cfg)
        };
        let h_100 = &rep.markout.all.horizons[0];
        let h_1s = &rep.markout.all.horizons[1];
        FeeSweepRow {
            maker_bps,
            taker_bps,
            fills: rep.stats.fills,
            maker_pct: rep.stats.maker_pct,
            turnover_usd: rep.stats.turnover_usd,
            gross_pnl_usd: rep.stats.gross_pnl_usd,
            net_pnl_usd: rep.stats.net_pnl_usd,
            spread_capture_bps: rep.markout.all.all_fills_spread_capture_bps,
            adv_sel_100ms_bps: (h_100.resolved_fills > 0).then_some(h_100.adverse_selection_bps),
            adv_sel_1s_bps: (h_1s.resolved_fills > 0).then_some(h_1s.adverse_selection_bps),
            net_markout_1s_bps: (h_1s.resolved_fills > 0).then_some(h_1s.net_markout_bps),
            sr_1d: rep.stats.sr_1d,
        }
    };

    let jobs: Vec<(bool, f64)> = [false, true]
        .into_iter()
        .flat_map(|ul| maker_bps_grid.iter().map(move |&m| (ul, m)))
        .collect();
    #[cfg(feature = "parallel")]
    let rows: Vec<FeeSweepRow> = jobs.par_iter().map(|&(u, m)| eval_one(u, m)).collect();
    #[cfg(not(feature = "parallel"))]
    let rows: Vec<FeeSweepRow> = jobs.iter().map(|&(u, m)| eval_one(u, m)).collect();

    let n = maker_bps_grid.len();
    (
        FeeSweepSeries {
            id: StrategyId::OfiDefensiveMm,
            label: "Single-Venue DMM".to_owned(),
            rows: rows[..n].to_vec(),
        },
        FeeSweepSeries {
            id: StrategyId::OfiDefensiveMm,
            label: "Cross-Venue DMM".to_owned(),
            rows: rows[n..].to_vec(),
        },
    )
}

/// Deterministic parallel parameter sweep over `K = 54` [`CrossVenueMmParams`] with purged
/// CSCV `PBO` and multi-trial `DSR(K)`.
pub fn run_cross_venue_sweep(
    events: &[NormalizedEvent],
    laggard_venue: Venue,
    leader_venue: Venue,
    research_cfg: &ResearchConfig,
    split_cfg: SplitConfig,
) -> SweepReport {
    let grid = CrossVenueMmParams::sweep_grid();
    let k_trials = grid.len();

    let eval_spec = |p: &CrossVenueMmParams| {
        run_dual_venue_sim(
            events,
            laggard_venue,
            leader_venue,
            true,
            *p,
            p.label(),
            research_cfg,
        )
    };
    #[cfg(feature = "parallel")]
    let reports: Vec<_> = grid.par_iter().map(eval_spec).collect();
    #[cfg(not(feature = "parallel"))]
    let reports: Vec<_> = grid.iter().map(eval_spec).collect();

    let min_bars = reports
        .iter()
        .map(|r| r.bar_returns.len().min(r.bar_ts_ns.len()).min(r.bar_event_idx.len()))
        .min()
        .unwrap_or(0);
    let returns_by_trial: Vec<Vec<f64>> = reports
        .iter()
        .map(|r| r.bar_returns[..min_bars].to_vec())
        .collect();
    let (bar_ts_ns, bar_event_idx) = if let Some(first) = reports.first() {
        (
            first.bar_ts_ns[..min_bars].to_vec(),
            first.bar_event_idx[..min_bars].to_vec(),
        )
    } else {
        (Vec::new(), Vec::new())
    };

    let cscv = compute_cscv_pbo(&returns_by_trial, &bar_ts_ns, &bar_event_idx, split_cfg);
    let stat_refs: Vec<&StatsSnapshot> = reports.iter().map(|r| &r.stats).collect();
    let dsr = compute_multi_trial_dsr(&stat_refs);

    let mut ranked_trials: Vec<SweepTrialSummary> = reports
        .iter()
        .enumerate()
        .map(|(grid_idx, rep)| SweepTrialSummary {
            grid_idx,
            label: rep.label.clone(),
            fills: rep.stats.fills,
            maker_pct: rep.stats.maker_pct,
            gross_pnl_usd: rep.stats.gross_pnl_usd,
            net_pnl_usd: rep.stats.net_pnl_usd,
            is_sr_bar: rep.stats.sr_bar.unwrap_or(0.0),
            cscv_oos_sr: cscv.per_trial_mean_oos_sr[grid_idx],
            wf_oos_sr: cscv.per_trial_wf_oos_sr[grid_idx],
            nw_t: rep.stats.nw_t_stat,
            dsr_k: dsr.dsr_by_trial[grid_idx],
        })
        .collect();
    ranked_trials.sort_by(|a, b| {
        b.is_sr_bar
            .total_cmp(&a.is_sr_bar)
            .then_with(|| a.grid_idx.cmp(&b.grid_idx))
    });

    SweepReport {
        target: SweepTarget::DefensiveMm,
        k_trials,
        split_cfg,
        cscv,
        dsr,
        ranked_trials,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lob_core::FLAG_LAST_IN_BATCH;

    #[allow(clippy::too_many_arguments)]
    fn push_bbo(
        out: &mut Vec<NormalizedEvent>,
        venue: Venue,
        ts_ns: u64,
        seq: u64,
        prev_bid: Option<i64>,
        prev_ask: Option<i64>,
        bid: i64,
        bq: i64,
        ask: i64,
        aq: i64,
    ) {
        if let Some(pb) = prev_bid
            && pb != bid
        {
            out.push(NormalizedEvent::book_delta(
                ts_ns,
                ts_ns,
                seq,
                seq.saturating_sub(1),
                SymbolId(1),
                venue,
                Side::Bid,
                Price(pb),
                Qty::ZERO,
                0,
            ));
        }
        if let Some(pa) = prev_ask
            && pa != ask
        {
            out.push(NormalizedEvent::book_delta(
                ts_ns,
                ts_ns,
                seq,
                seq.saturating_sub(1),
                SymbolId(1),
                venue,
                Side::Ask,
                Price(pa),
                Qty::ZERO,
                0,
            ));
        }
        out.push(NormalizedEvent::book_delta(
            ts_ns,
            ts_ns,
            seq,
            seq.saturating_sub(1),
            SymbolId(1),
            venue,
            Side::Bid,
            Price(bid),
            Qty(bq),
            0,
        ));
        out.push(NormalizedEvent::book_delta(
            ts_ns,
            ts_ns,
            seq,
            seq.saturating_sub(1),
            SymbolId(1),
            venue,
            Side::Ask,
            Price(ask),
            Qty(aq),
            FLAG_LAST_IN_BATCH,
        ));
    }

    fn build_synthetic_lead_lag_stream() -> Vec<NormalizedEvent> {
        let mut evs = Vec::new();
        let mut seq = 1u64;
        let mut bn_bid = 9_500_000i64;
        let mut bn_ask = 9_500_200i64;
        let mut hl_bid = 9_500_000i64;
        let mut hl_ask = 9_500_200i64;
        let mut t = 1_000_000_000u64;

        // Seed both books cleanly.
        push_bbo(
            &mut evs,
            Venue::BinanceUsdm,
            t,
            seq,
            None,
            None,
            bn_bid,
            100_000,
            bn_ask,
            100_000,
        );
        seq += 1;
        let mut prev_bn = Some((bn_bid, bn_ask));
        push_bbo(
            &mut evs,
            Venue::Hyperliquid,
            t + 1_000_000,
            seq,
            None,
            None,
            hl_bid,
            100_000,
            hl_ask,
            100_000,
        );
        seq += 1;
        let mut prev_hl = Some((hl_bid, hl_ask));

        // 80 cycles where Binance moves 20ms BEFORE Hyperliquid by +/-500 ticks (~5.2 bps).
        let mut rng = 0x51a7_c0de_u64;
        for _ in 0..80 {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let dir = if (rng >> 63) == 1 { 1i64 } else { -1i64 };
            let step = dir * 500;
            // Clamp to stay safely inside FlatBook window.
            let next_bn_bid = (bn_bid + step).clamp(9_490_000, 9_510_000);
            let delta = next_bn_bid - bn_bid;
            bn_bid = next_bn_bid;
            bn_ask = bn_bid + 200;

            t += 200_000_000;
            push_bbo(
                &mut evs,
                Venue::BinanceUsdm,
                t,
                seq,
                prev_bn.map(|p| p.0),
                prev_bn.map(|p| p.1),
                bn_bid,
                100_000,
                bn_ask,
                100_000,
            );
            seq += 1;
            prev_bn = Some((bn_bid, bn_ask));

            // Quiet HL quote refresh at +12ms (before HL catches up at +30ms) so +10ms resolves
            // strictly before the lagged move (zero look-ahead), while +50ms resolves at +60ms.
            push_bbo(
                &mut evs,
                Venue::Hyperliquid,
                t + 12_000_000,
                seq,
                prev_hl.map(|p| p.0),
                prev_hl.map(|p| p.1),
                hl_bid,
                100_000,
                hl_ask,
                100_000,
            );
            seq += 1;

            // Hyperliquid catches up 30ms later with a trade hitting the stale quote side.
            if delta != 0 {
                let trade_px = if delta < 0 { hl_bid } else { hl_ask };
                let trade_side = if delta < 0 { Side::Ask } else { Side::Bid };
                evs.push(NormalizedEvent {
                    ts_exchange_ns: t + 29_000_000,
                    ts_recv_ns: t + 29_000_000,
                    seq,
                    prev_seq: seq - 1,
                    price: Price(trade_px),
                    qty: Qty(150_000),
                    symbol_id: SymbolId(1),
                    kind: EventKind::Trade,
                    side: trade_side,
                    venue: Venue::Hyperliquid,
                    flags: 0,
                    _pad: [0u8; 8],
                });
                seq += 1;
            }
            hl_bid += delta;
            hl_ask = hl_bid + 200;
            push_bbo(
                &mut evs,
                Venue::Hyperliquid,
                t + 30_000_000,
                seq,
                prev_hl.map(|p| p.0),
                prev_hl.map(|p| p.1),
                hl_bid,
                100_000,
                hl_ask,
                100_000,
            );
            seq += 1;
            prev_hl = Some((hl_bid, hl_ask));
            push_bbo(
                &mut evs,
                Venue::Hyperliquid,
                t + 60_000_000,
                seq,
                prev_hl.map(|p| p.0),
                prev_hl.map(|p| p.1),
                hl_bid,
                100_000,
                hl_ask,
                100_000,
            );
            seq += 1;
        }
        evs
    }

    #[test]
    fn hyperliquid_snapshot_reset_preserves_lead_lag_state() {
        let bn = VenueBookState::new(false);
        let mut hl = VenueBookState::new(false);
        let mut bn_to_hl = DirectionTracker::default();
        let make_snap = |ts: u64, seq: u64, bid: i64, ask: i64| -> Vec<NormalizedEvent> {
            vec![
                NormalizedEvent {
                    ts_exchange_ns: ts,
                    ts_recv_ns: ts,
                    seq,
                    prev_seq: seq.saturating_sub(1),
                    price: Price(0),
                    qty: Qty::ZERO,
                    symbol_id: SymbolId(1),
                    kind: EventKind::BookReset,
                    side: Side::Bid,
                    venue: Venue::Hyperliquid,
                    flags: 0,
                    _pad: [0u8; 8],
                },
                NormalizedEvent {
                    ts_exchange_ns: ts,
                    ts_recv_ns: ts,
                    seq,
                    prev_seq: seq,
                    price: Price(bid),
                    qty: Qty(100_000),
                    symbol_id: SymbolId(1),
                    kind: EventKind::SnapshotLevel,
                    side: Side::Bid,
                    venue: Venue::Hyperliquid,
                    flags: 0,
                    _pad: [0u8; 8],
                },
                NormalizedEvent {
                    ts_exchange_ns: ts,
                    ts_recv_ns: ts,
                    seq,
                    prev_seq: seq,
                    price: Price(ask),
                    qty: Qty(100_000),
                    symbol_id: SymbolId(1),
                    kind: EventKind::SnapshotLevel,
                    side: Side::Ask,
                    venue: Venue::Hyperliquid,
                    flags: 0,
                    _pad: [0u8; 8],
                },
                NormalizedEvent {
                    ts_exchange_ns: ts,
                    ts_recv_ns: ts,
                    seq,
                    prev_seq: seq,
                    price: Price(0),
                    qty: Qty::ZERO,
                    symbol_id: SymbolId(1),
                    kind: EventKind::SnapshotEnd,
                    side: Side::Bid,
                    venue: Venue::Hyperliquid,
                    flags: 0,
                    _pad: [0u8; 8],
                },
            ]
        };

        for ev in make_snap(1_000_000_000, 1, 9_500_000, 9_500_100) {
            let (_, _, hard_reset) = hl.apply(&ev, ev.ts_recv_ns, 100.0);
            assert!(!hard_reset);
        }
        bn_to_hl.push_signal(1_010_000_000, hl.mid_usd(100.0).unwrap(), 1.5, 0.8);
        for ev in make_snap(1_100_000_000, 2, 9_501_000, 9_501_100) {
            let (updated, _, hard_reset) = hl.apply(&ev, ev.ts_recv_ns, 100.0);
            assert!(!hard_reset);
            if updated {
                bn_to_hl.resolve(ev.ts_recv_ns, hl.mid_usd(100.0).unwrap());
            }
        }
        assert!(
            hl.signal.ret_bps > 0.0,
            "expected HL ret_bps preserved across snapshot BookReset, got {}",
            hl.signal.ret_bps
        );
        assert_eq!(bn_to_hl.mid_resolved[1].len(), 1);
        assert!(bn_to_hl.mid_resolved[1][0].1 > 0.0);
        let _ = bn.mid_usd(100.0);
    }

    #[test]
    fn lead_lag_ic_detects_leader_and_zero_look_ahead() {
        let evs = build_synthetic_lead_lag_stream();
        let cfg = ResearchConfig {
            price_decimals: 2,
            qty_decimals: 5,
            ..ResearchConfig::default()
        };
        let rep = analyze_cross_venue_lead_lag(&evs, &cfg);
        assert!(rep.binance_events > 0 && rep.hyperliquid_events > 0);

        // +10ms horizon has NOT seen the 20ms-lagged HL move yet (strict zero look-ahead).
        let bn_hl_10 = rep.bn_to_hl.horizons[0].mid_ic.unwrap_or(0.0);
        // +50ms horizon captures the full 20ms-lagged catch-up.
        let bn_hl_50 = rep.bn_to_hl.horizons[1].mid_ic.unwrap_or(0.0);
        let hl_bn_50 = rep.hl_to_bn.horizons[1].mid_ic.unwrap_or(0.0);
        assert!(
            bn_hl_50 > 0.5,
            "expected BN->HL +50ms IC > 0.5, got {bn_hl_50:.3}"
        );
        assert!(
            bn_hl_50 > bn_hl_10 + 0.25,
            "expected +50ms ({bn_hl_50:.3}) >> +10ms ({bn_hl_10:.3}) under zero look-ahead"
        );
        assert!(
            hl_bn_50.abs() < 0.35,
            "expected reverse HL->BN +50ms IC near 0, got {hl_bn_50:.3}"
        );
    }

    #[test]
    fn cross_venue_dmm_cancels_before_laggard_sweep() {
        let evs = build_synthetic_lead_lag_stream();
        let cfg = ResearchConfig {
            price_decimals: 2,
            qty_decimals: 5,
            ..ResearchConfig::default()
        };
        let params = CrossVenueMmParams {
            leader_cancel_bps: 0.2,
            leader_ofi_thresh: 0.2,
            ..CrossVenueMmParams::default()
        };
        let single = run_single_venue_on_laggard(&evs, Venue::Hyperliquid, Venue::BinanceUsdm, &cfg);
        let cross = run_cross_venue_strategy(&evs, Venue::Hyperliquid, Venue::BinanceUsdm, params, &cfg);

        assert!(single.stats.fills > 0, "baseline should suffer toxic fills");
        let single_adv = single.markout.all.horizons[0].adverse_selection_usd;
        let cross_adv = cross.markout.all.horizons[0].adverse_selection_usd;
        assert!(
            cross.stats.fills < single.stats.fills || cross_adv < single_adv,
            "expected cross-venue defense to avoid toxic sweeps: single=(fills={}, adv={single_adv:.2}) cross=(fills={}, adv={cross_adv:.2})",
            single.stats.fills,
            cross.stats.fills
        );
    }

    #[test]
    fn cross_venue_sweep_is_deterministic() {
        let evs = build_synthetic_lead_lag_stream();
        let cfg = ResearchConfig {
            price_decimals: 2,
            qty_decimals: 5,
            bar_every_ticks: 1,
            ..ResearchConfig::default()
        };
        let split_cfg = SplitConfig {
            n_blocks: 4,
            purge_bars: 2,
            purge_ns: 0,
            embargo_events: 5,
        };
        let a = run_cross_venue_sweep(&evs, Venue::Hyperliquid, Venue::BinanceUsdm, &cfg, split_cfg);
        let b = run_cross_venue_sweep(&evs, Venue::Hyperliquid, Venue::BinanceUsdm, &cfg, split_cfg);
        assert_eq!(a.k_trials, 54);
        assert_eq!(a, b);
    }
}
