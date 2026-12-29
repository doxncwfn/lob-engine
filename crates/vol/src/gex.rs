use crate::black76::{OptionKind, greeks_b76, implied_vol_b76};
use crate::deribit::OptionQuote;
use std::collections::BTreeMap;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum GexRegime {
    LongGamma,
    ShortGamma,
}

impl GexRegime {
    pub const fn label(self) -> &'static str {
        match self {
            Self::LongGamma => "LONG GAMMA",
            Self::ShortGamma => "SHORT GAMMA",
        }
    }
}

/// Dealer gamma exposure aggregated at a single strike (USD per 1% spot move).
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct StrikeGex {
    pub strike: f64,
    pub call_gex: f64,
    pub put_gex: f64,
    pub net_gex: f64,
    pub call_oi: f64,
    pub put_oi: f64,
}

#[derive(Clone, PartialEq, Debug)]
pub struct GexSummary {
    pub spot: f64,
    pub total_net_gex: f64,
    pub regime: GexRegime,
    pub gamma_flip: Option<f64>,
    pub call_wall: Option<f64>,
    pub put_wall: Option<f64>,
    pub by_strike: Vec<StrikeGex>,
}

/// Aggregates dealer Gamma Exposure across `quotes` assuming standard dealer positioning
/// proxy: long calls (`+gamma * OI * S^2 * 0.01`), short puts (`-gamma * OI * S^2 * 0.01`).
pub fn compute_gex(quotes: &[OptionQuote], spot: f64) -> GexSummary {
    let mut map: BTreeMap<i64, StrikeGex> = BTreeMap::new();
    let s2_pct = spot * spot * 0.01;

    for q in quotes {
        if q.open_interest <= 0.0 || q.t_years <= 0.0 || q.forward <= 0.0 {
            continue;
        }
        let iv = q
            .mid_usd()
            .and_then(|mid| implied_vol_b76(q.kind, q.forward, q.strike, q.t_years, 1.0, mid))
            .unwrap_or(q.mark_iv);
        if iv <= 1e-4 {
            continue;
        }
        let gamma = greeks_b76(q.kind, q.forward, q.strike, q.t_years, iv, 1.0).gamma;
        let gex_usd = gamma * q.open_interest * s2_pct;
        let key = q.strike.round() as i64;
        let entry = map.entry(key).or_insert(StrikeGex {
            strike: q.strike,
            call_gex: 0.0,
            put_gex: 0.0,
            net_gex: 0.0,
            call_oi: 0.0,
            put_oi: 0.0,
        });
        match q.kind {
            OptionKind::Call => {
                entry.call_gex += gex_usd;
                entry.call_oi += q.open_interest;
            }
            OptionKind::Put => {
                entry.put_gex -= gex_usd;
                entry.put_oi += q.open_interest;
            }
        }
        entry.net_gex = entry.call_gex + entry.put_gex;
    }

    let by_strike: Vec<StrikeGex> = map.into_values().collect();
    let total_net_gex: f64 = by_strike.iter().map(|s| s.net_gex).sum();
    let regime = if total_net_gex >= 0.0 {
        GexRegime::LongGamma
    } else {
        GexRegime::ShortGamma
    };

    let call_wall = by_strike
        .iter()
        .filter(|s| s.call_gex > 0.0)
        .max_by(|a, b| a.call_gex.total_cmp(&b.call_gex))
        .map(|s| s.strike);
    let put_wall = by_strike
        .iter()
        .filter(|s| s.put_gex < 0.0)
        .min_by(|a, b| a.put_gex.total_cmp(&b.put_gex))
        .map(|s| s.strike);

    // Find per-strike net GEX zero crossing closest to spot (linear interpolation).
    let mut best_flip: Option<(f64, f64)> = None;
    for w in by_strike.windows(2) {
        let (a, b) = (w[0], w[1]);
        if (a.net_gex <= 0.0 && b.net_gex > 0.0) || (a.net_gex >= 0.0 && b.net_gex < 0.0) {
            let denom = b.net_gex - a.net_gex;
            if denom.abs() > 1e-12 {
                let frac = (-a.net_gex / denom).clamp(0.0, 1.0);
                let flip = a.strike + frac * (b.strike - a.strike);
                let dist = (flip - spot).abs();
                if best_flip.is_none_or(|(_, d)| dist < d) {
                    best_flip = Some((flip, dist));
                }
            }
        }
    }

    GexSummary {
        spot,
        total_net_gex,
        regime,
        gamma_flip: best_flip.map(|(f, _)| f),
        call_wall,
        put_wall,
        by_strike,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deribit::sample_btc_chain;

    #[test]
    fn gex_identifies_call_wall_put_wall_and_flip() {
        let spot = 95_000.0;
        let chain = sample_btc_chain(spot);
        let gex = compute_gex(&chain, spot);
        assert!(!gex.by_strike.is_empty());
        let cw = gex.call_wall.expect("call wall");
        let pw = gex.put_wall.expect("put wall");
        assert!(cw > spot, "expected call wall > spot, got {cw}");
        assert!(pw < spot, "expected put wall < spot, got {pw}");
        let flip = gex.gamma_flip.expect("gamma flip");
        assert!(flip >= pw && flip <= cw, "flip {flip} outside [{pw}, {cw}]");
    }
}
