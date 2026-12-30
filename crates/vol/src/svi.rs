use crate::black76::{OptionKind, greeks_b76, implied_vol_b76};
use crate::deribit::OptionQuote;
use crate::gex::{GexSummary, compute_gex};
use std::collections::BTreeMap;

/// Raw SVI parameterization of total implied variance `w(k) = σ(k)^2 * T`.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct SviParams {
    pub a: f64,
    pub b: f64,
    pub rho: f64,
    pub m: f64,
    pub sigma: f64,
}

impl SviParams {
    #[inline]
    pub fn total_var(&self, k: f64) -> f64 {
        let d = k - self.m;
        self.a + self.b * (self.rho * d + (d * d + self.sigma * self.sigma).sqrt())
    }

    #[inline]
    pub fn dw_dk(&self, k: f64) -> f64 {
        let d = k - self.m;
        let s = (d * d + self.sigma * self.sigma).sqrt();
        self.b * (self.rho + d / s)
    }

    #[inline]
    pub fn d2w_dk2(&self, k: f64) -> f64 {
        let d = k - self.m;
        let s2 = d * d + self.sigma * self.sigma;
        self.b * (self.sigma * self.sigma) / (s2 * s2.sqrt())
    }

    /// Gatheral-Jacquier butterfly density function `g(k)`; must satisfy `g(k) >= 0`.
    #[inline]
    pub fn butterfly_g(&self, k: f64) -> f64 {
        let w = self.total_var(k).max(1e-8);
        let wp = self.dw_dk(k);
        let wpp = self.d2w_dk2(k);
        let t1 = 1.0 - (k * wp) / (2.0 * w);
        t1 * t1 - 0.25 * wp * wp * (1.0 / w + 0.25) + 0.5 * wpp
    }

    #[inline]
    pub fn iv(&self, k: f64, t_years: f64) -> f64 {
        if t_years <= 0.0 {
            return 0.0;
        }
        (self.total_var(k).max(1e-6) / t_years).sqrt()
    }

    #[inline]
    fn clamp_feasible(&mut self) {
        self.b = self.b.clamp(0.0, 2.0);
        self.rho = self.rho.clamp(-0.98, 0.98);
        self.m = self.m.clamp(-0.8, 0.8);
        self.sigma = self.sigma.clamp(0.02, 2.0);
        let min_w = self.a + self.b * self.sigma * (1.0 - self.rho * self.rho).sqrt();
        if min_w < 1e-5 {
            self.a += 1e-5 - min_w;
        }
    }
}

fn mse(params: SviParams, pts: &[(f64, f64)]) -> f64 {
    if pts.is_empty() {
        return 0.0;
    }
    let sum: f64 = pts
        .iter()
        .map(|&(k, w)| {
            let e = params.total_var(k) - w;
            e * e
        })
        .sum();
    sum / pts.len() as f64
}

/// Fits raw SVI parameters to `(log_moneyness k, total_var w)` pairs via deterministic
/// multi-scale coordinate descent (zero external optimizer dependencies).
pub fn fit_svi_slice(points: &[(f64, f64)]) -> SviParams {
    let mean_w = if points.is_empty() {
        0.04
    } else {
        points.iter().map(|p| p.1).sum::<f64>() / points.len() as f64
    };
    let mut best = SviParams {
        a: (mean_w * 0.5).max(1e-4),
        b: (mean_w * 2.0).clamp(0.02, 0.5),
        rho: -0.25,
        m: 0.0,
        sigma: 0.20,
    };
    best.clamp_feasible();
    if points.len() < 3 {
        return best;
    }

    let mut best_err = mse(best, points);
    let mut step = 0.5;
    for _ in 0..8 {
        for _ in 0..24 {
            let mut improved = false;
            for dim in 0..5 {
                let delta = match dim {
                    0 => step * mean_w.max(0.01),
                    1 => step * 0.15,
                    2 => step * 0.25,
                    3 => step * 0.15,
                    _ => step * 0.15,
                };
                for dir in [-1.0, 1.0] {
                    let mut cand = best;
                    match dim {
                        0 => cand.a += dir * delta,
                        1 => cand.b += dir * delta,
                        2 => cand.rho += dir * delta,
                        3 => cand.m += dir * delta,
                        _ => cand.sigma += dir * delta,
                    }
                    cand.clamp_feasible();
                    let err = mse(cand, points);
                    if err < best_err {
                        best = cand;
                        best_err = err;
                        improved = true;
                    }
                }
            }
            if !improved {
                break;
            }
        }
        step *= 0.5;
    }
    best
}

/// Static no-arbitrage diagnostics across fitted SVI slices.
#[derive(Copy, Clone, PartialEq, Debug, Default)]
pub struct NoArbReport {
    pub butterfly_violations: usize,
    pub calendar_violations: usize,
    pub min_butterfly_g: f64,
    pub min_calendar_dw: f64,
}

impl NoArbReport {
    #[inline]
    pub fn is_arb_free(&self) -> bool {
        self.butterfly_violations == 0 && self.calendar_violations == 0
    }
}

/// Evaluates butterfly (`g(k) >= 0`) and calendar (`w(k, T_{i+1}) >= w(k, T_i)`)
/// static arbitrage conditions on a 41-point grid `k ∈ [-0.5, 0.5]`.
pub fn check_surface_no_arb(slices: &[(f64, SviParams)]) -> NoArbReport {
    let mut butterfly_violations = 0usize;
    let mut calendar_violations = 0usize;
    let mut min_g = f64::INFINITY;
    let mut min_dw = f64::INFINITY;

    let grid_n = 41usize;
    for &( _t, svi ) in slices {
        for i in 0..grid_n {
            let k = -0.5 + (i as f64 / (grid_n - 1) as f64);
            let g = svi.butterfly_g(k);
            if g < min_g {
                min_g = g;
            }
            if g < -1e-6 {
                butterfly_violations += 1;
            }
        }
    }

    for w in slices.windows(2) {
        let (_, s0) = w[0];
        let (_, s1) = w[1];
        for i in 0..grid_n {
            let k = -0.5 + (i as f64 / (grid_n - 1) as f64);
            let dw = s1.total_var(k) - s0.total_var(k);
            if dw < min_dw {
                min_dw = dw;
            }
            if dw < -1e-6 {
                calendar_violations += 1;
            }
        }
    }

    NoArbReport {
        butterfly_violations,
        calendar_violations,
        min_butterfly_g: if min_g.is_finite() { min_g } else { 0.0 },
        min_calendar_dw: if min_dw.is_finite() { min_dw } else { 0.0 },
    }
}

#[derive(Copy, Clone, PartialEq, Debug)]
pub struct SmilePoint {
    pub strike: f64,
    pub log_moneyness: f64,
    pub market_iv: f64,
    pub delta: f64,
}

#[derive(Clone, PartialEq, Debug)]
pub struct ExpirySlice {
    pub label: String,
    pub t_years: f64,
    pub forward: f64,
    pub atm_iv: f64,
    pub rr_25d: f64,
    pub bf_25d: f64,
    pub svi: SviParams,
    pub points: Vec<SmilePoint>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct VolSurface {
    pub spot: f64,
    pub slices: Vec<ExpirySlice>,
    pub gex: GexSummary,
    pub no_arb: NoArbReport,
}

impl VolSurface {
    /// Builds a full fitted SVI volatility surface, GEX profile, and no-arbitrage report
    /// from raw normalized option quotes.
    pub fn build(quotes: &[OptionQuote], spot: f64) -> Self {
        let mut by_exp: BTreeMap<String, Vec<&OptionQuote>> = BTreeMap::new();
        for q in quotes {
            if q.t_years > 1e-4 && q.forward > 0.0 && q.strike > 0.0 {
                by_exp.entry(q.expiry_label.clone()).or_default().push(q);
            }
        }

        let mut slices = Vec::with_capacity(by_exp.len());
        for (label, qs) in by_exp {
            let t_years = qs[0].t_years;
            let forward = qs[0].forward;
            let mut per_strike: BTreeMap<i64, (f64, Vec<f64>)> = BTreeMap::new();
            for q in qs {
                // Prefer OTM option for cleaner smile quoting (puts below F, calls above F).
                let is_otm = (q.kind == OptionKind::Put && q.strike <= forward)
                    || (q.kind == OptionKind::Call && q.strike >= forward);
                let iv = q
                    .mid_usd()
                    .and_then(|mid| {
                        implied_vol_b76(q.kind, q.forward, q.strike, q.t_years, 1.0, mid)
                    })
                    .unwrap_or(q.mark_iv);
                if !(0.05..=3.5).contains(&iv) {
                    continue;
                }
                let key = q.strike.round() as i64;
                let entry = per_strike.entry(key).or_insert((q.strike, Vec::new()));
                if is_otm || entry.1.is_empty() {
                    entry.1.push(iv);
                }
            }

            let mut points = Vec::with_capacity(per_strike.len());
            let mut fit_pts = Vec::with_capacity(per_strike.len());
            for (_k, (strike, ivs)) in per_strike {
                let iv = ivs.iter().sum::<f64>() / ivs.len() as f64;
                let k = (strike / forward).ln();
                let delta = greeks_b76(OptionKind::Call, forward, strike, t_years, iv, 1.0).delta;
                points.push(SmilePoint {
                    strike,
                    log_moneyness: k,
                    market_iv: iv,
                    delta,
                });
                fit_pts.push((k, iv * iv * t_years));
            }
            if points.is_empty() {
                continue;
            }
            let svi = fit_svi_slice(&fit_pts);
            let atm_iv = svi.iv(0.0, t_years);
            let sqrt_t = t_years.sqrt();
            // Fixed-point solve for exact Black-76 25Δ call/put log-moneyness:
            // d1 = (-k + 0.5 * w(k)) / sqrt(w(k)) = ∓0.67448975 => k = ±0.67448975 * sqrt(w(k)) + 0.5 * w(k).
            const Z_25: f64 = 0.674_489_75;
            let mut k_25c = Z_25 * atm_iv * sqrt_t + 0.5 * atm_iv * atm_iv * t_years;
            let mut k_25p = -Z_25 * atm_iv * sqrt_t + 0.5 * atm_iv * atm_iv * t_years;
            for _ in 0..4 {
                let wc = svi.total_var(k_25c).max(1e-6);
                k_25c = Z_25 * wc.sqrt() + 0.5 * wc;
                let wp = svi.total_var(k_25p).max(1e-6);
                k_25p = -Z_25 * wp.sqrt() + 0.5 * wp;
            }
            let iv_25c = svi.iv(k_25c, t_years);
            let iv_25p = svi.iv(k_25p, t_years);
            let rr_25d = iv_25c - iv_25p;
            let bf_25d = 0.5 * (iv_25c + iv_25p) - atm_iv;

            slices.push(ExpirySlice {
                label,
                t_years,
                forward,
                atm_iv,
                rr_25d,
                bf_25d,
                svi,
                points,
            });
        }

        slices.sort_by(|a, b| a.t_years.total_cmp(&b.t_years));
        let svi_pairs: Vec<(f64, SviParams)> =
            slices.iter().map(|s| (s.t_years, s.svi)).collect();
        let no_arb = check_surface_no_arb(&svi_pairs);
        let gex = compute_gex(quotes, spot);

        Self {
            spot,
            slices,
            gex,
            no_arb,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deribit::sample_btc_chain;

    #[test]
    fn mock_surface_fits_svi_cleanly_and_is_arb_free() {
        let chain = sample_btc_chain(95_000.0);
        let surf = VolSurface::build(&chain, 95_000.0);
        assert_eq!(surf.slices.len(), 6);
        assert!(
            surf.no_arb.is_arb_free(),
            "expected arb-free mock surface, got {:?}",
            surf.no_arb
        );
        for s in &surf.slices {
            assert!(s.atm_iv > 0.25 && s.atm_iv < 1.2);
            // Front-end BTC slices exhibit negative 25Δ RR (put skew > call wing).
            if s.t_years <= 35.0 / 365.0 {
                assert!(s.rr_25d < 0.0, "expected negative front RR for {}, got {}", s.label, s.rr_25d);
            }
        }
    }

    #[test]
    fn detects_calendar_and_butterfly_arbitrage() {
        // Inverted calendar: longer expiry has strictly lower total variance.
        let s_short = SviParams {
            a: 0.08,
            b: 0.05,
            rho: 0.0,
            m: 0.0,
            sigma: 0.2,
        };
        let s_long = SviParams {
            a: 0.02,
            b: 0.05,
            rho: 0.0,
            m: 0.0,
            sigma: 0.2,
        };
        let rep = check_surface_no_arb(&[(0.1, s_short), (0.5, s_long)]);
        assert!(rep.calendar_violations > 0);
        assert!(!rep.is_arb_free());

        // Extreme steep wing triggers negative Gatheral-Jacquier butterfly density.
        let s_bf = SviParams {
            a: 0.002,
            b: 1.8,
            rho: -0.95,
            m: 0.0,
            sigma: 0.03,
        };
        let rep_bf = check_surface_no_arb(&[(0.1, s_bf)]);
        assert!(rep_bf.butterfly_violations > 0);
        assert!(!rep_bf.is_arb_free());
    }
}
