use crate::error::FeedError;
use lob_core::{Price, Qty, SymbolId};

/// Static fixed-point scaling specification for a single traded instrument.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstrumentSpec {
    pub symbol_id: SymbolId,
    pub symbol: String,
    pub price_decimals: u8,
    pub qty_decimals: u8,
}

impl InstrumentSpec {
    pub fn new(
        symbol_id: SymbolId,
        symbol: impl Into<String>,
        price_decimals: u8,
        qty_decimals: u8,
    ) -> Self {
        Self {
            symbol_id,
            symbol: symbol.into(),
            price_decimals,
            qty_decimals,
        }
    }

    #[inline]
    pub fn parse_price(&self, s: &str) -> Result<Price, FeedError> {
        parse_scaled_i64(s, self.price_decimals).map(Price)
    }

    #[inline]
    pub fn parse_qty(&self, s: &str) -> Result<Qty, FeedError> {
        parse_scaled_i64(s, self.qty_decimals).map(Qty)
    }
}

/// Parses a non-negative base-10 decimal string into an exact scaled `i64` without
/// touching floating-point arithmetic.
///
/// Trailing `'0'` digits beyond `decimals` are accepted; any non-zero digit beyond
/// `decimals` returns `FeedError::PrecisionLoss`.
pub fn parse_scaled_i64(s: &str, decimals: u8) -> Result<i64, FeedError> {
    if s.is_empty() {
        return Err(FeedError::InvalidDecimal(s.to_owned()));
    }
    let bytes = s.as_bytes();
    if bytes[0] == b'-' {
        return Err(FeedError::InvalidDecimal(s.to_owned()));
    }
    let bytes = if bytes[0] == b'+' {
        if bytes.len() == 1 {
            return Err(FeedError::InvalidDecimal(s.to_owned()));
        }
        &bytes[1..]
    } else {
        bytes
    };

    let mut int_part: i64 = 0;
    let mut frac_part: i64 = 0;
    let mut frac_digits: u8 = 0;
    let mut seen_dot = false;
    let mut seen_digit = false;

    for &b in bytes {
        match b {
            b'0'..=b'9' => {
                seen_digit = true;
                let d = i64::from(b - b'0');
                if !seen_dot {
                    int_part = int_part
                        .checked_mul(10)
                        .and_then(|v| v.checked_add(d))
                        .ok_or_else(|| FeedError::InvalidDecimal(s.to_owned()))?;
                } else if frac_digits < decimals {
                    frac_part = frac_part
                        .checked_mul(10)
                        .and_then(|v| v.checked_add(d))
                        .ok_or_else(|| FeedError::InvalidDecimal(s.to_owned()))?;
                    frac_digits += 1;
                } else if d != 0 {
                    return Err(FeedError::PrecisionLoss {
                        value: s.to_owned(),
                        decimals,
                    });
                }
            }
            b'.' if !seen_dot => {
                seen_dot = true;
            }
            _ => {
                return Err(FeedError::InvalidDecimal(s.to_owned()));
            }
        }
    }

    if !seen_digit {
        return Err(FeedError::InvalidDecimal(s.to_owned()));
    }

    let rem_scale = u32::from(decimals - frac_digits);
    let frac_scale = 10i64
        .checked_pow(rem_scale)
        .ok_or_else(|| FeedError::InvalidDecimal(s.to_owned()))?;
    let total_scale = 10i64
        .checked_pow(u32::from(decimals))
        .ok_or_else(|| FeedError::InvalidDecimal(s.to_owned()))?;

    let scaled_int = int_part
        .checked_mul(total_scale)
        .ok_or_else(|| FeedError::InvalidDecimal(s.to_owned()))?;
    let scaled_frac = frac_part
        .checked_mul(frac_scale)
        .ok_or_else(|| FeedError::InvalidDecimal(s.to_owned()))?;
    scaled_int
        .checked_add(scaled_frac)
        .ok_or_else(|| FeedError::InvalidDecimal(s.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exact_fixed_point_values() {
        assert_eq!(parse_scaled_i64("0", 2).unwrap(), 0);
        assert_eq!(parse_scaled_i64("0.000", 3).unwrap(), 0);
        assert_eq!(parse_scaled_i64("95432.10", 2).unwrap(), 9_543_210);
        assert_eq!(parse_scaled_i64("95432.100000", 2).unwrap(), 9_543_210);
        assert_eq!(parse_scaled_i64("95432", 2).unwrap(), 9_543_200);
        assert_eq!(parse_scaled_i64("0.001", 3).unwrap(), 1);
        assert_eq!(parse_scaled_i64("42", 0).unwrap(), 42);
        assert_eq!(parse_scaled_i64("42.00", 0).unwrap(), 42);
        assert_eq!(parse_scaled_i64("+12.34", 2).unwrap(), 1_234);
        assert_eq!(parse_scaled_i64(".5", 2).unwrap(), 50);
    }

    #[test]
    fn rejects_invalid_negative_overflow_and_precision_loss() {
        assert!(matches!(
            parse_scaled_i64("1.234", 2),
            Err(FeedError::PrecisionLoss { .. })
        ));
        assert!(parse_scaled_i64("-1.0", 2).is_err());
        assert!(parse_scaled_i64("", 2).is_err());
        assert!(parse_scaled_i64(".", 2).is_err());
        assert!(parse_scaled_i64("+", 2).is_err());
        assert!(parse_scaled_i64("1.2.3", 2).is_err());
        assert!(parse_scaled_i64("1e5", 2).is_err());
        assert!(parse_scaled_i64("9999999999999999999", 2).is_err());
    }
}
