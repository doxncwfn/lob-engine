use crate::research::{ResearchConfig, run_single_strategy};
use crate::stats::{StatsSnapshot, compute_dsr, expected_max_sr_benchmark};
use crate::strategies::{
    AsParams, AvellanedaStoikovStrategy, DefensiveMmParams, KalmanOuStrategy, KalmanParams,
    LiveStrategy, OfiDefensiveMmStrategy, OfiMicroStrategy, OfiParams,
};
use lob_core::NormalizedEvent;
#[cfg(feature = "parallel")]
use rayon::prelude::*;

/// Configuration for purged and embargoed time-series splits (`CSCV` + walk-forward).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SplitConfig {
    pub n_blocks: usize,
    pub purge_bars: usize,
    pub purge_ns: u64,
    pub embargo_events: usize,
}

impl Default for SplitConfig {
    fn default() -> Self {
        Self {
            n_blocks: 8,
            purge_bars: 10,
            purge_ns: 0,
            embargo_events: 200,
        }
    }
}

/// One IS/OOS partition with purged and embargoed bar indices.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TimeSeriesSplit {
    pub is_blocks: Vec<usize>,
    pub oos_blocks: Vec<usize>,
    pub is_indices: Vec<usize>,
    pub oos_indices: Vec<usize>,
}

/// Output of Combinatorially Symmetric Cross-Validation (`CSCV`) PBO analysis.
#[derive(Clone, Debug, PartialEq)]
pub struct CscvReport {
    pub n_blocks: usize,
    pub n_splits: usize,
    pub valid_splits: usize,
    pub pbo: f64,
    pub median_logit: f64,
    pub median_is_sr: f64,
    pub median_oos_sr: f64,
    pub median_sr_degradation: f64,
    pub prob_oos_loss: f64,
    pub per_trial_mean_oos_sr: Vec<f64>,
    pub per_trial_wf_oos_sr: Vec<Option<f64>>,
    pub wf_selected_oos_sr: Option<f64>,
}

/// Multi-trial Bailey–López de Prado Deflated Sharpe Ratio summary using true `K` and `V[SR]`.
#[derive(Clone, Debug, PartialEq)]
pub struct MultiTrialDsrSummary {
    pub k_trials: usize,
    pub sr_var: f64,
    pub sr_benchmark: f64,
    pub dsr_by_trial: Vec<f64>,
}

/// Target strategy family for parallel parameter sweep.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SweepTarget {
    Ofi,
    AvellanedaStoikov,
    Kalman,
    DefensiveMm,
    All,
}

#[derive(Copy, Clone, Debug, PartialEq)]
enum SweepSpec {
    Ofi(OfiParams),
    As(AsParams),
    Kalman(KalmanParams),
    DefensiveMm(DefensiveMmParams),
}

impl SweepSpec {
    fn label(self) -> String {
        match self {
            Self::Ofi(p) => p.label(),
            Self::As(p) => p.label(),
            Self::Kalman(p) => p.label(),
            Self::DefensiveMm(p) => p.label(),
        }
    }

    fn build(self) -> Box<dyn LiveStrategy> {
        match self {
            Self::Ofi(p) => Box::new(OfiMicroStrategy::with_params(p)),
            Self::As(p) => Box::new(AvellanedaStoikovStrategy::with_params(p)),
            Self::Kalman(p) => Box::new(KalmanOuStrategy::with_params(p)),
            Self::DefensiveMm(p) => Box::new(OfiDefensiveMmStrategy::with_params(p)),
        }
    }
}

/// Per-configuration metrics returned by [`run_parameter_sweep`].
#[derive(Clone, Debug, PartialEq)]
pub struct SweepTrialSummary {
    pub grid_idx: usize,
    pub label: String,
    pub fills: u64,
    pub maker_pct: f64,
    pub gross_pnl_usd: f64,
    pub net_pnl_usd: f64,
    pub is_sr_bar: f64,
    pub cscv_oos_sr: f64,
    pub wf_oos_sr: Option<f64>,
    pub nw_t: Option<f64>,
    pub dsr_k: f64,
}

/// Aggregate result of a parallel purged/embargoed parameter sweep.
#[derive(Clone, Debug, PartialEq)]
pub struct SweepReport {
    pub target: SweepTarget,
    pub k_trials: usize,
    pub split_cfg: SplitConfig,
    pub cscv: CscvReport,
    pub dsr: MultiTrialDsrSummary,
    /// All trials ranked by `is_sr_bar` descending (tie-break `grid_idx` ascending).
    pub ranked_trials: Vec<SweepTrialSummary>,
}

fn block_ranges(n_bars: usize, n_blocks: usize) -> Vec<(usize, usize)> {
    (0..n_blocks)
        .map(|b| {
            let start = (b * n_bars) / n_blocks;
            let end = ((b + 1) * n_bars) / n_blocks;
            (start, end)
        })
        .collect()
}

fn build_split_for_blocks(
    n_bars: usize,
    ranges: &[(usize, usize)],
    is_blocks: Vec<usize>,
    oos_blocks: Vec<usize>,
    bar_ts_ns: &[u64],
    bar_event_idx: &[usize],
    cfg: SplitConfig,
) -> TimeSeriesSplit {
    let oos_ranges: Vec<(usize, usize)> = oos_blocks
        .iter()
        .map(|&b| ranges[b])
        .filter(|&(s, e)| s < e)
        .collect();

    let mut is_indices = Vec::new();
    for &b in &is_blocks {
        let (start, end) = ranges[b];
        for i in start..end.min(n_bars) {
            let mut leaked = false;
            for &(oos_start, oos_end_excl) in &oos_ranges {
                let oos_end = oos_end_excl - 1;
                if i < oos_start {
                    if i.saturating_add(cfg.purge_bars) >= oos_start
                        || bar_event_idx[i].saturating_add(cfg.embargo_events)
                            >= bar_event_idx[oos_start]
                        || (cfg.purge_ns > 0
                            && bar_ts_ns[i].saturating_add(cfg.purge_ns) >= bar_ts_ns[oos_start])
                    {
                        leaked = true;
                        break;
                    }
                } else if i > oos_end {
                    if i <= oos_end.saturating_add(cfg.purge_bars)
                        || bar_event_idx[i] <= bar_event_idx[oos_end].saturating_add(cfg.embargo_events)
                        || (cfg.purge_ns > 0
                            && bar_ts_ns[i] <= bar_ts_ns[oos_end].saturating_add(cfg.purge_ns))
                    {
                        leaked = true;
                        break;
                    }
                } else {
                    leaked = true;
                    break;
                }
            }
            if !leaked {
                is_indices.push(i);
            }
        }
    }

    let mut oos_indices = Vec::new();
    for &b in &oos_blocks {
        let (start, end) = ranges[b];
        for i in start..end.min(n_bars) {
            oos_indices.push(i);
        }
    }

    TimeSeriesSplit {
        is_blocks,
        oos_blocks,
        is_indices,
        oos_indices,
    }
}

fn gen_combinations(
    start: usize,
    n: usize,
    k: usize,
    cur: &mut Vec<usize>,
    out: &mut Vec<Vec<usize>>,
) {
    if cur.len() == k {
        out.push(cur.clone());
        return;
    }
    let need = k - cur.len();
    for i in start..=(n - need) {
        cur.push(i);
        gen_combinations(i + 1, n, k, cur, out);
        cur.pop();
    }
}

/// Generates all `C(S, S/2)` lexicographic CSCV splits with strict purging and embargoing.
pub fn cscv_splits(
    bar_ts_ns: &[u64],
    bar_event_idx: &[usize],
    cfg: SplitConfig,
) -> Vec<TimeSeriesSplit> {
    let n_bars = bar_ts_ns.len().min(bar_event_idx.len());
    let s = cfg.n_blocks;
    if s < 4 || !s.is_multiple_of(2) || n_bars < s {
        return Vec::new();
    }
    let ranges = block_ranges(n_bars, s);
    let mut combos = Vec::new();
    let mut cur = Vec::with_capacity(s / 2);
    gen_combinations(0, s, s / 2, &mut cur, &mut combos);

    combos
        .into_iter()
        .map(|is_blocks| {
            let mut in_is = vec![false; s];
            for &b in &is_blocks {
                in_is[b] = true;
            }
            let oos_blocks: Vec<usize> = (0..s).filter(|&b| !in_is[b]).collect();
            build_split_for_blocks(n_bars, &ranges, is_blocks, oos_blocks, bar_ts_ns, bar_event_idx, cfg)
        })
        .collect()
}

/// Generates expanding purged & embargoed walk-forward splits (`0..m` -> `[m]`).
pub fn purged_walk_forward_splits(
    bar_ts_ns: &[u64],
    bar_event_idx: &[usize],
    cfg: SplitConfig,
) -> Vec<TimeSeriesSplit> {
    let n_bars = bar_ts_ns.len().min(bar_event_idx.len());
    let s = cfg.n_blocks;
    if s < 2 || n_bars < s {
        return Vec::new();
    }
    let ranges = block_ranges(n_bars, s);
    (1..s)
        .map(|m| {
            let is_blocks: Vec<usize> = (0..m).collect();
            let oos_blocks = vec![m];
            build_split_for_blocks(n_bars, &ranges, is_blocks, oos_blocks, bar_ts_ns, bar_event_idx, cfg)
        })
        .collect()
}

fn subset_sharpe(rets: &[f64], indices: &[usize]) -> f64 {
    let n = indices.len();
    if n < 2 {
        return 0.0;
    }
    let nf = n as f64;
    let mean = indices.iter().map(|&i| rets[i]).sum::<f64>() / nf;
    let var = indices
        .iter()
        .map(|&i| {
            let d = rets[i] - mean;
            d * d
        })
        .sum::<f64>()
        / (nf - 1.0);
    if var <= 1e-18 || !var.is_finite() {
        return 0.0;
    }
    mean / var.sqrt()
}

fn median(mut vals: Vec<f64>) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let mid = vals.len() / 2;
    if vals.len().is_multiple_of(2) {
        0.5 * (vals[mid - 1] + vals[mid])
    } else {
        vals[mid]
    }
}

/// Computes CSCV Probability of Backtest Overfitting (`PBO = P(λ < 0)`) and OOS decay metrics.
pub fn compute_cscv_pbo(
    returns_by_trial: &[Vec<f64>],
    bar_ts_ns: &[u64],
    bar_event_idx: &[usize],
    cfg: SplitConfig,
) -> CscvReport {
    let k = returns_by_trial.len();
    if k == 0 {
        return CscvReport {
            n_blocks: cfg.n_blocks,
            n_splits: 0,
            valid_splits: 0,
            pbo: 0.0,
            median_logit: 0.0,
            median_is_sr: 0.0,
            median_oos_sr: 0.0,
            median_sr_degradation: 0.0,
            prob_oos_loss: 0.0,
            per_trial_mean_oos_sr: Vec::new(),
            per_trial_wf_oos_sr: Vec::new(),
            wf_selected_oos_sr: None,
        };
    }

    let c_splits = cscv_splits(bar_ts_ns, bar_event_idx, cfg);
    let wf_splits = purged_walk_forward_splits(bar_ts_ns, bar_event_idx, cfg);
    let n_splits = c_splits.len();

    let mut logits = Vec::with_capacity(n_splits);
    let mut is_winners_sr = Vec::with_capacity(n_splits);
    let mut oos_winners_sr = Vec::with_capacity(n_splits);
    let mut deg_sr = Vec::with_capacity(n_splits);
    let mut oos_sum = vec![0.0; k];
    let mut valid_splits = 0usize;
    let mut neg_logits = 0usize;
    let mut neg_oos = 0usize;

    for sp in &c_splits {
        if sp.is_indices.len() < 5 || sp.oos_indices.len() < 5 {
            continue;
        }
        let mut best_k = 0usize;
        let mut best_is_sr = f64::NEG_INFINITY;
        for (trial_idx, rets) in returns_by_trial.iter().enumerate() {
            let sr = subset_sharpe(rets, &sp.is_indices);
            if sr > best_is_sr {
                best_is_sr = sr;
                best_k = trial_idx;
            }
        }

        let oos_srs: Vec<f64> = returns_by_trial
            .iter()
            .map(|rets| subset_sharpe(rets, &sp.oos_indices))
            .collect();
        for (idx, &v) in oos_srs.iter().enumerate() {
            oos_sum[idx] += v;
        }

        let oos_star = oos_srs[best_k];
        let less = oos_srs.iter().filter(|&&x| x < oos_star).count();
        let eq = oos_srs.iter().filter(|&&x| x == oos_star).count();
        let mid_rank = less as f64 + 0.5 * (eq as f64 + 1.0);
        let omega = (mid_rank / (k as f64 + 1.0)).clamp(1e-9, 1.0 - 1e-9);
        let logit = (omega / (1.0 - omega)).ln();

        if logit < 0.0 {
            neg_logits += 1;
        }
        if oos_star < 0.0 {
            neg_oos += 1;
        }
        logits.push(logit);
        is_winners_sr.push(best_is_sr);
        oos_winners_sr.push(oos_star);
        deg_sr.push(oos_star - best_is_sr);
        valid_splits += 1;
    }

    let per_trial_mean_oos_sr = if valid_splits > 0 {
        oos_sum.into_iter().map(|s| s / valid_splits as f64).collect()
    } else {
        vec![0.0; k]
    };

    let mut wf_sum = vec![0.0; k];
    let mut wf_sel_sum = 0.0;
    let mut wf_cnt = 0usize;
    for sp in &wf_splits {
        if sp.is_indices.len() < 5 || sp.oos_indices.len() < 5 {
            continue;
        }
        let mut wf_best_k = 0usize;
        let mut wf_best_is_sr = f64::NEG_INFINITY;
        for (idx, rets) in returns_by_trial.iter().enumerate() {
            let is_sr = subset_sharpe(rets, &sp.is_indices);
            if is_sr > wf_best_is_sr {
                wf_best_is_sr = is_sr;
                wf_best_k = idx;
            }
            wf_sum[idx] += subset_sharpe(rets, &sp.oos_indices);
        }
        wf_sel_sum += subset_sharpe(&returns_by_trial[wf_best_k], &sp.oos_indices);
        wf_cnt += 1;
    }
    let per_trial_wf_oos_sr = wf_sum
        .into_iter()
        .map(|s| (wf_cnt > 0).then_some(s / wf_cnt as f64))
        .collect();
    let wf_selected_oos_sr = (wf_cnt > 0).then_some(wf_sel_sum / wf_cnt as f64);

    let pbo = if valid_splits > 0 {
        (neg_logits as f64 / valid_splits as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let prob_oos_loss = if valid_splits > 0 {
        (neg_oos as f64 / valid_splits as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };

    CscvReport {
        n_blocks: cfg.n_blocks,
        n_splits,
        valid_splits,
        pbo,
        median_logit: median(logits),
        median_is_sr: median(is_winners_sr),
        median_oos_sr: median(oos_winners_sr),
        median_sr_degradation: median(deg_sr),
        prob_oos_loss,
        per_trial_mean_oos_sr,
        per_trial_wf_oos_sr,
        wf_selected_oos_sr,
    }
}

/// Computes Bailey–López de Prado `DSR(K)` using actual trial count `K` and cross-trial variance.
pub fn compute_multi_trial_dsr(stats_by_trial: &[&StatsSnapshot]) -> MultiTrialDsrSummary {
    let k_trials = stats_by_trial.len();
    if k_trials == 0 {
        return MultiTrialDsrSummary {
            k_trials: 0,
            sr_var: 0.0,
            sr_benchmark: 0.0,
            dsr_by_trial: Vec::new(),
        };
    }
    let sr_vals: Vec<f64> = stats_by_trial
        .iter()
        .map(|s| s.sr_bar.unwrap_or(0.0))
        .collect();
    let sr_var = if k_trials >= 2 {
        let m = sr_vals.iter().sum::<f64>() / k_trials as f64;
        sr_vals.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / (k_trials as f64 - 1.0)
    } else {
        0.0
    };
    let sr_benchmark = expected_max_sr_benchmark(k_trials, sr_var);
    let dsr_by_trial = stats_by_trial
        .iter()
        .zip(sr_vals.iter())
        .map(|(st, &sr_hat)| {
            if st.bars >= 3 {
                compute_dsr(sr_hat, sr_benchmark, st.bars as f64, st.skew, st.excess_kurt)
            } else {
                0.5
            }
        })
        .collect();

    MultiTrialDsrSummary {
        k_trials,
        sr_var,
        sr_benchmark,
        dsr_by_trial,
    }
}

fn build_sweep_specs(target: SweepTarget) -> Vec<SweepSpec> {
    let mut specs = Vec::new();
    match target {
        SweepTarget::Ofi => {
            specs.extend(OfiParams::sweep_grid().into_iter().map(SweepSpec::Ofi));
        }
        SweepTarget::AvellanedaStoikov => {
            specs.extend(AsParams::sweep_grid().into_iter().map(SweepSpec::As));
        }
        SweepTarget::Kalman => {
            specs.extend(KalmanParams::sweep_grid().into_iter().map(SweepSpec::Kalman));
        }
        SweepTarget::DefensiveMm => {
            specs.extend(
                DefensiveMmParams::sweep_grid()
                    .into_iter()
                    .map(SweepSpec::DefensiveMm),
            );
        }
        SweepTarget::All => {
            specs.extend(OfiParams::sweep_grid().into_iter().map(SweepSpec::Ofi));
            specs.extend(AsParams::sweep_grid().into_iter().map(SweepSpec::As));
            specs.extend(KalmanParams::sweep_grid().into_iter().map(SweepSpec::Kalman));
            specs.extend(
                DefensiveMmParams::sweep_grid()
                    .into_iter()
                    .map(SweepSpec::DefensiveMm),
            );
        }
    }
    specs
}

/// Executes a deterministic parallel parameter sweep, purged CSCV PBO, and multi-trial `DSR(K)`.
pub fn run_parameter_sweep(
    events: &[NormalizedEvent],
    target: SweepTarget,
    research_cfg: &ResearchConfig,
    split_cfg: SplitConfig,
) -> SweepReport {
    let specs = build_sweep_specs(target);
    let k_trials = specs.len();

    let eval_spec = |spec: &SweepSpec| {
        run_single_strategy(spec.build(), spec.label(), events, research_cfg)
    };

    #[cfg(feature = "parallel")]
    let reports: Vec<_> = specs.par_iter().map(eval_spec).collect();
    #[cfg(not(feature = "parallel"))]
    let reports: Vec<_> = specs.iter().map(eval_spec).collect();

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
        target,
        k_trials,
        split_cfg,
        cscv,
        dsr,
        ranked_trials,
    }
}

/// Multi-regime purged & embargoed validation report with Leave-One-Regime-Out (`LORO`) OOS SR.
#[derive(Clone, Debug, PartialEq)]
pub struct MultiRegimeSweepReport {
    pub n_regimes: usize,
    pub regime_bar_counts: Vec<usize>,
    pub sweep: SweepReport,
    /// Mean OOS Sharpe of the IS-winning config across all Leave-One-Regime-Out folds.
    pub loro_selected_oos_sr: Option<f64>,
    /// Per-trial mean OOS Sharpe across all Leave-One-Regime-Out folds (indexed by `grid_idx`).
    pub per_trial_loro_oos_sr: Vec<Option<f64>>,
}

/// Runs parameter sweep across multiple independent `.lobe` captures, cleanly resetting book,
/// OMS, and strategy state at every capture boundary and injecting hard purge/embargo gaps
/// so zero label overlap leaks across regimes.
pub fn run_multi_regime_sweep(
    event_streams: &[&[NormalizedEvent]],
    target: SweepTarget,
    research_cfg: &ResearchConfig,
    split_cfg: SplitConfig,
) -> MultiRegimeSweepReport {
    let specs = build_sweep_specs(target);
    let k_trials = specs.len();
    let n_regimes = event_streams.len();

    let mut combined_returns: Vec<Vec<f64>> = vec![Vec::new(); k_trials];
    let mut combined_ts_ns: Vec<u64> = Vec::new();
    let mut combined_event_idx: Vec<usize> = Vec::new();
    let mut regime_ranges: Vec<(usize, usize)> = Vec::with_capacity(n_regimes);
    let mut regime_bar_counts: Vec<usize> = Vec::with_capacity(n_regimes);

    let mut total_fills = vec![0u64; k_trials];
    let mut total_maker_fills = vec![0u64; k_trials];
    let mut total_gross = vec![0.0f64; k_trials];
    let mut total_net = vec![0.0f64; k_trials];
    let mut ts_offset = 0u64;
    let mut event_offset = 0usize;

    for stream in event_streams {
        let eval_spec = |spec: &SweepSpec| {
            run_single_strategy(spec.build(), spec.label(), stream, research_cfg)
        };
        #[cfg(feature = "parallel")]
        let reports: Vec<_> = specs.par_iter().map(eval_spec).collect();
        #[cfg(not(feature = "parallel"))]
        let reports: Vec<_> = specs.iter().map(eval_spec).collect();

        let min_bars = reports
            .iter()
            .map(|r| r.bar_returns.len().min(r.bar_ts_ns.len()).min(r.bar_event_idx.len()))
            .min()
            .unwrap_or(0);
        let start = combined_ts_ns.len();
        if let Some(first) = reports.first()
            && min_bars > 0
        {
            let t0 = first.bar_ts_ns[0];
            for &t in &first.bar_ts_ns[..min_bars] {
                combined_ts_ns.push(ts_offset.saturating_add(t.saturating_sub(t0)));
            }
            for &e in &first.bar_event_idx[..min_bars] {
                combined_event_idx.push(event_offset.saturating_add(e));
            }
            ts_offset = combined_ts_ns
                .last()
                .copied()
                .unwrap_or(ts_offset)
                .saturating_add(split_cfg.purge_ns.saturating_add(1_000_000_000_000));
            event_offset = combined_event_idx
                .last()
                .copied()
                .unwrap_or(event_offset)
                .saturating_add(split_cfg.embargo_events.saturating_add(10_000));
        }
        regime_ranges.push((start, start + min_bars));
        regime_bar_counts.push(min_bars);

        for (k, rep) in reports.iter().enumerate() {
            combined_returns[k].extend_from_slice(&rep.bar_returns[..min_bars]);
            total_fills[k] += rep.stats.fills;
            total_maker_fills[k] += rep.stats.maker_fills;
            total_gross[k] += rep.stats.gross_pnl_usd;
            total_net[k] += rep.stats.net_pnl_usd;
        }
    }

    let cscv = compute_cscv_pbo(
        &combined_returns,
        &combined_ts_ns,
        &combined_event_idx,
        split_cfg,
    );

    // Compute per-trial summary stats on the concatenated returns for true multi-trial DSR(K).
    let synth_stats: Vec<StatsSnapshot> = combined_returns
        .iter()
        .enumerate()
        .map(|(k, rets)| {
            let n = rets.len();
            let (sr_bar, skew, excess_kurt, nw_t_stat) = if n >= 60 {
                let nf = n as f64;
                let mean = rets.iter().sum::<f64>() / nf;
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
                let g0 = m2 / nf;
                if g0 > 1e-18 {
                    let sr = mean / (m2 / (nf - 1.0)).sqrt();
                    let sk = (m3 / nf) / g0.powf(1.5);
                    let ek = (m4 / nf) / (g0 * g0) - 3.0;
                    let lag = ((4.0 * (nf / 100.0).powf(2.0 / 9.0)).floor() as usize)
                        .clamp(1, n.saturating_sub(2));
                    // Sum HAC autocovariances strictly within each independent regime so
                    // disconnected capture boundaries never contaminate Newey-West SE.
                    let mut v_nw = g0;
                    for l in 1..=lag {
                        let w = 1.0 - (l as f64 / (lag as f64 + 1.0));
                        let mut cov = 0.0;
                        for &(rs, re) in &regime_ranges {
                            if re > rs + l {
                                for i in (rs + l)..re {
                                    cov += (rets[i] - mean) * (rets[i - l] - mean);
                                }
                            }
                        }
                        v_nw += 2.0 * w * (cov / nf);
                    }
                    let nw = (v_nw > 1e-18).then_some(mean / (v_nw / nf).sqrt());
                    (Some(sr), sk, ek, nw)
                } else {
                    (None, 0.0, 0.0, None)
                }
            } else {
                (None, 0.0, 0.0, None)
            };
            let maker_pct = if total_fills[k] > 0 {
                (total_maker_fills[k] as f64 / total_fills[k] as f64) * 100.0
            } else {
                0.0
            };
            StatsSnapshot {
                bars: n,
                gross_pnl_usd: total_gross[k],
                net_pnl_usd: total_net[k],
                fills: total_fills[k],
                maker_fills: total_maker_fills[k],
                maker_pct,
                sr_bar,
                skew,
                excess_kurt,
                nw_t_stat,
                ..StatsSnapshot::default()
            }
        })
        .collect();
    let stat_refs: Vec<&StatsSnapshot> = synth_stats.iter().collect();
    let dsr = compute_multi_trial_dsr(&stat_refs);

    // Leave-One-Regime-Out (LORO) cross-regime OOS validation.
    let mut loro_sel_vals = Vec::new();
    let mut loro_sum = vec![0.0f64; k_trials];
    let mut loro_cnt = 0usize;
    if n_regimes >= 2 {
        for held_out in 0..n_regimes {
            let (hs, he) = regime_ranges[held_out];
            if he.saturating_sub(hs) < 5 {
                continue;
            }
            let oos_idx: Vec<usize> = (hs..he).collect();
            let mut is_idx = Vec::new();
            for (r, &(rs, re)) in regime_ranges.iter().enumerate() {
                if r != held_out {
                    is_idx.extend(rs..re);
                }
            }
            if is_idx.len() < 5 {
                continue;
            }
            let mut best_k = 0usize;
            let mut best_is = f64::NEG_INFINITY;
            for (k, rets) in combined_returns.iter().enumerate() {
                let sr = subset_sharpe(rets, &is_idx);
                if sr > best_is {
                    best_is = sr;
                    best_k = k;
                }
            }
            for (k, rets) in combined_returns.iter().enumerate() {
                let osr = subset_sharpe(rets, &oos_idx);
                loro_sum[k] += osr;
                if k == best_k {
                    loro_sel_vals.push(osr);
                }
            }
            loro_cnt += 1;
        }
    }
    let loro_selected_oos_sr =
        (!loro_sel_vals.is_empty()).then(|| loro_sel_vals.iter().sum::<f64>() / loro_sel_vals.len() as f64);
    let per_trial_loro_oos_sr = loro_sum
        .into_iter()
        .map(|s| (loro_cnt > 0).then_some(s / loro_cnt as f64))
        .collect();

    let mut ranked_trials: Vec<SweepTrialSummary> = specs
        .iter()
        .enumerate()
        .map(|(grid_idx, spec)| {
            let st = &synth_stats[grid_idx];
            SweepTrialSummary {
                grid_idx,
                label: spec.label(),
                fills: st.fills,
                maker_pct: st.maker_pct,
                gross_pnl_usd: st.gross_pnl_usd,
                net_pnl_usd: st.net_pnl_usd,
                is_sr_bar: st.sr_bar.unwrap_or(0.0),
                cscv_oos_sr: cscv.per_trial_mean_oos_sr[grid_idx],
                wf_oos_sr: cscv.per_trial_wf_oos_sr[grid_idx],
                nw_t: st.nw_t_stat,
                dsr_k: dsr.dsr_by_trial[grid_idx],
            }
        })
        .collect();
    ranked_trials.sort_by(|a, b| {
        b.is_sr_bar
            .total_cmp(&a.is_sr_bar)
            .then_with(|| a.grid_idx.cmp(&b.grid_idx))
    });

    MultiRegimeSweepReport {
        n_regimes,
        regime_bar_counts,
        sweep: SweepReport {
            target,
            k_trials,
            split_cfg,
            cscv,
            dsr,
            ranked_trials,
        },
        loro_selected_oos_sr,
        per_trial_loro_oos_sr,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lob_replay::RkyvZstdReader;
    use std::io::Cursor;

    fn next_uniform(state: &mut u64) -> f64 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((*state >> 11) as f64) / ((1u64 << 53) as f64)
    }

    fn next_normal(state: &mut u64) -> f64 {
        let u1 = next_uniform(state).max(1e-12);
        let u2 = next_uniform(state);
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }

    #[test]
    fn purged_embargo_splits_enforce_zero_overlap() {
        let n_bars = 400usize;
        let bar_ts_ns: Vec<u64> = (0..n_bars).map(|i| (i as u64) * 100_000_000).collect();
        let bar_event_idx: Vec<usize> = (0..n_bars).map(|i| i * 12).collect();
        let cfg = SplitConfig {
            n_blocks: 8,
            purge_bars: 5,
            purge_ns: 600_000_000,
            embargo_events: 80,
        };

        let all_splits = cscv_splits(&bar_ts_ns, &bar_event_idx, cfg)
            .into_iter()
            .chain(purged_walk_forward_splits(&bar_ts_ns, &bar_event_idx, cfg));

        let mut checked = 0usize;
        for sp in all_splits {
            checked += 1;
            for &i in &sp.is_indices {
                for &j in &sp.oos_indices {
                    assert_ne!(i, j, "IS and OOS share bar {i}");
                    assert!(
                        i.abs_diff(j) > cfg.purge_bars,
                        "purge_bars violated: i={i} j={j}"
                    );
                    assert!(
                        bar_event_idx[i].abs_diff(bar_event_idx[j]) > cfg.embargo_events,
                        "embargo_events violated: i={i} j={j}"
                    );
                    assert!(
                        bar_ts_ns[i].abs_diff(bar_ts_ns[j]) > cfg.purge_ns,
                        "purge_ns violated: i={i} j={j}"
                    );
                }
            }
        }
        assert_eq!(checked, 70 + 7);
    }

    #[test]
    fn cscv_pbo_distinguishes_pure_noise_from_planted_signal() {
        let t_len = 640usize;
        let k_trials = 60usize;
        let bar_ts_ns: Vec<u64> = (0..t_len).map(|i| (i as u64) * 1_000_000).collect();
        let bar_event_idx: Vec<usize> = (0..t_len).collect();
        let cfg = SplitConfig {
            n_blocks: 8,
            purge_bars: 4,
            purge_ns: 0,
            embargo_events: 4,
        };

        // Pure zero-drift noise across 25 deterministic seeds (theoretical E[PBO] = 0.50;
        // single-matrix variance across correlated CSCV splits is wide).
        let mut pbo_sum = 0.0;
        for seed in 1..=25u64 {
            let mut rng = 0x9E37_79B9_7F4A_7C15u64.wrapping_mul(seed);
            let mat: Vec<Vec<f64>> = (0..32usize)
                .map(|_| (0..320usize).map(|_| next_normal(&mut rng)).collect())
                .collect();
            let rep = compute_cscv_pbo(&mat, &bar_ts_ns[..320], &bar_event_idx[..320], cfg);
            assert!((0.0..=1.0).contains(&rep.pbo));
            assert_eq!(rep.valid_splits, 70);
            pbo_sum += rep.pbo;
        }
        let mean_noise_pbo = pbo_sum / 25.0;
        assert!(
            (0.45..=0.60).contains(&mean_noise_pbo),
            "expected ~0.50 PBO on pure noise, got mean={mean_noise_pbo}"
        );

        // Planted signal in trial 0 (+0.30 sigma drift per bar) vs 59 noise trials.
        let mut rng = 0xCAFE_BABE_DEAD_BEEFu64;
        let mat_sig: Vec<Vec<f64>> = (0..k_trials)
            .map(|k| {
                let drift = if k == 0 { 0.30 } else { 0.0 };
                (0..t_len).map(|_| drift + next_normal(&mut rng)).collect()
            })
            .collect();
        let rep_sig = compute_cscv_pbo(&mat_sig, &bar_ts_ns, &bar_event_idx, cfg);
        assert!((0.0..=1.0).contains(&rep_sig.pbo));
        assert!(
            rep_sig.pbo < 0.2,
            "expected low PBO on planted signal, got {}",
            rep_sig.pbo
        );
        assert!(
            rep_sig.wf_selected_oos_sr.unwrap() > 0.0,
            "expected positive WF-selected OOS Sharpe on planted signal, got {:?}",
            rep_sig.wf_selected_oos_sr
        );
    }

    #[test]
    fn multi_trial_dsr_penalizes_larger_k() {
        let mk_stat = |sr: f64| StatsSnapshot {
            bars: 300,
            sr_bar: Some(sr),
            skew: 0.0,
            excess_kurt: 0.0,
            ..StatsSnapshot::default()
        };
        let stats: Vec<StatsSnapshot> = (0..60)
            .map(|k| mk_stat(if k == 0 { 0.20 } else { (k as f64 - 30.0) * 0.005 }))
            .collect();
        let r1 = [&stats[0]];
        let r5: Vec<&StatsSnapshot> = stats[..5].iter().collect();
        let r60: Vec<&StatsSnapshot> = stats.iter().collect();

        let d1 = compute_multi_trial_dsr(&r1);
        let d5 = compute_multi_trial_dsr(&r5);
        let d60 = compute_multi_trial_dsr(&r60);
        assert!(
            d60.dsr_by_trial[0] < d5.dsr_by_trial[0] && d5.dsr_by_trial[0] < d1.dsr_by_trial[0],
            "d1={} d5={} d60={}",
            d1.dsr_by_trial[0],
            d5.dsr_by_trial[0],
            d60.dsr_by_trial[0]
        );
    }

    #[test]
    fn parallel_sweep_is_bit_deterministic_on_sample_capture() {
        let bytes = include_bytes!("../../ui-gpui/assets/sample_capture.lobe");
        let events: Vec<NormalizedEvent> = RkyvZstdReader::new(Cursor::new(bytes.as_slice()))
            .expect("open sample")
            .collect::<Result<Vec<_>, _>>()
            .expect("decode sample");

        let rcfg = ResearchConfig::default();
        let scfg = SplitConfig {
            n_blocks: 8,
            purge_bars: 10,
            purge_ns: 0,
            embargo_events: 200,
        };
        let s1 = run_parameter_sweep(&events, SweepTarget::Ofi, &rcfg, scfg);
        let s2 = run_parameter_sweep(&events, SweepTarget::Ofi, &rcfg, scfg);

        assert_eq!(s1.k_trials, 54);
        assert!(s1.cscv.valid_splits > 0, "expected valid CSCV splits on sample_capture.lobe");
        assert_eq!(s1.cscv.pbo.to_bits(), s2.cscv.pbo.to_bits());
        assert_eq!(s1.dsr.sr_benchmark.to_bits(), s2.dsr.sr_benchmark.to_bits());
        for (a, b) in s1.ranked_trials.iter().zip(s2.ranked_trials.iter()).take(5) {
            assert_eq!(a.grid_idx, b.grid_idx);
            assert_eq!(a.net_pnl_usd.to_bits(), b.net_pnl_usd.to_bits());
            assert_eq!(a.is_sr_bar.to_bits(), b.is_sr_bar.to_bits());
            assert_eq!(a.cscv_oos_sr.to_bits(), b.cscv_oos_sr.to_bits());
            assert_eq!(a.dsr_k.to_bits(), b.dsr_k.to_bits());
        }
    }

    #[test]
    fn multi_regime_sweep_resets_state_and_computes_loro() {
        let bytes = include_bytes!("../../ui-gpui/assets/sample_capture.lobe");
        let events: Vec<NormalizedEvent> = RkyvZstdReader::new(Cursor::new(bytes.as_slice()))
            .expect("open sample")
            .collect::<Result<Vec<_>, _>>()
            .expect("decode sample");

        let rcfg = ResearchConfig::default();
        let scfg = SplitConfig {
            n_blocks: 8,
            purge_bars: 10,
            purge_ns: 0,
            embargo_events: 200,
        };
        let streams = [events.as_slice(), events.as_slice()];
        let m1 = run_multi_regime_sweep(&streams, SweepTarget::Ofi, &rcfg, scfg);
        let m2 = run_multi_regime_sweep(&streams, SweepTarget::Ofi, &rcfg, scfg);

        assert_eq!(m1.n_regimes, 2);
        assert_eq!(m1.regime_bar_counts.len(), 2);
        assert_eq!(m1.regime_bar_counts[0], m1.regime_bar_counts[1]);
        assert!(m1.loro_selected_oos_sr.is_some());
        assert_eq!(
            m1.loro_selected_oos_sr.unwrap().to_bits(),
            m2.loro_selected_oos_sr.unwrap().to_bits()
        );
        assert_eq!(m1.sweep.cscv.pbo.to_bits(), m2.sweep.cscv.pbo.to_bits());
        assert_eq!(m1.sweep.dsr.sr_benchmark.to_bits(), m2.sweep.dsr.sr_benchmark.to_bits());

        // 15 Unix-epoch (~1.7e18 ns) regimes must never saturate u64::MAX under purge_ns.
        let many_streams = vec![events.as_slice(); 15];
        let scfg_purge = SplitConfig {
            n_blocks: 8,
            purge_bars: 10,
            purge_ns: 1_000_000_000,
            embargo_events: 200,
        };
        let m15 = run_multi_regime_sweep(&many_streams, SweepTarget::Ofi, &rcfg, scfg_purge);
        assert_eq!(m15.n_regimes, 15);
        assert_eq!(m15.sweep.cscv.valid_splits, 70);
    }
}
