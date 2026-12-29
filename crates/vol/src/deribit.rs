use crate::black76::{OptionKind, price_b76};
use serde::Deserialize;
use thiserror::Error;

pub const DERIBIT_BTC_OPTIONS_URL: &str =
    "https://www.deribit.com/api/v2/public/get_book_summary_by_currency?currency=BTC&kind=option";

const SECS_PER_YEAR: f64 = 365.0 * 86_400.0;

#[derive(Debug, Clone, Eq, PartialEq, Error)]
pub enum VolError {
    #[error("Deribit JSON parse error: {0}")]
    JsonParse(String),

    #[error("empty options chain")]
    EmptyChain,
}

/// Normalized options quote with prices converted to USD (`bid_usd`/`ask_usd`).
#[derive(Clone, PartialEq, Debug)]
pub struct OptionQuote {
    pub instrument: String,
    pub expiry_label: String,
    pub t_years: f64,
    pub strike: f64,
    pub kind: OptionKind,
    pub forward: f64,
    pub bid_usd: Option<f64>,
    pub ask_usd: Option<f64>,
    /// Decimal implied volatility (e.g. `0.55` = 55%).
    pub mark_iv: f64,
    pub open_interest: f64,
}

impl OptionQuote {
    #[inline]
    pub fn mid_usd(&self) -> Option<f64> {
        match (self.bid_usd, self.ask_usd) {
            (Some(b), Some(a)) if b > 0.0 && a >= b => Some(0.5 * (b + a)),
            _ => None,
        }
    }
}

/// Howard Hinnant civil-from-days inverse: days since Unix epoch `1970-01-01`.
#[inline]
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn parse_month(mon: &str) -> Option<u32> {
    match mon {
        "JAN" => Some(1),
        "FEB" => Some(2),
        "MAR" => Some(3),
        "APR" => Some(4),
        "MAY" => Some(5),
        "JUN" => Some(6),
        "JUL" => Some(7),
        "AUG" => Some(8),
        "SEP" => Some(9),
        "OCT" => Some(10),
        "NOV" => Some(11),
        "DEC" => Some(12),
        _ => None,
    }
}

/// Parses a Deribit option name like `BTC-27MAR26-100000-C`.
/// Returns `(expiry_label, year, month, day, strike, kind)`.
pub fn parse_deribit_instrument(name: &str) -> Option<(String, i32, u32, u32, f64, OptionKind)> {
    let mut parts = name.split('-');
    let _ccy = parts.next()?;
    let exp = parts.next()?;
    let strike_s = parts.next()?;
    let kind_s = parts.next()?;
    if parts.next().is_some() || exp.len() < 6 {
        return None;
    }
    let mon_start = exp.len() - 5;
    let day: u32 = exp[..mon_start].parse().ok()?;
    let month = parse_month(&exp[mon_start..mon_start + 3])?;
    let yy: i32 = exp[mon_start + 3..].parse().ok()?;
    let year = 2000 + yy;
    let strike: f64 = strike_s.parse().ok()?;
    let kind = match kind_s {
        "C" => OptionKind::Call,
        "P" => OptionKind::Put,
        _ => return None,
    };
    Some((exp.to_owned(), year, month, day, strike, kind))
}

#[derive(Deserialize)]
struct DeribitResponse {
    result: Vec<DeribitBookSummary>,
}

#[derive(Deserialize)]
struct DeribitBookSummary {
    instrument_name: String,
    #[serde(default)]
    bid_price: Option<f64>,
    #[serde(default)]
    ask_price: Option<f64>,
    #[serde(default)]
    underlying_price: Option<f64>,
    #[serde(default)]
    mark_iv: Option<f64>,
    #[serde(default)]
    open_interest: Option<f64>,
}

/// Parses Deribit `public/get_book_summary_by_currency?currency=BTC&kind=option` JSON.
/// Converts BTC-denominated option quotes into USD via `price_btc * underlying_price`.
pub fn parse_deribit_book_summary(
    raw: &str,
    now_unix_s: u64,
) -> Result<Vec<OptionQuote>, VolError> {
    let resp: DeribitResponse =
        serde_json::from_str(raw).map_err(|e| VolError::JsonParse(e.to_string()))?;
    let mut quotes = Vec::with_capacity(resp.result.len());
    for item in resp.result {
        let Some((label, year, month, day, strike, kind)) =
            parse_deribit_instrument(&item.instrument_name)
        else {
            continue;
        };
        let Some(fwd) = item.underlying_price else {
            continue;
        };
        if fwd <= 0.0 {
            continue;
        }
        // Deribit options settle at 08:00 UTC on expiry date.
        let exp_unix_s = days_from_civil(year, month, day) * 86_400 + 8 * 3_600;
        let dt_s = (exp_unix_s - now_unix_s as i64) as f64;
        let t_years = dt_s / SECS_PER_YEAR;
        if t_years <= 1e-4 {
            continue;
        }
        let mark_iv = (item.mark_iv.unwrap_or(0.0) / 100.0).max(0.0);
        let bid_usd = item.bid_price.filter(|&p| p > 0.0).map(|p| p * fwd);
        let ask_usd = item.ask_price.filter(|&p| p > 0.0).map(|p| p * fwd);
        quotes.push(OptionQuote {
            instrument: item.instrument_name,
            expiry_label: label,
            t_years,
            strike,
            kind,
            forward: fwd,
            bid_usd,
            ask_usd,
            mark_iv,
            open_interest: item.open_interest.unwrap_or(0.0).max(0.0),
        });
    }
    if quotes.is_empty() {
        return Err(VolError::EmptyChain);
    }
    Ok(quotes)
}

/// Deterministic offline BTC options chain (6 expiries × 13 strikes) priced from a clean,
/// realistic skewed SVI surface with call/put OI walls for zero-network playground demos.
pub fn sample_btc_chain(spot: f64) -> Vec<OptionQuote> {
    let expiries: [(&str, f64, f64, f64, f64, f64, f64); 6] = [
        ("7D", 7.0 / 365.0, 0.0040, 0.022, -0.30, -0.02, 0.14),
        ("14D", 14.0 / 365.0, 0.0082, 0.036, -0.28, -0.02, 0.16),
        ("30D", 30.0 / 365.0, 0.0185, 0.062, -0.25, -0.01, 0.19),
        ("60D", 60.0 / 365.0, 0.0390, 0.105, -0.22, -0.01, 0.22),
        ("90D", 90.0 / 365.0, 0.0610, 0.145, -0.20, 0.00, 0.25),
        ("180D", 180.0 / 365.0, 0.1320, 0.240, -0.18, 0.01, 0.30),
    ];

    let mut out = Vec::with_capacity(expiries.len() * 13 * 2);
    for (label, t, a, b, rho, m, sigma) in expiries {
        // Gentle positive carry (~4% annualized).
        let fwd = spot * (1.0 + 0.04 * t);
        for step in -6..=6i32 {
            let moneyness = 1.0 + (step as f64) * 0.05;
            let strike = ((spot * moneyness) / 1_000.0).round() * 1_000.0;
            let k = (strike / fwd).ln();
            let w = (a + b * (rho * (k - m) + ((k - m) * (k - m) + sigma * sigma).sqrt()))
                .max(1e-4);
            let iv = (w / t).sqrt();
            let dist = (step.abs() as f64) * 0.18;
            let base_oi = (1200.0 * (-dist).exp()).max(80.0);
            // Put wall below spot (-10%), call wall above spot (+10%).
            let call_oi = if step == 2 { base_oi * 2.8 } else if step > 0 { base_oi * 1.4 } else { base_oi * 0.5 };
            let put_oi = if step == -2 { base_oi * 2.9 } else if step < 0 { base_oi * 1.5 } else { base_oi * 0.45 };

            for (kind, oi) in [(OptionKind::Call, call_oi), (OptionKind::Put, put_oi)] {
                let mid = price_b76(kind, fwd, strike, t, iv, 1.0);
                let spread = (mid * 0.015).max(5.0);
                let tag = if kind == OptionKind::Call { "C" } else { "P" };
                out.push(OptionQuote {
                    instrument: format!("BTC-{label}-{strike:.0}-{tag}"),
                    expiry_label: label.to_owned(),
                    t_years: t,
                    strike,
                    kind,
                    forward: fwd,
                    bid_usd: Some((mid - spread).max(1.0)),
                    ask_usd: Some(mid + spread),
                    mark_iv: iv,
                    open_interest: oi,
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_instrument_and_deribit_json() {
        let (lbl, y, m, d, k, kind) = parse_deribit_instrument("BTC-27MAR26-100000-C").unwrap();
        assert_eq!(lbl, "27MAR26");
        assert_eq!((y, m, d), (2026, 3, 27));
        assert_eq!(k, 100_000.0);
        assert_eq!(kind, OptionKind::Call);

        let now_s = (days_from_civil(2026, 3, 1) * 86_400) as u64;
        let json = r#"{"result":[
            {"instrument_name":"BTC-27MAR26-100000-C","bid_price":0.04,"ask_price":0.042,"underlying_price":95000.0,"mark_iv":58.5,"open_interest":1234.5},
            {"instrument_name":"BTC-27MAR26-90000-P","bid_price":0.03,"ask_price":0.032,"underlying_price":95000.0,"mark_iv":62.0,"open_interest":2100.0}
        ]}"#;
        let quotes = parse_deribit_book_summary(json, now_s).unwrap();
        assert_eq!(quotes.len(), 2);
        assert!((quotes[0].bid_usd.unwrap() - 3_800.0).abs() < 1e-6);
        assert!((quotes[0].mark_iv - 0.585).abs() < 1e-9);
        assert_eq!(quotes[1].kind, OptionKind::Put);
    }

    #[test]
    fn mock_chain_has_expected_dimensions() {
        let chain = sample_btc_chain(95_000.0);
        assert_eq!(chain.len(), 6 * 13 * 2);
        assert!(chain.iter().all(|q| q.mark_iv > 0.1 && q.mark_iv < 2.0));
    }
}
