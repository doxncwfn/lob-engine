use lob_core::{Price, Qty};
use thiserror::Error;

const MS_TO_NS: u64 = 1_000_000;

/// Zero-allocation error type for the Binance USD-M byte-slice scanner.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Error)]
pub enum FastScanError {
    #[error("malformed JSON byte slice")]
    MalformedJson,

    #[error("invalid integer field")]
    InvalidInteger,

    #[error("invalid fixed-point decimal field")]
    InvalidDecimal,

    #[error("decimal precision loss at scale {decimals}")]
    PrecisionLoss { decimals: u8 },

    #[error("missing required field")]
    MissingField,

    #[error("caller level buffer too small (capacity={capacity})")]
    BufferTooSmall { capacity: usize },
}

/// Zero-allocation parsed result for Binance USD-M `@depth@100ms` and `@aggTrade` frames.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum FastBinanceFrame {
    DepthUpdate {
        ts_exchange_ns: u64,
        ts_recv_ns: u64,
        first_u: u64,
        final_u: u64,
        prev_u: u64,
        bid_len: usize,
        ask_len: usize,
    },
    AggTrade {
        ts_exchange_ns: u64,
        ts_recv_ns: u64,
        trade_id: u64,
        price: Price,
        qty: Qty,
        is_buyer_maker: bool,
    },
    Ignored,
}

/// Zero-allocation fixed-point decimal parser operating directly on ASCII `&[u8]`.
#[inline]
pub fn parse_scaled_bytes(bytes: &[u8], decimals: u8) -> Result<i64, FastScanError> {
    if bytes.is_empty() || bytes[0] == b'-' {
        return Err(FastScanError::InvalidDecimal);
    }
    let bytes = if bytes[0] == b'+' {
        if bytes.len() == 1 {
            return Err(FastScanError::InvalidDecimal);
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
                        .ok_or(FastScanError::InvalidDecimal)?;
                } else if frac_digits < decimals {
                    frac_part = frac_part
                        .checked_mul(10)
                        .and_then(|v| v.checked_add(d))
                        .ok_or(FastScanError::InvalidDecimal)?;
                    frac_digits += 1;
                } else if d != 0 {
                    return Err(FastScanError::PrecisionLoss { decimals });
                }
            }
            b'.' if !seen_dot => seen_dot = true,
            _ => return Err(FastScanError::InvalidDecimal),
        }
    }
    if !seen_digit {
        return Err(FastScanError::InvalidDecimal);
    }
    let rem_scale = u32::from(decimals - frac_digits);
    let frac_scale = 10i64
        .checked_pow(rem_scale)
        .ok_or(FastScanError::InvalidDecimal)?;
    let total_scale = 10i64
        .checked_pow(u32::from(decimals))
        .ok_or(FastScanError::InvalidDecimal)?;
    int_part
        .checked_mul(total_scale)
        .and_then(|si| frac_part.checked_mul(frac_scale).and_then(|sf| si.checked_add(sf)))
        .ok_or(FastScanError::InvalidDecimal)
}

struct Scanner<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Scanner<'a> {
    #[inline]
    fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }

    #[inline]
    fn skip_ws(&mut self) {
        while self.pos < self.b.len() && self.b[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    #[inline]
    fn expect_byte(&mut self, expected: u8) -> Result<(), FastScanError> {
        self.skip_ws();
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(FastScanError::MalformedJson)
        }
    }

    #[inline]
    fn read_str_bytes(&mut self) -> Result<&'a [u8], FastScanError> {
        self.expect_byte(b'"')?;
        let start = self.pos;
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            if c == b'"' {
                let slice = &self.b[start..self.pos];
                self.pos += 1;
                return Ok(slice);
            }
            if c == b'\\' {
                self.pos += 2;
                continue;
            }
            self.pos += 1;
        }
        Err(FastScanError::MalformedJson)
    }

    #[inline]
    fn read_u64(&mut self) -> Result<u64, FastScanError> {
        self.skip_ws();
        let start = self.pos;
        let mut val: u64 = 0;
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            if c.is_ascii_digit() {
                val = val
                    .checked_mul(10)
                    .and_then(|v| v.checked_add(u64::from(c - b'0')))
                    .ok_or(FastScanError::InvalidInteger)?;
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(FastScanError::InvalidInteger);
        }
        Ok(val)
    }

    #[inline]
    fn read_bool(&mut self) -> Result<bool, FastScanError> {
        self.skip_ws();
        if self.b[self.pos..].starts_with(b"true") {
            self.pos += 4;
            Ok(true)
        } else if self.b[self.pos..].starts_with(b"false") {
            self.pos += 5;
            Ok(false)
        } else {
            Err(FastScanError::MalformedJson)
        }
    }

    #[inline]
    fn skip_value(&mut self) -> Result<(), FastScanError> {
        self.skip_ws();
        let Some(c) = self.peek() else {
            return Err(FastScanError::MalformedJson);
        };
        match c {
            b'"' => {
                let _ = self.read_str_bytes()?;
                Ok(())
            }
            b'{' | b'[' => {
                let mut depth = 0usize;
                while self.pos < self.b.len() {
                    let ch = self.b[self.pos];
                    match ch {
                        b'"' => {
                            let _ = self.read_str_bytes()?;
                            continue;
                        }
                        b'{' | b'[' => {
                            depth += 1;
                            self.pos += 1;
                        }
                        b'}' | b']' => {
                            depth -= 1;
                            self.pos += 1;
                            if depth == 0 {
                                return Ok(());
                            }
                        }
                        _ => self.pos += 1,
                    }
                }
                Err(FastScanError::MalformedJson)
            }
            _ => {
                while self.pos < self.b.len() {
                    let ch = self.b[self.pos];
                    if matches!(ch, b',' | b'}' | b']') || ch.is_ascii_whitespace() {
                        break;
                    }
                    self.pos += 1;
                }
                Ok(())
            }
        }
    }

    #[inline]
    fn read_levels(
        &mut self,
        pdec: u8,
        qdec: u8,
        out: &mut [(Price, Qty)],
    ) -> Result<usize, FastScanError> {
        self.expect_byte(b'[')?;
        let mut count = 0usize;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(0);
        }
        loop {
            self.expect_byte(b'[')?;
            let p_bytes = self.read_str_bytes()?;
            self.expect_byte(b',')?;
            let q_bytes = self.read_str_bytes()?;
            self.expect_byte(b']')?;

            if count >= out.len() {
                return Err(FastScanError::BufferTooSmall {
                    capacity: out.len(),
                });
            }
            let price = Price(parse_scaled_bytes(p_bytes, pdec)?);
            let qty = Qty(parse_scaled_bytes(q_bytes, qdec)?);
            out[count] = (price, qty);
            count += 1;

            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(count);
                }
                _ => return Err(FastScanError::MalformedJson),
            }
        }
    }

    fn scan_event_object(
        &mut self,
        pdec: u8,
        qdec: u8,
        ts_recv_ns: u64,
        bids_out: &mut [(Price, Qty)],
        asks_out: &mut [(Price, Qty)],
    ) -> Result<FastBinanceFrame, FastScanError> {
        self.expect_byte(b'{')?;
        let mut ev_kind: u8 = 0; // 1 = depthUpdate, 2 = aggTrade, 3 = other
        let mut event_time_ms: Option<u64> = None;
        let mut trade_time_ms: Option<u64> = None;
        let mut first_u: Option<u64> = None;
        let mut final_u: Option<u64> = None;
        let mut prev_u: Option<u64> = None;
        let mut trade_id: Option<u64> = None;
        let mut trade_price: Option<Price> = None;
        let mut trade_qty: Option<Qty> = None;
        let mut is_buyer_maker: Option<bool> = None;
        let mut bid_len: usize = 0;
        let mut ask_len: usize = 0;

        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(FastBinanceFrame::Ignored);
        }

        loop {
            let key = self.read_str_bytes()?;
            self.expect_byte(b':')?;
            match key {
                b"data" => {
                    // Combined-stream wrapper `{"stream":"...","data":{...}}` — recurse into `data`.
                    let inner =
                        self.scan_event_object(pdec, qdec, ts_recv_ns, bids_out, asks_out)?;
                    return Ok(inner);
                }
                b"e" => {
                    let val = self.read_str_bytes()?;
                    ev_kind = match val {
                        b"depthUpdate" => 1,
                        b"aggTrade" => 2,
                        _ => 3,
                    };
                }
                b"E" => event_time_ms = Some(self.read_u64()?),
                b"T" => trade_time_ms = Some(self.read_u64()?),
                b"U" => first_u = Some(self.read_u64()?),
                b"u" => final_u = Some(self.read_u64()?),
                b"pu" => prev_u = Some(self.read_u64()?),
                b"b" => bid_len = self.read_levels(pdec, qdec, bids_out)?,
                b"a" => {
                    // In `depthUpdate`, `"a"` is asks array `[...]`; in `aggTrade`, `"a"` is u64 agg_trade_id.
                    self.skip_ws();
                    if self.peek() == Some(b'[') {
                        ask_len = self.read_levels(pdec, qdec, asks_out)?;
                    } else {
                        trade_id = Some(self.read_u64()?);
                    }
                }
                b"p" => {
                    let s = self.read_str_bytes()?;
                    trade_price = Some(Price(parse_scaled_bytes(s, pdec)?));
                }
                b"q" => {
                    let s = self.read_str_bytes()?;
                    trade_qty = Some(Qty(parse_scaled_bytes(s, qdec)?));
                }
                b"m" => is_buyer_maker = Some(self.read_bool()?),
                _ => self.skip_value()?,
            }

            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(FastScanError::MalformedJson),
            }
        }

        match ev_kind {
            1 => Ok(FastBinanceFrame::DepthUpdate {
                ts_exchange_ns: event_time_ms
                    .ok_or(FastScanError::MissingField)?
                    .saturating_mul(MS_TO_NS),
                ts_recv_ns,
                first_u: first_u.ok_or(FastScanError::MissingField)?,
                final_u: final_u.ok_or(FastScanError::MissingField)?,
                prev_u: prev_u.ok_or(FastScanError::MissingField)?,
                bid_len,
                ask_len,
            }),
            2 => Ok(FastBinanceFrame::AggTrade {
                ts_exchange_ns: trade_time_ms
                    .ok_or(FastScanError::MissingField)?
                    .saturating_mul(MS_TO_NS),
                ts_recv_ns,
                trade_id: trade_id.ok_or(FastScanError::MissingField)?,
                price: trade_price.ok_or(FastScanError::MissingField)?,
                qty: trade_qty.ok_or(FastScanError::MissingField)?,
                is_buyer_maker: is_buyer_maker.ok_or(FastScanError::MissingField)?,
            }),
            _ => Ok(FastBinanceFrame::Ignored),
        }
    }
}

/// Zero-allocation byte-slice scanner for Binance USD-M `@depth@100ms` and `@aggTrade`
/// frames (supports both combined-stream and raw event objects).
///
/// Writes parsed bid/ask levels into caller-supplied slices with zero heap allocations.
#[inline]
pub fn scan_binance_frame(
    raw: &[u8],
    price_decimals: u8,
    qty_decimals: u8,
    ts_recv_ns: u64,
    bids_out: &mut [(Price, Qty)],
    asks_out: &mut [(Price, Qty)],
) -> Result<FastBinanceFrame, FastScanError> {
    let mut sc = Scanner::new(raw);
    sc.scan_event_object(price_decimals, qty_decimals, ts_recv_ns, bids_out, asks_out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_depth_and_live_agg_trade_zero_alloc() {
        let mut bids = [(Price(0), Qty::ZERO); 16];
        let mut asks = [(Price(0), Qty::ZERO); 16];

        let depth = br#"{"stream":"btcusdt@depth@100ms","data":{"e":"depthUpdate","E":1700000000100,"T":1700000000099,"s":"BTCUSDT","U":100,"u":105,"pu":99,"b":[["95000.10","1.500"],["95000.00","2.000"]],"a":[["95000.20","0.000"]]}}"#;
        let frame = scan_binance_frame(depth, 2, 3, 1234, &mut bids, &mut asks).unwrap();
        assert_eq!(
            frame,
            FastBinanceFrame::DepthUpdate {
                ts_exchange_ns: 1_700_000_000_100 * MS_TO_NS,
                ts_recv_ns: 1234,
                first_u: 100,
                final_u: 105,
                prev_u: 99,
                bid_len: 2,
                ask_len: 1,
            }
        );
        assert_eq!(
            &bids[..2],
            &[
                (Price(9_500_010), Qty(1_500)),
                (Price(9_500_000), Qty(2_000))
            ]
        );
        assert_eq!(&asks[..1], &[(Price(9_500_020), Qty(0))]);

        let trade = br#"{"stream":"btcusdt@aggTrade","data":{"e":"aggTrade","E":1798464103996,"a":3657319745,"s":"BTCUSDT","p":"48577.60","q":"0.028","nq":"0.028","f":8598257084,"l":8598257084,"T":1798464103976,"m":true,"st":1}}"#;
        let tframe = scan_binance_frame(trade, 2, 3, 9999, &mut bids, &mut asks).unwrap();
        assert_eq!(
            tframe,
            FastBinanceFrame::AggTrade {
                ts_exchange_ns: 1_798_464_103_976 * MS_TO_NS,
                ts_recv_ns: 9999,
                trade_id: 3_657_319_745,
                price: Price(4_857_760),
                qty: Qty(28),
                is_buyer_maker: true,
            }
        );
    }
}
