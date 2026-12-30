use core::f64::consts::FRAC_1_SQRT_2;

const INV_SQRT_2PI: f64 = 0.398_942_280_401_432_7;

#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum OptionKind {
    Call,
    Put,
}

/// Analytical Black-76 option Greeks (`theta` per year, `vega` per 1.00 vol change).
#[derive(Copy, Clone, PartialEq, Debug, Default)]
pub struct Greeks {
    pub delta: f64,
    pub gamma: f64,
    pub vega: f64,
    pub theta: f64,
}

#[inline]
pub fn norm_pdf(x: f64) -> f64 {
    INV_SQRT_2PI * (-0.5 * x * x).exp()
}

/// Abramowitz & Stegun `7.1.26` standard normal CDF (max error `< 1.5e-7`).
#[inline]
pub fn norm_cdf(x: f64) -> f64 {
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let z = x.abs() * FRAC_1_SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let erf_approx = 1.0
        - (((((1.061_405_429 * t - 1.453_152_027) * t) + 1.421_413_741) * t - 0.284_496_736) * t
            + 0.254_829_592)
            * t
            * (-z * z).exp();
    0.5 * (1.0 + sign * erf_approx)
}

#[inline]
fn d1_d2(forward: f64, strike: f64, t_years: f64, vol: f64) -> (f64, f64, f64) {
    let sqrt_t = t_years.sqrt();
    let vol_sqrt_t = vol * sqrt_t;
    let d1 = ((forward / strike).ln() + 0.5 * vol * vol * t_years) / vol_sqrt_t;
    let d2 = d1 - vol_sqrt_t;
    (d1, d2, sqrt_t)
}

/// Black-76 option price on forward `F` with discount factor `df = exp(-rT)`.
#[inline]
pub fn price_b76(
    kind: OptionKind,
    forward: f64,
    strike: f64,
    t_years: f64,
    vol: f64,
    df: f64,
) -> f64 {
    if forward <= 0.0 || strike <= 0.0 || t_years <= 0.0 || vol <= 0.0 || df <= 0.0 {
        return match kind {
            OptionKind::Call => df.max(0.0) * (forward - strike).max(0.0),
            OptionKind::Put => df.max(0.0) * (strike - forward).max(0.0),
        };
    }
    let (d1, d2, _) = d1_d2(forward, strike, t_years, vol);
    match kind {
        OptionKind::Call => df * (forward * norm_cdf(d1) - strike * norm_cdf(d2)),
        OptionKind::Put => df * (strike * norm_cdf(-d2) - forward * norm_cdf(-d1)),
    }
}

/// Analytical Black-76 Greeks (`delta`, `gamma`, `vega`, `theta`).
#[inline]
pub fn greeks_b76(
    kind: OptionKind,
    forward: f64,
    strike: f64,
    t_years: f64,
    vol: f64,
    df: f64,
) -> Greeks {
    if forward <= 0.0 || strike <= 0.0 || t_years <= 0.0 || vol <= 0.0 || df <= 0.0 {
        return Greeks::default();
    }
    let (d1, d2, sqrt_t) = d1_d2(forward, strike, t_years, vol);
    let pdf = norm_pdf(d1);
    let (delta, price) = match kind {
        OptionKind::Call => (
            df * norm_cdf(d1),
            df * (forward * norm_cdf(d1) - strike * norm_cdf(d2)),
        ),
        OptionKind::Put => (
            -df * norm_cdf(-d1),
            df * (strike * norm_cdf(-d2) - forward * norm_cdf(-d1)),
        ),
    };
    let gamma = (df * pdf) / (forward * vol * sqrt_t);
    let vega = df * forward * pdf * sqrt_t;
    let r = -df.ln() / t_years;
    let theta = -(df * forward * pdf * vol) / (2.0 * sqrt_t) + r * price;
    Greeks {
        delta,
        gamma,
        vega,
        theta,
    }
}

/// Solves Black-76 implied volatility using Brenner-Subrahmanyam seed, Newton-Raphson
/// (up to 12 iterations), and guaranteed bisection fallback on `[1e-4, 5.0]`.
pub fn implied_vol_b76(
    kind: OptionKind,
    forward: f64,
    strike: f64,
    t_years: f64,
    df: f64,
    market_price: f64,
) -> Option<f64> {
    if !forward.is_finite()
        || !strike.is_finite()
        || !t_years.is_finite()
        || !df.is_finite()
        || !market_price.is_finite()
        || forward <= 0.0
        || strike <= 0.0
        || t_years <= 0.0
        || df <= 0.0
    {
        return None;
    }

    let intrinsic = match kind {
        OptionKind::Call => df * (forward - strike).max(0.0),
        OptionKind::Put => df * (strike - forward).max(0.0),
    };
    let upper = match kind {
        OptionKind::Call => df * forward,
        OptionKind::Put => df * strike,
    };
    if market_price < intrinsic - 1e-12 || market_price >= upper {
        return None;
    }
    if (market_price - intrinsic).abs() <= 1e-12 {
        return Some(1e-4);
    }

    // Brenner-Subrahmanyam initial guess (clamped into solver bracket).
    let mut vol = ((market_price / (df * forward)) * (core::f64::consts::TAU / t_years).sqrt())
        .clamp(0.05, 2.5);

    const MIN_VOL: f64 = 1e-4;
    const MAX_VOL: f64 = 5.0;
    let tol = 1e-11 * market_price.max(1.0);

    for _ in 0..12 {
        let p = price_b76(kind, forward, strike, t_years, vol, df);
        let diff = p - market_price;
        if diff.abs() < tol {
            return Some(vol);
        }
        let vega = greeks_b76(kind, forward, strike, t_years, vol, df).vega;
        if vega < 1e-14 {
            break;
        }
        let next = vol - diff / vega;
        if !next.is_finite() || next <= MIN_VOL || next >= MAX_VOL {
            break;
        }
        vol = next;
    }

    // Guaranteed bisection fallback.
    let mut lo = MIN_VOL;
    let mut hi = MAX_VOL;
    let p_lo = price_b76(kind, forward, strike, t_years, lo, df) - market_price;
    let p_hi = price_b76(kind, forward, strike, t_years, hi, df) - market_price;
    if p_lo > 0.0 || p_hi < 0.0 {
        return None;
    }
    for _ in 0..80 {
        let mid = 0.5 * (lo + hi);
        let diff = price_b76(kind, forward, strike, t_years, mid, df) - market_price;
        if diff.abs() < tol || (hi - lo) < 1e-11 {
            return Some(mid);
        }
        if diff > 0.0 {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    Some(0.5 * (lo + hi))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black76_iv_round_trip_and_parity() {
        let f = 95_000.0;
        let df = 0.99;
        for &t in &[7.0 / 365.0, 30.0 / 365.0, 180.0 / 365.0] {
            for &k in &[75_000.0, 95_000.0, 115_000.0] {
                for &iv_true in &[0.35, 0.55, 0.95] {
                    let c = price_b76(OptionKind::Call, f, k, t, iv_true, df);
                    let p = price_b76(OptionKind::Put, f, k, t, iv_true, df);
                    // Put-call parity: C - P = df * (F - K).
                    assert!(((c - p) - df * (f - k)).abs() < 1e-4);

                    let gc = greeks_b76(OptionKind::Call, f, k, t, iv_true, df);
                    let gp = greeks_b76(OptionKind::Put, f, k, t, iv_true, df);
                    assert!((gc.gamma - gp.gamma).abs() < 1e-12);
                    assert!((gc.vega - gp.vega).abs() < 1e-9);

                    let iv_c = implied_vol_b76(OptionKind::Call, f, k, t, df, c).unwrap();
                    let iv_p = implied_vol_b76(OptionKind::Put, f, k, t, df, p).unwrap();
                    assert!(
                        (iv_c - iv_true).abs() < 1e-5,
                        "call round-trip mismatch: {iv_c} vs {iv_true}"
                    );
                    assert!(
                        (iv_p - iv_true).abs() < 1e-5,
                        "put round-trip mismatch: {iv_p} vs {iv_true}"
                    );
                }
            }
        }
    }

    #[test]
    fn rejects_arbitrage_violating_prices() {
        assert_eq!(
            implied_vol_b76(OptionKind::Call, 100.0, 90.0, 0.25, 1.0, 5.0),
            None
        );
        assert_eq!(
            implied_vol_b76(OptionKind::Call, 100.0, 90.0, 0.25, 1.0, 105.0),
            None
        );
    }

    #[test]
    fn greeks_match_finite_differences_with_nonzero_rate() {
        let f = 95_000.0;
        let k = 90_000.0;
        let t: f64 = 90.0 / 365.0;
        let vol: f64 = 0.60;
        let r: f64 = 0.05;
        let df = (-r * t).exp();

        for kind in [OptionKind::Call, OptionKind::Put] {
            let g = greeks_b76(kind, f, k, t, vol, df);

            let eps_f = 1.0;
            let p_up = price_b76(kind, f + eps_f, k, t, vol, df);
            let p_dn = price_b76(kind, f - eps_f, k, t, vol, df);
            let p_0 = price_b76(kind, f, k, t, vol, df);
            let fd_delta = (p_up - p_dn) / (2.0 * eps_f);
            let fd_gamma = (p_up - 2.0 * p_0 + p_dn) / (eps_f * eps_f);
            assert!((g.delta - fd_delta).abs() < 1e-5, "{kind:?} delta {} vs {fd_delta}", g.delta);
            assert!((g.gamma - fd_gamma).abs() < 1e-7, "{kind:?} gamma {} vs {fd_gamma}", g.gamma);

            let eps_v = 1e-3;
            let fd_vega = (price_b76(kind, f, k, t, vol + eps_v, df)
                - price_b76(kind, f, k, t, vol - eps_v, df))
                / (2.0 * eps_v);
            assert!(
                (g.vega - fd_vega).abs() / g.vega.abs().max(1.0) < 1e-4,
                "{kind:?} vega {} vs {fd_vega}",
                g.vega
            );

            // Theta = -dV/dT holding r fixed (df(T) = exp(-rT)).
            let eps_t = 1e-5;
            let p_tp = price_b76(kind, f, k, t + eps_t, vol, (-r * (t + eps_t)).exp());
            let p_tm = price_b76(kind, f, k, t - eps_t, vol, (-r * (t - eps_t)).exp());
            let fd_theta = -(p_tp - p_tm) / (2.0 * eps_t);
            assert!(
                (g.theta - fd_theta).abs() < 1e-1,
                "{kind:?} theta {} vs {fd_theta}",
                g.theta
            );
        }
    }
}
