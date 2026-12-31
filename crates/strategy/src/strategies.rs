use lob_core::{Price, Qty, Side, SymbolId};
use lob_oms::{ClOrdId, Oms, OrderRequest, OrderState};
use lob_replay::StrategyAction;
use lob_vol::{OptionKind, VolSurface, greeks_b76, price_b76, sample_btc_chain};
use std::collections::VecDeque;

#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum StrategyId {
    OfiMicro,
    AvellanedaStoikov,
    IchimokuGex,
    Black76GammaScalp,
    KalmanOu,
    OfiDefensiveMm,
}

impl StrategyId {
    /// Original 5 live lanes preserved for `StrategyArena` and GPUI `Strategy Lab`.
    pub const ALL: [Self; 5] = [
        Self::OfiMicro,
        Self::AvellanedaStoikov,
        Self::IchimokuGex,
        Self::Black76GammaScalp,
        Self::KalmanOu,
    ];

    /// Extended 6 research strategies including [`Self::OfiDefensiveMm`].
    pub const RESEARCH_ALL: [Self; 6] = [
        Self::OfiMicro,
        Self::AvellanedaStoikov,
        Self::IchimokuGex,
        Self::Black76GammaScalp,
        Self::KalmanOu,
        Self::OfiDefensiveMm,
    ];

    pub const fn idx(self) -> usize {
        match self {
            Self::OfiMicro => 0,
            Self::AvellanedaStoikov => 1,
            Self::IchimokuGex => 2,
            Self::Black76GammaScalp => 3,
            Self::KalmanOu => 4,
            Self::OfiDefensiveMm => 5,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::OfiMicro => "OFI / Microprice",
            Self::AvellanedaStoikov => "Avellaneda-Stoikov",
            Self::IchimokuGex => "Ichimoku + GEX",
            Self::Black76GammaScalp => "Black-76 Gamma",
            Self::KalmanOu => "Kalman / OU MR",
            Self::OfiDefensiveMm => "OFI Defensive MM",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::OfiMicro => "OFI",
            Self::AvellanedaStoikov => "A-S",
            Self::IchimokuGex => "ICHI",
            Self::Black76GammaScalp => "B76G",
            Self::KalmanOu => "OU",
            Self::OfiDefensiveMm => "DMM",
        }
    }
}

/// Optional intentional compute-bottleneck stress probe for latency profiling.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub enum BottleneckProbe {
    #[default]
    Off,
    InlineSviRefit,
    MonteCarlo(usize),
}

impl BottleneckProbe {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::InlineSviRefit => "SVI",
            Self::MonteCarlo(_) => "MC 2k",
        }
    }
}

/// Itô's Lemma PnL attribution for the synthetic Black-76 Delta-Gamma Scalp lane.
#[derive(Copy, Clone, PartialEq, Debug, Default)]
pub struct ItoAttribution {
    pub delta_pnl: f64,
    pub gamma_pnl: f64,
    pub theta_pnl: f64,
    pub vega_pnl: f64,
    pub hedge_pnl: f64,
    pub net_delta: f64,
    pub option_mtm: f64,
}

#[derive(Copy, Clone, Debug)]
pub struct MarketSnapshot {
    pub ts_ns: u64,
    pub best_bid: i64,
    pub best_ask: i64,
    pub best_bid_qty: i64,
    pub best_ask_qty: i64,
    /// Top-5 bid `(price_ticks, qty_lots)` levels ordered best-to-worst (`(0, 0)` if absent).
    pub top_bids: [(i64, i64); 5],
    /// Top-5 ask `(price_ticks, qty_lots)` levels ordered best-to-worst (`(0, 0)` if absent).
    pub top_asks: [(i64, i64); 5],
    pub mid_usd: f64,
    pub micro_usd: f64,
    pub obi_ppm: i32,
    pub last_trade_px: Option<i64>,
    pub last_trade_qty: i64,
    pub last_trade_is_buy: bool,
    pub atm_iv: f64,
    pub gex_long_gamma: bool,
    pub pdec: u8,
    pub qdec: u8,
}

pub trait LiveStrategy {
    fn id(&self) -> StrategyId;
    /// Evaluates one tick, pushes `StrategyAction`s, returns normalized signal `s_t` for IC.
    fn on_tick(
        &mut self,
        snap: &MarketSnapshot,
        oms: &Oms,
        out: &mut Vec<StrategyAction>,
    ) -> f64;
    fn extra_mtm_pnl(&self) -> f64 {
        0.0
    }
    fn ito_attribution(&self) -> Option<ItoAttribution> {
        None
    }
    fn reset(&mut self);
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

#[allow(clippy::too_many_arguments)]
#[inline]
fn step_target_position(
    active_bid: &mut Option<(ClOrdId, Price)>,
    active_ask: &mut Option<(ClOrdId, Price)>,
    next_id: &mut u64,
    oms: &Oms,
    snap: &MarketSnapshot,
    target_btc: f64,
    quote_btc: f64,
    out: &mut Vec<StrategyAction>,
) {
    let q_scale = 10f64.powi(i32::from(snap.qdec));
    let target_lots = (target_btc * q_scale).round() as i64;
    let diff = target_lots - oms.net_position();
    let min_lot = btc_to_lots(0.02, snap.qdec);
    let quote_lots = btc_to_lots(quote_btc, snap.qdec);
    if diff >= min_lot {
        cancel_side_order(active_ask, oms, out);
        let qty = diff.min(quote_lots);
        replace_side_order(active_bid, next_id, oms, Side::Bid, snap.best_bid, qty, out);
    } else if diff <= -min_lot {
        cancel_side_order(active_bid, oms, out);
        let qty = (-diff).min(quote_lots);
        replace_side_order(active_ask, next_id, oms, Side::Ask, snap.best_ask, qty, out);
    } else {
        cancel_side_order(active_bid, oms, out);
        cancel_side_order(active_ask, oms, out);
    }
}

/// Distance-weighted multi-level (`L1..L5`) Cont–Kukanov–Stoikov OFI tracker.
/// Level weights decay exponentially: `w_l = exp(-lambda * l)` for `l = 0..5`.
#[derive(Copy, Clone, Debug)]
pub struct MultiLevelOfi {
    weights: [f64; 5],
    alpha: f64,
    prev_bids: [(i64, i64); 5],
    prev_asks: [(i64, i64); 5],
    initialized: bool,
    ewma: f64,
}

impl MultiLevelOfi {
    pub fn new(lambda: f64, alpha: f64) -> Self {
        let lam = lambda.max(0.0);
        let weights = [
            1.0,
            (-lam).exp(),
            (-2.0 * lam).exp(),
            (-3.0 * lam).exp(),
            (-4.0 * lam).exp(),
        ];
        Self {
            weights,
            alpha: alpha.clamp(1e-4, 1.0),
            prev_bids: [(0, 0); 5],
            prev_asks: [(0, 0); 5],
            initialized: false,
            ewma: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.prev_bids = [(0, 0); 5];
        self.prev_asks = [(0, 0); 5];
        self.initialized = false;
        self.ewma = 0.0;
    }

    #[inline]
    pub fn update(&mut self, bids: &[(i64, i64); 5], asks: &[(i64, i64); 5], trade_push: f64) -> f64 {
        let mut ofi_num = 0.0;
        let mut depth_den = 0.0;
        if self.initialized {
            for l in 0..5 {
                let w = self.weights[l];
                let (p_bb, q_bb) = self.prev_bids[l];
                let (c_bb, cq_bb) = bids[l];
                if !(p_bb == 0 && q_bb == 0 && c_bb == 0 && cq_bb == 0) {
                    if c_bb > p_bb {
                        ofi_num += w * cq_bb as f64;
                    } else if c_bb == p_bb {
                        ofi_num += w * (cq_bb - q_bb) as f64;
                    } else {
                        ofi_num -= w * q_bb as f64;
                    }
                    depth_den += w * cq_bb.max(0) as f64;
                }

                let (p_ba, q_ba) = self.prev_asks[l];
                let (c_ba, cq_ba) = asks[l];
                if !(p_ba == 0 && q_ba == 0 && c_ba == 0 && cq_ba == 0) {
                    if p_ba == 0 {
                        ofi_num -= w * cq_ba as f64;
                    } else if c_ba == 0 {
                        ofi_num += w * q_ba as f64;
                    } else if c_ba < p_ba {
                        ofi_num -= w * cq_ba as f64;
                    } else if c_ba == p_ba {
                        ofi_num -= w * (cq_ba - q_ba) as f64;
                    } else {
                        ofi_num += w * q_ba as f64;
                    }
                    depth_den += w * cq_ba.max(0) as f64;
                }
            }
        } else {
            self.initialized = true;
            for l in 0..5 {
                depth_den += self.weights[l] * (bids[l].1.max(0) + asks[l].1.max(0)) as f64;
            }
        }
        self.prev_bids = *bids;
        self.prev_asks = *asks;
        let norm = depth_den.max(1.0);
        let raw = (ofi_num + 0.5 * trade_push) / norm;
        self.ewma = (1.0 - self.alpha) * self.ewma + self.alpha * raw;
        self.ewma
    }
}

/// Tunable parameters for [`OfiMicroStrategy`].
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct OfiParams {
    pub ewma_alpha: f64,
    pub ofi_weight: f64,
    pub micro_weight: f64,
    pub obi_weight: f64,
    pub entry_threshold: f64,
    pub size_mult: f64,
    /// When `Some(lambda)`, use distance-weighted `L1..L5` OFI instead of `L1`-only.
    pub depth_decay_lambda: Option<f64>,
}

impl Default for OfiParams {
    fn default() -> Self {
        Self {
            ewma_alpha: 0.20,
            ofi_weight: 0.45,
            micro_weight: 0.35,
            obi_weight: 0.20,
            entry_threshold: 0.08,
            size_mult: 1.2,
            depth_decay_lambda: None,
        }
    }
}

impl OfiParams {
    /// Deterministic 54-config grid (`3 x 3 x 3 x 2`) preserving weight sum `1.0`.
    pub fn sweep_grid() -> Vec<Self> {
        let mut out = Vec::with_capacity(54);
        for &ewma_alpha in &[0.10, 0.20, 0.35] {
            for &ofi_weight in &[0.30, 0.45, 0.65] {
                let rem = 1.0 - ofi_weight;
                let micro_weight = rem * (0.35 / 0.55);
                let obi_weight = rem * (0.20 / 0.55);
                for &entry_threshold in &[0.04, 0.08, 0.16] {
                    for &size_mult in &[0.8, 1.4] {
                        out.push(Self {
                            ewma_alpha,
                            ofi_weight,
                            micro_weight,
                            obi_weight,
                            entry_threshold,
                            size_mult,
                            depth_decay_lambda: None,
                        });
                    }
                }
            }
        }
        out
    }

    pub fn label(&self) -> String {
        format!(
            "OFI(a={:.2},w={:.2},th={:.2},sz={:.1})",
            self.ewma_alpha, self.ofi_weight, self.entry_threshold, self.size_mult
        )
    }
}

/// 1. Cont–Kukanov–Stoikov Order Flow Imbalance + Microprice + Trade Flow.
pub struct OfiMicroStrategy {
    params: OfiParams,
    next_id: u64,
    prev_bb: Option<(i64, i64)>,
    prev_ba: Option<(i64, i64)>,
    ml_ofi: Option<MultiLevelOfi>,
    ofi_ewma: f64,
    active_bid: Option<(ClOrdId, Price)>,
    active_ask: Option<(ClOrdId, Price)>,
}

impl Default for OfiMicroStrategy {
    fn default() -> Self {
        Self::new()
    }
}

impl OfiMicroStrategy {
    pub fn new() -> Self {
        Self::with_params(OfiParams::default())
    }

    pub fn with_params(params: OfiParams) -> Self {
        Self {
            params,
            next_id: 1,
            prev_bb: None,
            prev_ba: None,
            ml_ofi: params
                .depth_decay_lambda
                .map(|lam| MultiLevelOfi::new(lam, params.ewma_alpha)),
            ofi_ewma: 0.0,
            active_bid: None,
            active_ask: None,
        }
    }
}

impl LiveStrategy for OfiMicroStrategy {
    fn id(&self) -> StrategyId {
        StrategyId::OfiMicro
    }

    fn on_tick(
        &mut self,
        snap: &MarketSnapshot,
        oms: &Oms,
        out: &mut Vec<StrategyAction>,
    ) -> f64 {
        let trade_push = if snap.last_trade_px.is_some() {
            if snap.last_trade_is_buy {
                snap.last_trade_qty as f64
            } else {
                -(snap.last_trade_qty as f64)
            }
        } else {
            0.0
        };

        if let Some(ml) = self.ml_ofi.as_mut() {
            self.ofi_ewma = ml.update(&snap.top_bids, &snap.top_asks, trade_push);
        } else {
            let mut ofi = 0.0;
            if let Some((p_bb, q_bb)) = self.prev_bb {
                if snap.best_bid > p_bb {
                    ofi += snap.best_bid_qty as f64;
                } else if snap.best_bid == p_bb {
                    ofi += (snap.best_bid_qty - q_bb) as f64;
                } else {
                    ofi -= q_bb as f64;
                }
            }
            if let Some((p_ba, q_ba)) = self.prev_ba {
                if snap.best_ask < p_ba {
                    ofi -= snap.best_ask_qty as f64;
                } else if snap.best_ask == p_ba {
                    ofi -= (snap.best_ask_qty - q_ba) as f64;
                } else {
                    ofi += q_ba as f64;
                }
            }
            self.prev_bb = Some((snap.best_bid, snap.best_bid_qty));
            self.prev_ba = Some((snap.best_ask, snap.best_ask_qty));

            let norm = (snap.best_bid_qty + snap.best_ask_qty).max(1) as f64;
            let a = self.params.ewma_alpha;
            self.ofi_ewma = (1.0 - a) * self.ofi_ewma + a * ((ofi + 0.5 * trade_push) / norm);
        }

        let spread_usd = (snap.mid_usd - (snap.best_bid as f64) / 10f64.powi(i32::from(snap.pdec)))
            .abs()
            .max(1e-4)
            * 2.0;
        let micro_sig = ((snap.micro_usd - snap.mid_usd) / spread_usd).clamp(-1.0, 1.0);
        let obi_sig = (snap.obi_ppm as f64 / 1_000_000.0).clamp(-1.0, 1.0);
        let signal = (self.params.ofi_weight * self.ofi_ewma
            + self.params.micro_weight * micro_sig
            + self.params.obi_weight * obi_sig)
            .clamp(-2.0, 2.0);
        let target_btc = if signal.abs() > self.params.entry_threshold {
            (signal * self.params.size_mult).clamp(-1.5, 1.5)
        } else {
            0.0
        };
        step_target_position(
            &mut self.active_bid,
            &mut self.active_ask,
            &mut self.next_id,
            oms,
            snap,
            target_btc,
            0.2,
            out,
        );
        signal
    }

    fn reset(&mut self) {
        let params = self.params;
        *self = Self::with_params(params);
    }
}

/// Tunable parameters for [`AvellanedaStoikovStrategy`].
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct AsParams {
    pub gamma_rel: f64,
    pub kappa_rel: f64,
    pub tau_ticks: f64,
    pub cooldown: u32,
}

impl Default for AsParams {
    fn default() -> Self {
        Self {
            gamma_rel: 5.0,
            kappa_rel: 150_000.0,
            tau_ticks: 300.0,
            cooldown: 3,
        }
    }
}

impl AsParams {
    /// Deterministic 54-config grid (`3 x 3 x 3 x 2`).
    pub fn sweep_grid() -> Vec<Self> {
        let mut out = Vec::with_capacity(54);
        for &gamma_rel in &[1.0, 5.0, 15.0] {
            for &kappa_rel in &[50_000.0, 150_000.0, 400_000.0] {
                for &tau_ticks in &[100.0, 300.0, 900.0] {
                    for &cooldown in &[1u32, 4u32] {
                        out.push(Self {
                            gamma_rel,
                            kappa_rel,
                            tau_ticks,
                            cooldown,
                        });
                    }
                }
            }
        }
        out
    }

    pub fn label(&self) -> String {
        format!(
            "AS(g={:.0},k={:.0}k,t={:.0},cd={})",
            self.gamma_rel,
            self.kappa_rel / 1_000.0,
            self.tau_ticks,
            self.cooldown
        )
    }
}

/// 2. Avellaneda–Stoikov Market Maker (Itô / HJB reservation price & optimal spread).
pub struct AvellanedaStoikovStrategy {
    params: AsParams,
    next_id: u64,
    prev_mid: Option<f64>,
    ewma_var: f64,
    /// Dimensionless CARA risk aversion (`gamma = gamma_rel / mid_usd`, units `1 / USD`).
    gamma_rel: f64,
    /// Dimensionless order-book intensity decay (`kappa = kappa_rel / mid_usd`, units `1 / USD`).
    kappa_rel: f64,
    active_bid: Option<(ClOrdId, Price)>,
    active_ask: Option<(ClOrdId, Price)>,
    cooldown: u32,
}

impl Default for AvellanedaStoikovStrategy {
    fn default() -> Self {
        Self::new()
    }
}

impl AvellanedaStoikovStrategy {
    pub fn new() -> Self {
        Self::with_params(AsParams::default())
    }

    pub fn with_params(params: AsParams) -> Self {
        Self {
            params,
            next_id: 1,
            prev_mid: None,
            ewma_var: 1e-8,
            gamma_rel: params.gamma_rel,
            kappa_rel: params.kappa_rel,
            active_bid: None,
            active_ask: None,
            cooldown: 0,
        }
    }
}

impl LiveStrategy for AvellanedaStoikovStrategy {
    fn id(&self) -> StrategyId {
        StrategyId::AvellanedaStoikov
    }

    fn on_tick(
        &mut self,
        snap: &MarketSnapshot,
        oms: &Oms,
        out: &mut Vec<StrategyAction>,
    ) -> f64 {
        let scale = 10f64.powi(i32::from(snap.pdec));
        if let Some(pm) = self.prev_mid
            && pm > 0.0
        {
            let ret = (snap.mid_usd - pm) / pm;
            self.ewma_var = (0.94 * self.ewma_var + 0.06 * ret * ret).max(1e-10);
        }
        self.prev_mid = Some(snap.mid_usd);

        let q_btc = (oms.net_position() as f64) / 10f64.powi(i32::from(snap.qdec));
        // `ewma_var` is per-tick return variance; express horizon in matching ticks (~24s-60s).
        let tau_ticks = self.params.tau_ticks;
        let mid_safe = snap.mid_usd.max(1.0);
        let gamma = self.gamma_rel / mid_safe;
        let kappa = self.kappa_rel / mid_safe;
        let sigma_usd_sq = self.ewma_var * mid_safe * mid_safe;
        let inv_skew_usd =
            (q_btc * gamma * sigma_usd_sq * tau_ticks).clamp(-10.0 / scale, 10.0 / scale);
        let reservation_usd = snap.mid_usd - inv_skew_usd;
        let opt_spread_usd = (gamma * sigma_usd_sq * tau_ticks
            + (2.0 / gamma) * (1.0 + gamma / kappa).ln())
        .max(2.0 / scale);
        let half_ticks = (0.5 * opt_spread_usd * scale).round().clamp(1.0, 10.0) as i64;
        let res_ticks = (reservation_usd * scale).round() as i64;

        let bid_px = (res_ticks - half_ticks).clamp(snap.best_bid - 10, snap.best_bid);
        let ask_px = (res_ticks + half_ticks).clamp(snap.best_ask, snap.best_ask + 10);
        let quote_qty = btc_to_lots(0.2, snap.qdec);
        let max_pos = btc_to_lots(2.0, snap.qdec);
        let pos = oms.net_position();
        if self.cooldown > 0 {
            self.cooldown -= 1;
        } else {
            self.cooldown = self.params.cooldown;
            if pos < max_pos {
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
            } else {
                cancel_side_order(&mut self.active_bid, oms, out);
            }
            if pos > -max_pos {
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
            } else {
                cancel_side_order(&mut self.active_ask, oms, out);
            }
        }

        let norm_spread = opt_spread_usd.clamp(2.0 / scale, 20.0 / scale);
        ((reservation_usd - snap.mid_usd) / norm_spread).clamp(-2.0, 2.0)
    }

    fn reset(&mut self) {
        let params = self.params;
        *self = Self::with_params(params);
    }
}

/// 3. Ichimoku Cloud + GEX Regime Gate (trend/breakout sized by dealer gamma regime).
pub struct IchimokuRegimeStrategy {
    next_id: u64,
    mids: VecDeque<f64>,
    active_bid: Option<(ClOrdId, Price)>,
    active_ask: Option<(ClOrdId, Price)>,
}

impl Default for IchimokuRegimeStrategy {
    fn default() -> Self {
        Self::new()
    }
}

impl IchimokuRegimeStrategy {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            mids: VecDeque::with_capacity(84),
            active_bid: None,
            active_ask: None,
        }
    }

    fn midpoint_at(&self, end: usize, n: usize) -> f64 {
        let end = end.min(self.mids.len());
        let start = end.saturating_sub(n);
        let mut hi = f64::NEG_INFINITY;
        let mut lo = f64::INFINITY;
        for &m in self.mids.range(start..end) {
            if m > hi {
                hi = m;
            }
            if m < lo {
                lo = m;
            }
        }
        0.5 * (hi + lo)
    }
}

impl LiveStrategy for IchimokuRegimeStrategy {
    fn id(&self) -> StrategyId {
        StrategyId::IchimokuGex
    }

    fn on_tick(
        &mut self,
        snap: &MarketSnapshot,
        oms: &Oms,
        out: &mut Vec<StrategyAction>,
    ) -> f64 {
        let mid_usd = snap.micro_usd;
        if self.mids.len() >= 80 {
            self.mids.pop_front();
        }
        self.mids.push_back(mid_usd);
        let len = self.mids.len();
        if len < 4 {
            return 0.0;
        }
        let tenkan = self.midpoint_at(len, 9);
        let kijun = self.midpoint_at(len, 26);
        // Current Kumo cloud is Senkou Span A/B displaced +26 periods forward (evaluated at t - 26).
        let kumo_end = len.saturating_sub(26).max(1);
        let span_a = 0.5 * (self.midpoint_at(kumo_end, 9) + self.midpoint_at(kumo_end, 26));
        let span_b = self.midpoint_at(kumo_end, 52);
        let kumo_mid = 0.5 * (span_a + span_b);
        let p_scale = 10f64.powi(i32::from(snap.pdec));
        let ba_spread_usd = (((snap.best_ask - snap.best_bid).max(1) as f64) / p_scale).max(0.10);

        let trend_sig = ((tenkan - kijun) / ba_spread_usd).clamp(-2.0, 2.0);
        let dist_kumo = ((mid_usd - kumo_mid) / ba_spread_usd).clamp(-2.0, 2.0);
        let signal = (0.60 * trend_sig + 0.40 * dist_kumo).clamp(-2.0, 2.0);
        let gex_mult = if snap.gex_long_gamma { 0.65 } else { 1.15 };

        let target_btc = if signal.abs() > 0.08 {
            (signal * gex_mult).clamp(-1.5, 1.5)
        } else {
            0.0
        };
        step_target_position(
            &mut self.active_bid,
            &mut self.active_ask,
            &mut self.next_id,
            oms,
            snap,
            target_btc,
            0.2,
            out,
        );
        signal
    }

    fn reset(&mut self) {
        *self = Self::new();
    }
}

/// 4. Synthetic Black-76 Dynamic Delta-Gamma Scalp (Itô's Lemma attribution).
pub struct Black76GammaScalpStrategy {
    next_id: u64,
    strike: Option<f64>,
    entry_opt_val: f64,
    entry_iv: f64,
    t_years: f64,
    prev_spot: Option<f64>,
    prev_iv: Option<f64>,
    prev_opt_delta: Option<f64>,
    prev_opt_gamma: Option<f64>,
    prev_opt_theta: Option<f64>,
    prev_opt_vega: Option<f64>,
    prev_ts_ns: Option<u64>,
    delta_pnl: f64,
    gamma_pnl: f64,
    theta_pnl: f64,
    vega_pnl: f64,
    last_delta: f64,
    last_opt_mtm: f64,
    last_hedge_pnl: f64,
    hedge_cooldown: u32,
    active_hedge: Option<(ClOrdId, Price)>,
}

impl Default for Black76GammaScalpStrategy {
    fn default() -> Self {
        Self::new()
    }
}

impl Black76GammaScalpStrategy {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            strike: None,
            entry_opt_val: 0.0,
            entry_iv: 0.55,
            t_years: 2.0 / (365.0 * 24.0),
            prev_spot: None,
            prev_iv: None,
            prev_opt_delta: None,
            prev_opt_gamma: None,
            prev_opt_theta: None,
            prev_opt_vega: None,
            prev_ts_ns: None,
            delta_pnl: 0.0,
            gamma_pnl: 0.0,
            theta_pnl: 0.0,
            vega_pnl: 0.0,
            last_delta: 0.0,
            last_opt_mtm: 0.0,
            last_hedge_pnl: 0.0,
            hedge_cooldown: 0,
            active_hedge: None,
        }
    }
}

impl LiveStrategy for Black76GammaScalpStrategy {
    fn id(&self) -> StrategyId {
        StrategyId::Black76GammaScalp
    }

    fn on_tick(
        &mut self,
        snap: &MarketSnapshot,
        oms: &Oms,
        out: &mut Vec<StrategyAction>,
    ) -> f64 {
        let spot = snap.mid_usd;
        let iv = snap.atm_iv.clamp(0.15, 2.5);
        let k = *self.strike.get_or_insert(spot);

        if self.entry_opt_val <= 0.0 {
            self.entry_iv = iv;
            self.entry_opt_val = price_b76(OptionKind::Call, spot, k, self.t_years, iv, 1.0)
                + price_b76(OptionKind::Put, spot, k, self.t_years, iv, 1.0);
        }

        let dt_years = if let Some(pts) = self.prev_ts_ns {
            (snap.ts_ns.saturating_sub(pts) as f64) / (365.0 * 86_400.0 * 1e9)
        } else {
            0.0
        };
        let prev_t = self.t_years;
        self.t_years = (self.t_years - dt_years).max(0.15 / (365.0 * 24.0));
        let effective_dt = prev_t - self.t_years;

        let gc = greeks_b76(OptionKind::Call, spot, k, self.t_years, iv, 1.0);
        let gp = greeks_b76(OptionKind::Put, spot, k, self.t_years, iv, 1.0);
        let opt_delta = gc.delta + gp.delta;
        let opt_gamma = gc.gamma + gp.gamma;
        let opt_vega = gc.vega + gp.vega;
        let opt_theta = gc.theta + gp.theta;

        if let (Some(ps), Some(piv), Some(pd), Some(pg), Some(pt), Some(pv)) = (
            self.prev_spot,
            self.prev_iv,
            self.prev_opt_delta,
            self.prev_opt_gamma,
            self.prev_opt_theta,
            self.prev_opt_vega,
        ) {
            let ds = spot - ps;
            let div = iv - piv;
            self.delta_pnl += pd * ds;
            self.gamma_pnl += 0.5 * pg * ds * ds;
            self.theta_pnl += pt * effective_dt;
            self.vega_pnl += pv * div;
        }
        self.prev_spot = Some(spot);
        self.prev_iv = Some(iv);
        self.prev_opt_delta = Some(opt_delta);
        self.prev_opt_gamma = Some(opt_gamma);
        self.prev_opt_theta = Some(opt_theta);
        self.prev_opt_vega = Some(opt_vega);
        self.prev_ts_ns = Some(snap.ts_ns);

        let cur_opt_val = price_b76(OptionKind::Call, spot, k, self.t_years, iv, 1.0)
            + price_b76(OptionKind::Put, spot, k, self.t_years, iv, 1.0);
        self.last_opt_mtm = cur_opt_val - self.entry_opt_val;

        let q_scale = 10f64.powi(i32::from(snap.qdec));
        let perp_delta = (oms.net_position() as f64) / q_scale;
        let net_delta = opt_delta + perp_delta;
        self.last_delta = net_delta;

        // Exact delta-hedge with 0.004 BTC deadband (2H 0DTE straddle responds to $4-$10 moves).
        if self.hedge_cooldown > 0 {
            self.hedge_cooldown -= 1;
        } else {
            let target_qty = (net_delta.abs() * q_scale).round() as i64;
            let min_band_lots = (0.004 * q_scale).round().max(1.0) as i64;
            if target_qty >= min_band_lots {
                let qty = target_qty.min(btc_to_lots(0.8, snap.qdec));
                let (side, px) = if net_delta > 0.0 {
                    (Side::Ask, snap.best_bid)
                } else {
                    (Side::Bid, snap.best_ask)
                };
                replace_side_order(
                    &mut self.active_hedge,
                    &mut self.next_id,
                    oms,
                    side,
                    px,
                    qty,
                    out,
                );
                self.hedge_cooldown = 2;
            }
        }
        (-net_delta * 10.0).clamp(-2.0, 2.0)
    }

    fn extra_mtm_pnl(&self) -> f64 {
        self.last_opt_mtm
    }

    fn ito_attribution(&self) -> Option<ItoAttribution> {
        Some(ItoAttribution {
            delta_pnl: self.delta_pnl,
            gamma_pnl: self.gamma_pnl,
            theta_pnl: self.theta_pnl,
            vega_pnl: self.vega_pnl,
            hedge_pnl: self.last_hedge_pnl,
            net_delta: self.last_delta,
            option_mtm: self.last_opt_mtm,
        })
    }

    fn reset(&mut self) {
        *self = Self::new();
    }
}

/// Tunable parameters for [`KalmanOuStrategy`].
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct KalmanParams {
    pub phi: f64,
    pub q_proc: f64,
    pub r_meas: f64,
    pub entry_z: f64,
    pub size_mult: f64,
}

impl Default for KalmanParams {
    fn default() -> Self {
        Self {
            phi: 0.90,
            q_proc: 0.08,
            r_meas: 0.12,
            entry_z: 0.10,
            size_mult: 1.1,
        }
    }
}

impl KalmanParams {
    /// Deterministic 54-config grid (`3 x 3 x 3 x 2`).
    pub fn sweep_grid() -> Vec<Self> {
        let mut out = Vec::with_capacity(54);
        for &phi in &[0.80, 0.90, 0.96] {
            for &q_proc in &[0.03, 0.08, 0.20] {
                for &r_meas in &[0.05, 0.12, 0.30] {
                    for &entry_z in &[0.08, 0.20] {
                        out.push(Self {
                            phi,
                            q_proc,
                            r_meas,
                            entry_z,
                            size_mult: 1.1,
                        });
                    }
                }
            }
        }
        out
    }

    pub fn label(&self) -> String {
        format!(
            "OU(phi={:.2},q={:.2},r={:.2},z={:.2})",
            self.phi, self.q_proc, self.r_meas, self.entry_z
        )
    }
}

/// 5. 2-state Online Kalman / Ornstein–Uhlenbeck Mean-Reversion on `mid - vwap`.
pub struct KalmanOuStrategy {
    params: KalmanParams,
    next_id: u64,
    cum_pv: f64,
    cum_v: f64,
    x_mean: f64,
    x_drift: f64,
    p_var: f64,
    active_bid: Option<(ClOrdId, Price)>,
    active_ask: Option<(ClOrdId, Price)>,
}

impl Default for KalmanOuStrategy {
    fn default() -> Self {
        Self::new()
    }
}

impl KalmanOuStrategy {
    pub fn new() -> Self {
        Self::with_params(KalmanParams::default())
    }

    pub fn with_params(params: KalmanParams) -> Self {
        Self {
            params,
            next_id: 1,
            cum_pv: 0.0,
            cum_v: 0.0,
            x_mean: 0.0,
            x_drift: 0.0,
            p_var: 1.0,
            active_bid: None,
            active_ask: None,
        }
    }
}

impl LiveStrategy for KalmanOuStrategy {
    fn id(&self) -> StrategyId {
        StrategyId::KalmanOu
    }

    fn on_tick(
        &mut self,
        snap: &MarketSnapshot,
        oms: &Oms,
        out: &mut Vec<StrategyAction>,
    ) -> f64 {
        let vol = (snap.last_trade_qty.max(1) as f64) + 1.0;
        self.cum_pv = self.cum_pv * 0.992 + snap.micro_usd * vol;
        self.cum_v = self.cum_v * 0.992 + vol;
        let vwap = self.cum_pv / self.cum_v.max(1.0);
        let p_scale = 10f64.powi(i32::from(snap.pdec));
        let ba_spread_usd = (((snap.best_ask - snap.best_bid).max(1) as f64) / p_scale).max(0.20);
        // Scale-invariant spread relative to top-of-book bid-ask width.
        let spread = ((snap.micro_usd - vwap) / ba_spread_usd).clamp(-10.0, 10.0);

        // 1D Kalman update with OU mean-reversion damping (P_{t|t-1} = phi^2 P_{t-1|t-1} + Q).
        let phi = self.params.phi;
        let pred = phi * self.x_mean + (1.0 - phi) * self.x_drift;
        let p_pred = phi * phi * self.p_var + self.params.q_proc;
        let r_meas = self.params.r_meas;
        let k_gain = p_pred / (p_pred + r_meas);
        let innov = spread - pred;
        self.x_mean = pred + k_gain * innov;
        self.x_drift = 0.96 * self.x_drift + 0.04 * self.x_mean;
        self.p_var = (1.0 - k_gain) * p_pred;

        let std_innov = (p_pred + r_meas).sqrt().max(1e-3);
        let z = (innov / std_innov).clamp(-3.0, 3.0);
        // Mean-revert: negative innovation (below fair) -> buy; positive -> sell.
        let signal = (-z).clamp(-2.0, 2.0);
        let target_btc = if signal.abs() > self.params.entry_z {
            (signal * self.params.size_mult).clamp(-1.5, 1.5)
        } else {
            0.0
        };
        step_target_position(
            &mut self.active_bid,
            &mut self.active_ask,
            &mut self.next_id,
            oms,
            snap,
            target_btc,
            0.2,
            out,
        );
        signal
    }

    fn reset(&mut self) {
        let params = self.params;
        *self = Self::with_params(params);
    }
}

/// Tunable parameters for [`OfiDefensiveMmStrategy`].
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct DefensiveMmParams {
    pub alpha_skew_bps: f64,
    pub toxic_vpin_thresh: f64,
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

impl Default for DefensiveMmParams {
    fn default() -> Self {
        Self {
            alpha_skew_bps: 0.75,
            toxic_vpin_thresh: 0.45,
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

impl DefensiveMmParams {
    /// Deterministic 54-config grid (`3 x 3 x 3 x 2`).
    pub fn sweep_grid() -> Vec<Self> {
        let mut out = Vec::with_capacity(54);
        for &alpha_skew_bps in &[0.25, 0.75, 1.50] {
            for &toxic_vpin_thresh in &[0.25, 0.45, 0.70] {
                for &queue_depl_ratio in &[0.35, 0.60, 0.80] {
                    for &min_half_ticks in &[1i64, 3i64] {
                        out.push(Self {
                            alpha_skew_bps,
                            toxic_vpin_thresh,
                            queue_depl_ratio,
                            min_half_ticks,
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
            "DMM(sk={:.2},vp={:.2},qd={:.2},ht={})",
            self.alpha_skew_bps, self.toxic_vpin_thresh, self.queue_depl_ratio, self.min_half_ticks
        )
    }
}

/// 6. Alpha-skewed, toxic-flow & queue-depletion-defended market maker.
pub struct OfiDefensiveMmStrategy {
    params: DefensiveMmParams,
    next_id: u64,
    prev_mid: Option<f64>,
    prev_bb: Option<(i64, i64)>,
    prev_ba: Option<(i64, i64)>,
    ewma_var: f64,
    ofi_ewma: f64,
    ewma_signed_vol: f64,
    ewma_abs_vol: f64,
    active_bid: Option<(ClOrdId, Price)>,
    active_ask: Option<(ClOrdId, Price)>,
    cooldown: u32,
    bid_pull_cd: u32,
    ask_pull_cd: u32,
}

impl Default for OfiDefensiveMmStrategy {
    fn default() -> Self {
        Self::new()
    }
}

impl OfiDefensiveMmStrategy {
    pub fn new() -> Self {
        Self::with_params(DefensiveMmParams::default())
    }

    pub fn with_params(params: DefensiveMmParams) -> Self {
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
            active_bid: None,
            active_ask: None,
            cooldown: 0,
            bid_pull_cd: 0,
            ask_pull_cd: 0,
        }
    }
}

impl LiveStrategy for OfiDefensiveMmStrategy {
    fn id(&self) -> StrategyId {
        StrategyId::OfiDefensiveMm
    }

    fn on_tick(
        &mut self,
        snap: &MarketSnapshot,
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

        // Compute Cont–Kukanov–Stoikov L1 OFI and BBO queue-depletion flags BEFORE overwriting prev BBO.
        let mut ofi = 0.0;
        let mut bid_depl = false;
        if let Some((p_bb, q_bb)) = self.prev_bb {
            if snap.best_bid > p_bb {
                ofi += snap.best_bid_qty as f64;
            } else if snap.best_bid == p_bb {
                ofi += (snap.best_bid_qty - q_bb) as f64;
                if q_bb > 0 && (snap.best_bid_qty as f64) <= (q_bb as f64) * self.params.queue_depl_ratio {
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
                if q_ba > 0 && (snap.best_ask_qty as f64) <= (q_ba as f64) * self.params.queue_depl_ratio {
                    ask_depl = true;
                }
            } else {
                ofi += q_ba as f64;
                ask_depl = true;
            }
        }
        self.prev_bb = Some((snap.best_bid, snap.best_bid_qty));
        self.prev_ba = Some((snap.best_ask, snap.best_ask_qty));

        // Update volume-weighted VPIN-style EWMA signed trade-flow imbalance.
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
        let signal = (0.45 * self.ofi_ewma + 0.35 * micro_sig + 0.20 * obi_sig).clamp(-2.0, 2.0);

        let bid_unsafe = bid_depl
            || vpin_imb <= -self.params.toxic_vpin_thresh
            || signal <= -self.params.toxic_sig_thresh;
        let ask_unsafe = ask_depl
            || vpin_imb >= self.params.toxic_vpin_thresh
            || signal >= self.params.toxic_sig_thresh;

        // Immediate toxic-flow / queue-depletion pull with short re-entry lockout
        // so the strategy never instantly re-posts into the same sweep that triggered the pull.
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

        // Inventory-aware selective crossing when excess risk aligns with strong alpha.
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

        let mid_safe = snap.mid_usd.max(1.0);
        let gamma = self.params.gamma_rel / mid_safe;
        let kappa = self.params.kappa_rel / mid_safe;
        let sigma_usd_sq = self.ewma_var * mid_safe * mid_safe;
        let inv_skew_usd = (q_btc * gamma * sigma_usd_sq * self.params.tau_ticks)
            .clamp(-10.0 / scale, 10.0 / scale);
        let alpha_skew_usd = self.params.alpha_skew_bps * 1e-4 * mid_safe * signal;
        let reservation_usd = snap.mid_usd + alpha_skew_usd - inv_skew_usd;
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

    fn reset(&mut self) {
        let params = self.params;
        *self = Self::with_params(params);
    }
}

/// Executes an optional intentional compute-bottleneck probe to compare fast-path vs slow-path.
pub fn run_bottleneck_probe(probe: BottleneckProbe, spot: f64, iv: f64, seed: u64) -> f64 {
    match probe {
        BottleneckProbe::Off => 0.0,
        BottleneckProbe::InlineSviRefit => {
            let quotes = sample_btc_chain(spot.max(1_000.0));
            let surf = VolSurface::build(&quotes, spot.max(1_000.0));
            surf.gex.total_net_gex
        }
        BottleneckProbe::MonteCarlo(paths) => {
            let mut rng = seed ^ 0x9e37_79b9_7f4a_7c15;
            let dt: f64 = 1.0 / (365.0 * 24.0);
            let drift = -0.5 * iv * iv * dt;
            let vol_dt = iv * dt.sqrt();
            let mut acc = 0.0;
            for _ in 0..paths {
                let mut s = spot.max(1_000.0);
                for _ in 0..8 {
                    rng = rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
                    let mut z = rng;
                    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                    z ^= z >> 31;
                    let u1 = (((z >> 11) as f64) / ((1u64 << 53) as f64)).max(1e-9);
                    let u2 = ((z & 0xffff_ffff) as f64) / (u32::MAX as f64);
                    let g = (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos();
                    s *= (drift + vol_dt * g).exp();
                }
                acc += (s - spot).max(0.0);
            }
            acc / paths.max(1) as f64
        }
    }
}
