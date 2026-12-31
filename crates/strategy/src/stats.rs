use lob_core::Side;
use lob_vol::norm_cdf;
use std::collections::VecDeque;

const MAX_BARS: usize = 2_000;
const MAX_EQUITY_POINTS: usize = 300;
const MAX_IC_PAIRS: usize = 240;
use std::f64::consts::EULER_GAMMA;

/// Per-side fee schedule in basis points (negative maker_bps = rebate).
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct FeeModel {
    pub maker_bps: f64,
    pub taker_bps: f64,
}

impl Default for FeeModel {
    fn default() -> Self {
        Self {
            maker_bps: 0.0,
            taker_bps: 4.0,
        }
    }
}

/// Acklam rational approximation of the standard normal inverse CDF (`Φ⁻¹(p)`).
/// Accurate to `< 1.15e-9` across `(1e-12, 1 - 1e-12)`.
pub fn norm_inv_cdf(p: f64) -> f64 {
    let p = p.clamp(1e-12, 1.0 - 1e-12);
    const A: [f64; 6] = [
        -3.969_683_028_665_376e1,
        2.209_460_984_245_205e2,
        -2.759_285_104_469_687e2,
        1.383_577_518_672_69e2,
        -3.066_479_806_614_716e1,
        2.506_628_277_459_239,
    ];
    const B: [f64; 5] = [
        -5.447_609_879_822_406e1,
        1.615_858_368_580_409e2,
        -1.556_989_798_598_866e2,
        6.680_131_188_771_972e1,
        -1.328_068_155_288_572e1,
    ];
    const C: [f64; 6] = [
        -7.784_894_002_430_293e-3,
        -3.223_964_580_411_365e-1,
        -2.400_758_277_161_838,
        -2.549_732_539_343_734,
        4.374_664_141_464_968,
        2.938_163_982_698_783,
    ];
    const D: [f64; 4] = [
        7.784_695_709_041_462e-3,
        3.224_671_290_700_398e-1,
        2.445_134_137_142_996,
        3.754_408_661_907_416,
    ];
    const P_LOW: f64 = 0.024_25;
    const P_HIGH: f64 = 1.0 - P_LOW;

    if p < P_LOW {
        let q = (-2.0 * p.ln()).sqrt();
        (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    } else if p <= P_HIGH {
        let q = p - 0.5;
        let r = q * q;
        (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q
            / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
    } else {
        let q = (-2.0 * (1.0 - p).ln()).sqrt();
        -(((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    }
}

/// Snapshot of real-time PnL and statistical estimators for a single strategy lane.
#[derive(Clone, Debug, Default)]
pub struct StatsSnapshot {
    pub bars: usize,
    pub position_btc: f64,
    pub gross_pnl_usd: f64,
    pub fees_usd: f64,
    pub net_pnl_usd: f64,
    pub alpha_pnl_usd: f64,
    pub max_drawdown_usd: f64,
    pub turnover_usd: f64,
    pub fills: u64,
    pub wins: u64,
    pub maker_fills: u64,
    pub taker_fills: u64,
    pub maker_pct: f64,
    pub hit_pct: f64,
    pub ic_samples: usize,
    pub ic: Option<f64>,
    pub icir: Option<f64>,
    pub nw_t_stat: Option<f64>,
    pub sr_bar: Option<f64>,
    pub sr_1d: Option<f64>,
    pub skew: f64,
    pub excess_kurt: f64,
    pub dsr_prob: Option<f64>,
    pub equity_curve: Vec<f64>,
    pub alpha_curve: Vec<f64>,
}

/// Online PnL, drawdown, rolling time-series IC/ICIR, Newey–West HAC `t-stat`,
/// per-bar/1D Net Sharpe Ratio, and DSR estimator (Bailey & López de Prado 2014).
#[derive(Clone, Debug)]
pub struct StatsEngine {
    pub fees: FeeModel,
    pub horizon_bars: usize,
    pub bar_secs: f64,
    max_bars: usize,
    max_ic_pairs: usize,
    position_btc: f64,
    avg_entry_usd: f64,
    realized_pnl_usd: f64,
    fees_usd: f64,
    last_equity_usd: f64,
    peak_equity_usd: f64,
    max_drawdown_usd: f64,
    prev_bar_mid: Option<f64>,
    prev_bar_pos_btc: f64,
    last_mid_usd: Option<f64>,
    last_extra_pnl_usd: f64,
    cum_alpha_usd: f64,
    turnover_usd: f64,
    fills: u64,
    closed_trades: u64,
    wins: u64,
    maker_fills: u64,
    taker_fills: u64,
    equity_curve: VecDeque<f64>,
    alpha_curve: VecDeque<f64>,
    bar_returns: VecDeque<f64>,
    pending_ic: VecDeque<(f64, f64)>, // (signal_t, mid_t)
    resolved_ic: VecDeque<(f64, f64)>, // (signal_t, fwd_ret)
}

impl Default for StatsEngine {
    fn default() -> Self {
        Self::new(FeeModel::default(), 10, 1.0)
    }
}

impl StatsEngine {
    pub fn new(fees: FeeModel, horizon_bars: usize, bar_secs: f64) -> Self {
        Self::with_limits(fees, horizon_bars, bar_secs, MAX_BARS, MAX_IC_PAIRS)
    }

    pub fn new_unbounded(fees: FeeModel, horizon_bars: usize, bar_secs: f64) -> Self {
        Self::with_limits(fees, horizon_bars, bar_secs, usize::MAX, usize::MAX)
    }

    fn with_limits(
        fees: FeeModel,
        horizon_bars: usize,
        bar_secs: f64,
        max_bars: usize,
        max_ic_pairs: usize,
    ) -> Self {
        Self {
            fees,
            horizon_bars: horizon_bars.max(1),
            bar_secs: bar_secs.max(0.05),
            max_bars,
            max_ic_pairs,
            position_btc: 0.0,
            avg_entry_usd: 0.0,
            realized_pnl_usd: 0.0,
            fees_usd: 0.0,
            last_equity_usd: 0.0,
            peak_equity_usd: 0.0,
            max_drawdown_usd: 0.0,
            prev_bar_mid: None,
            prev_bar_pos_btc: 0.0,
            last_mid_usd: None,
            last_extra_pnl_usd: 0.0,
            cum_alpha_usd: 0.0,
            turnover_usd: 0.0,
            fills: 0,
            closed_trades: 0,
            wins: 0,
            maker_fills: 0,
            taker_fills: 0,
            equity_curve: VecDeque::with_capacity(MAX_EQUITY_POINTS),
            alpha_curve: VecDeque::with_capacity(MAX_EQUITY_POINTS),
            bar_returns: VecDeque::with_capacity(max_bars.min(MAX_BARS)),
            pending_ic: VecDeque::with_capacity(64),
            resolved_ic: VecDeque::with_capacity(max_ic_pairs.min(MAX_IC_PAIRS)),
        }
    }

    pub fn reset(&mut self) {
        let fees = self.fees;
        let h = self.horizon_bars;
        let bs = self.bar_secs;
        let max_bars = self.max_bars;
        let max_ic_pairs = self.max_ic_pairs;
        *self = Self::with_limits(fees, h, bs, max_bars, max_ic_pairs);
    }

    pub fn bar_returns(&self) -> &VecDeque<f64> {
        &self.bar_returns
    }

    /// Updates the latest mark-to-market mid price and extra PnL without emitting a new bar.
    /// Ensures `snapshot()` accounts accurately for fills occurring after the final bar.
    #[inline]
    pub fn update_mark_mid(&mut self, mid_usd: f64, extra_pnl_usd: f64) {
        if mid_usd > 0.0 && mid_usd.is_finite() {
            self.last_mid_usd = Some(mid_usd);
        }
        if extra_pnl_usd.is_finite() {
            self.last_extra_pnl_usd = extra_pnl_usd;
        }
    }

    pub fn on_fill(&mut self, side: Side, price_usd: f64, qty_btc: f64, is_maker: bool) {
        if qty_btc <= 0.0 || price_usd <= 0.0 {
            return;
        }
        let notional = price_usd * qty_btc;
        let fee_bps = if is_maker {
            self.fees.maker_bps
        } else {
            self.fees.taker_bps
        };
        let fee = notional * (fee_bps * 1e-4);
        self.fees_usd += fee;
        self.turnover_usd += notional;
        self.fills += 1;
        if self.last_mid_usd.is_none() {
            self.last_mid_usd = Some(price_usd);
        }
        if is_maker {
            self.maker_fills += 1;
        } else {
            self.taker_fills += 1;
        }

        let signed = if side == Side::Bid {
            qty_btc
        } else {
            -qty_btc
        };
        let pos = self.position_btc;
        if pos.abs() < 1e-12 || (pos > 0.0) == (signed > 0.0) {
            let new_pos = pos + signed;
            self.avg_entry_usd =
                (pos.abs() * self.avg_entry_usd + qty_btc * price_usd) / new_pos.abs();
            self.position_btc = new_pos;
        } else {
            let close_qty = pos.abs().min(qty_btc);
            let trade_pnl = if pos > 0.0 {
                close_qty * (price_usd - self.avg_entry_usd)
            } else {
                close_qty * (self.avg_entry_usd - price_usd)
            };
            self.realized_pnl_usd += trade_pnl;
            self.closed_trades += 1;
            if trade_pnl > 0.0 {
                self.wins += 1;
            }
            let new_pos = pos + signed;
            if new_pos.abs() < 1e-12 {
                self.position_btc = 0.0;
                self.avg_entry_usd = 0.0;
            } else if (new_pos > 0.0) != (pos > 0.0) {
                self.position_btc = new_pos;
                self.avg_entry_usd = price_usd;
            } else {
                self.position_btc = new_pos;
            }
        }
    }

    pub fn on_bar(&mut self, mid_usd: f64, signal: f64, extra_pnl_usd: f64) {
        if mid_usd <= 0.0 || !mid_usd.is_finite() {
            return;
        }
        self.last_mid_usd = Some(mid_usd);
        self.last_extra_pnl_usd = extra_pnl_usd;
        let unreal = if self.position_btc.abs() > 1e-12 {
            self.position_btc * (mid_usd - self.avg_entry_usd)
        } else {
            0.0
        };
        let gross = self.realized_pnl_usd + unreal + extra_pnl_usd;
        let net = gross - self.fees_usd;
        let bar_ret = net - self.last_equity_usd;
        self.last_equity_usd = net;

        let mtm_beta = self
            .prev_bar_mid
            .map(|pm| self.prev_bar_pos_btc * (mid_usd - pm))
            .unwrap_or(0.0);
        let alpha_ret = bar_ret - mtm_beta;
        self.cum_alpha_usd += alpha_ret;
        self.prev_bar_mid = Some(mid_usd);
        self.prev_bar_pos_btc = self.position_btc;

        if net > self.peak_equity_usd {
            self.peak_equity_usd = net;
        }
        let dd = self.peak_equity_usd - net;
        if dd > self.max_drawdown_usd {
            self.max_drawdown_usd = dd;
        }

        if self.bar_returns.len() >= self.max_bars {
            self.bar_returns.pop_front();
        }
        self.bar_returns.push_back(bar_ret);

        if self.equity_curve.len() >= MAX_EQUITY_POINTS {
            self.equity_curve.pop_front();
        }
        self.equity_curve.push_back(net);

        if self.alpha_curve.len() >= MAX_EQUITY_POINTS {
            self.alpha_curve.pop_front();
        }
        self.alpha_curve.push_back(self.cum_alpha_usd);

        let clean_sig = if signal.is_finite() { signal } else { 0.0 };
        self.pending_ic.push_back((clean_sig, mid_usd));
        if self.pending_ic.len() > self.horizon_bars
            && let Some((sig0, mid0)) = self.pending_ic.pop_front()
            && mid0 > 0.0
        {
            let fwd_ret = (mid_usd - mid0) / mid0;
            if self.resolved_ic.len() >= self.max_ic_pairs {
                self.resolved_ic.pop_front();
            }
            self.resolved_ic.push_back((sig0, fwd_ret));
        }
    }

    pub fn push_return_for_test(&mut self, r: f64) {
        if self.bar_returns.len() >= self.max_bars {
            self.bar_returns.pop_front();
        }
        self.bar_returns.push_back(r);
        self.last_equity_usd += r;
        if self.equity_curve.len() >= MAX_EQUITY_POINTS {
            self.equity_curve.pop_front();
        }
        self.equity_curve.push_back(self.last_equity_usd);
    }

    pub fn push_ic_pair_for_test(&mut self, signal: f64, fwd_ret: f64) {
        if self.resolved_ic.len() >= self.max_ic_pairs {
            self.resolved_ic.pop_front();
        }
        self.resolved_ic.push_back((signal, fwd_ret));
    }

    pub fn sr_bar(&self) -> Option<f64> {
        let rets: Vec<f64> = self.bar_returns.iter().copied().collect();
        if rets.len() < 30 {
            return None;
        }
        let n = rets.len() as f64;
        let mean = rets.iter().sum::<f64>() / n;
        let var = rets.iter().map(|r| (r - mean) * (r - mean)).sum::<f64>() / (n - 1.0);
        if var <= 1e-18 {
            return None;
        }
        Some(mean / var.sqrt())
    }

    pub fn snapshot(&self, sr_benchmark: f64) -> StatsSnapshot {
        let bars = self.bar_returns.len();
        let rets: Vec<f64> = self.bar_returns.iter().copied().collect();
        let (nw_t_stat, sr_bar, sr_1d, skew, excess_kurt) = compute_return_stats(&rets, self.bar_secs);
        let dsr_prob = if bars >= 120 {
            sr_bar.map(|sr| compute_dsr(sr, sr_benchmark, bars as f64, skew, excess_kurt))
        } else {
            None
        };
        let (ic, icir) = compute_ic_stats(&self.resolved_ic);
        let (gross, net) = if let Some(mid) = self.last_mid_usd {
            let unreal = if self.position_btc.abs() > 1e-12 {
                self.position_btc * (mid - self.avg_entry_usd)
            } else {
                0.0
            };
            let g = self.realized_pnl_usd + unreal + self.last_extra_pnl_usd;
            (g, g - self.fees_usd)
        } else {
            let n = self.last_equity_usd;
            (n + self.fees_usd, n)
        };
        let maker_pct = if self.fills > 0 {
            (self.maker_fills as f64 / self.fills as f64) * 100.0
        } else {
            0.0
        };
        let hit_pct = if self.closed_trades > 0 {
            (self.wins as f64 / self.closed_trades as f64) * 100.0
        } else {
            0.0
        };
        StatsSnapshot {
            bars,
            position_btc: self.position_btc,
            gross_pnl_usd: gross,
            fees_usd: self.fees_usd,
            net_pnl_usd: net,
            alpha_pnl_usd: self.cum_alpha_usd,
            max_drawdown_usd: self.max_drawdown_usd,
            turnover_usd: self.turnover_usd,
            fills: self.fills,
            wins: self.wins,
            maker_fills: self.maker_fills,
            taker_fills: self.taker_fills,
            maker_pct,
            hit_pct,
            ic_samples: self.resolved_ic.len(),
            ic,
            icir,
            nw_t_stat,
            sr_bar,
            sr_1d,
            skew,
            excess_kurt,
            dsr_prob,
            equity_curve: self.equity_curve.iter().copied().collect(),
            alpha_curve: self.alpha_curve.iter().copied().collect(),
        }
    }
}

fn pearson_corr(pairs: &[(f64, f64)]) -> Option<f64> {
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
    let denom = (dx2 * dy2).sqrt();
    if denom <= 1e-18 {
        return None;
    }
    Some((num / denom).clamp(-1.0, 1.0))
}

fn compute_ic_stats(resolved: &VecDeque<(f64, f64)>) -> (Option<f64>, Option<f64>) {
    if resolved.len() < 30 {
        return (None, None);
    }
    let all: Vec<(f64, f64)> = resolved.iter().copied().collect();
    let ic = pearson_corr(&all);
    let block_size = 15usize;
    let mut block_ics = Vec::new();
    for chunk in all.chunks_exact(block_size) {
        if let Some(c) = pearson_corr(chunk) {
            block_ics.push(c);
        }
    }
    let icir = if block_ics.len() >= 2 {
        let m = block_ics.iter().sum::<f64>() / block_ics.len() as f64;
        let v = block_ics.iter().map(|x| (x - m) * (x - m)).sum::<f64>()
            / (block_ics.len() as f64 - 1.0);
        if v > 1e-12 {
            Some(m / v.sqrt())
        } else {
            None
        }
    } else {
        None
    };
    (ic, icir)
}

fn compute_return_stats(rets: &[f64], bar_secs: f64) -> (Option<f64>, Option<f64>, Option<f64>, f64, f64) {
    let t = rets.len();
    if t < 60 {
        return (None, None, None, 0.0, 0.0);
    }
    let n = t as f64;
    let mean = rets.iter().sum::<f64>() / n;
    let mut m2 = 0.0;
    let mut m3 = 0.0;
    let mut m4 = 0.0;
    for &r in rets {
        let d = r - mean;
        let d2 = d * d;
        m2 += d2;
        m3 += d2 * d;
        m4 += d2 * d2;
    }
    let gamma0 = m2 / n;
    if gamma0 <= 1e-18 {
        return (None, None, None, 0.0, 0.0);
    }
    let var_sample = m2 / (n - 1.0);
    let std_sample = var_sample.sqrt();
    let sr_bar = mean / std_sample;
    let bars_per_day = 86_400.0 / bar_secs.max(0.05);
    let sr_1d = sr_bar * bars_per_day.sqrt();

    let skew = (m3 / n) / gamma0.powf(1.5);
    let excess_kurt = ((m4 / n) / (gamma0 * gamma0)) - 3.0;

    // Newey-West HAC variance with Bartlett kernel, lag L = floor(4 * (T/100)^(2/9)).
    let lag = ((4.0 * (n / 100.0).powf(2.0 / 9.0)).floor() as usize).clamp(1, t.saturating_sub(2));
    let mut v_nw = gamma0;
    for l in 1..=lag {
        let weight = 1.0 - (l as f64 / (lag as f64 + 1.0));
        let mut cov = 0.0;
        for i in l..t {
            cov += (rets[i] - mean) * (rets[i - l] - mean);
        }
        v_nw += 2.0 * weight * (cov / n);
    }
    let nw_t = if v_nw > 1e-18 {
        Some(mean / (v_nw / n).sqrt())
    } else {
        None
    };
    (nw_t, Some(sr_bar), Some(sr_1d), skew, excess_kurt)
}

/// Computes expected maximum Sharpe Ratio benchmark `SR_0` across `k` tested strategies
/// given their sample variance `sr_var`.
pub fn expected_max_sr_benchmark(k_trials: usize, sr_var: f64) -> f64 {
    if k_trials <= 1 || sr_var <= 1e-12 {
        return 0.0;
    }
    let k = k_trials as f64;
    let sd = sr_var.sqrt();
    let z1 = norm_inv_cdf(1.0 - 1.0 / k);
    let z2 = norm_inv_cdf(1.0 - 1.0 / (k * std::f64::consts::E));
    sd * ((1.0 - EULER_GAMMA) * z1 + EULER_GAMMA * z2)
}

/// Deflated Sharpe Ratio probability `P(SR* > SR_0)` adjusted for non-normality & trials.
pub fn compute_dsr(sr_hat: f64, sr_bench: f64, t_obs: f64, skew: f64, excess_kurt: f64) -> f64 {
    if t_obs <= 2.0 {
        return 0.5;
    }
    let denom_sq = (1.0 - skew * sr_hat + ((excess_kurt + 2.0) / 4.0) * sr_hat * sr_hat).max(1e-6);
    let z = ((sr_hat - sr_bench) * (t_obs - 1.0).sqrt()) / denom_sq.sqrt();
    norm_cdf(z)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_inv_cdf_round_trips_norm_cdf() {
        for p in [0.001, 0.01, 0.05, 0.25, 0.5, 0.75, 0.95, 0.99, 0.999] {
            let z = norm_inv_cdf(p);
            let back = norm_cdf(z);
            assert!((back - p).abs() < 1e-5, "p={p} z={z} back={back}");
        }
    }

    #[test]
    fn newey_west_penalizes_positively_autocorrelated_series() {
        let mut s_ac = StatsEngine::new(FeeModel::default(), 5, 1.0);
        let mut prev = 0.0;
        let mut state: u64 = 0x1234_5678_9abc_def0;
        for _ in 0..240usize {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let u = ((state >> 32) as f64) / (u32::MAX as f64) - 0.5;
            let x = 0.85 * prev + u;
            prev = x;
            s_ac.push_return_for_test(x + 0.08);
        }
        let rets: Vec<f64> = s_ac.bar_returns.iter().copied().collect();
        let n = rets.len() as f64;
        let mean = rets.iter().sum::<f64>() / n;
        let std = (rets.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt();
        let naive_t = mean / (std / n.sqrt());
        let nw_t = s_ac.snapshot(0.0).nw_t_stat.unwrap();
        assert!(nw_t.abs() < naive_t.abs(), "nw_t={nw_t} naive_t={naive_t}");
    }

    #[test]
    fn ic_and_icir_detect_positive_and_zero_skill_signals() {
        let mut good = StatsEngine::new(FeeModel::default(), 5, 1.0);
        for i in 0..60usize {
            let sig = ((i as f64) * 0.37).sin();
            good.push_ic_pair_for_test(sig, sig * 0.002 + 0.0001 * ((i as f64) * 1.3).cos());
        }
        let snap = good.snapshot(0.0);
        assert!(snap.ic.unwrap() > 0.9);
        assert!(snap.icir.unwrap() > 3.0);

        let mut noise = StatsEngine::new(FeeModel::default(), 5, 1.0);
        for i in 0..60usize {
            let sig = ((i as f64) * 0.37).sin();
            let ret = ((i as f64) * 2.11).cos() * 0.001;
            noise.push_ic_pair_for_test(sig, ret);
        }
        assert!(noise.snapshot(0.0).ic.unwrap().abs() < 0.35);
    }

    #[test]
    fn dsr_penalizes_multiple_testing_and_fat_tails() {
        let single = compute_dsr(0.15, 0.0, 200.0, 0.0, 0.0);
        let bench_10 = expected_max_sr_benchmark(10, 0.01);
        let multi = compute_dsr(0.15, bench_10, 200.0, 0.0, 0.0);
        assert!(multi < single, "multi={multi} single={single}");

        let fat_tail = compute_dsr(0.15, 0.0, 200.0, -2.0, 12.0);
        assert!(fat_tail < single, "fat_tail={fat_tail} single={single}");
    }

    #[test]
    fn alpha_curve_strips_passive_mtm_beta() {
        let mut s = StatsEngine::new(FeeModel { maker_bps: 0.0, taker_bps: 0.0 }, 5, 1.0);
        s.on_fill(Side::Bid, 50_000.0, 1.0, true);
        s.on_bar(50_000.0, 1.0, 0.0);
        s.on_bar(50_100.0, 1.0, 0.0);
        let snap = s.snapshot(0.0);
        assert!((snap.net_pnl_usd - 100.0).abs() < 1e-9);
        assert!(
            snap.alpha_pnl_usd.abs() < 1e-9,
            "expected ~0 alpha, got {}",
            snap.alpha_pnl_usd
        );
        assert_eq!(snap.alpha_curve.len(), 2);
    }

    #[test]
    fn gross_pnl_is_invariant_to_fees_with_tail_fill() {
        let mut s_rebate = StatsEngine::new(FeeModel { maker_bps: -1.0, taker_bps: 4.0 }, 5, 1.0);
        let mut s_fee = StatsEngine::new(FeeModel { maker_bps: 1.0, taker_bps: 4.0 }, 5, 1.0);
        for s in [&mut s_rebate, &mut s_fee] {
            s.on_fill(Side::Bid, 50_000.0, 1.0, true);
            s.on_bar(50_010.0, 0.5, 0.0);
            // Tail fill occurring after the final bar must not leak fees into gross_pnl_usd.
            s.on_fill(Side::Ask, 50_020.0, 1.0, true);
            s.update_mark_mid(50_020.0, 0.0);
        }
        let a = s_rebate.snapshot(0.0);
        let b = s_fee.snapshot(0.0);
        assert!((a.gross_pnl_usd - 20.0).abs() < 1e-9);
        assert!((b.gross_pnl_usd - 20.0).abs() < 1e-9);
        assert!((a.net_pnl_usd - (a.gross_pnl_usd - a.fees_usd)).abs() < 1e-9);
        assert!((b.net_pnl_usd - (b.gross_pnl_usd - b.fees_usd)).abs() < 1e-9);
        assert!(a.net_pnl_usd > b.net_pnl_usd);
    }
}
