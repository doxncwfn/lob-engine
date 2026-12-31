use crate::decimal::InstrumentSpec;
use crate::error::FeedError;
use lob_core::{
    EventKind, FLAG_BUYER_MAKER, FLAG_LAST_IN_BATCH, NormalizedEvent, Price, Qty, Side, SymbolId,
    Venue,
};
use serde::Deserialize;

/// Alpaca Market Data v2 WebSocket feed tier.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub enum AlpacaFeed {
    #[default]
    Iex,
    Sip,
    Test,
}

impl AlpacaFeed {
    pub const fn ws_url(self) -> &'static str {
        match self {
            Self::Iex => "wss://stream.data.alpaca.markets/v2/iex",
            Self::Sip => "wss://stream.data.alpaca.markets/v2/sip",
            Self::Test => "wss://stream.data.alpaca.markets/v2/test",
        }
    }

    pub fn parse(spec: &str) -> Result<Self, FeedError> {
        match spec.to_ascii_lowercase().as_str() {
            "iex" => Ok(Self::Iex),
            "sip" => Ok(Self::Sip),
            "test" => Ok(Self::Test),
            other => Err(FeedError::Protocol(format!(
                "unknown Alpaca feed '{other}' (expected iex|sip|test)"
            ))),
        }
    }
}

/// Parsed L1 NBBO / IEX top-of-book quote from Alpaca (`T: "q"`).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct AlpacaQuote {
    pub ts_exchange_ns: u64,
    pub ts_recv_ns: u64,
    pub bid_px: Price,
    pub bid_qty: Qty,
    pub ask_px: Price,
    pub ask_qty: Qty,
}

/// Parsed trade print from Alpaca (`T: "t"`).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct AlpacaTrade {
    pub ts_exchange_ns: u64,
    pub ts_recv_ns: u64,
    pub trade_id: u64,
    pub price: Price,
    pub qty: Qty,
}

/// Parsed message from an Alpaca v2 WebSocket JSON array frame.
#[derive(Clone, Eq, PartialEq, Debug)]
pub enum AlpacaWsMessage {
    Connected,
    Authenticated,
    Subscribed,
    Error { code: i64, msg: String },
    Quote(AlpacaQuote),
    Trade(AlpacaTrade),
    Ignored,
}

#[inline]
fn parse_ascii_u64(bytes: &[u8]) -> Result<u64, FeedError> {
    if bytes.is_empty() {
        return Err(FeedError::Protocol("empty integer field in RFC-3339 timestamp".to_owned()));
    }
    let mut val = 0u64;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return Err(FeedError::Protocol("non-digit in RFC-3339 timestamp".to_owned()));
        }
        val = val
            .checked_mul(10)
            .and_then(|v| v.checked_add(u64::from(b - b'0')))
            .ok_or_else(|| FeedError::Protocol("RFC-3339 timestamp overflow".to_owned()))?;
    }
    Ok(val)
}

#[inline]
fn is_leap_year(year: i64) -> bool {
    (year.rem_euclid(4) == 0 && year.rem_euclid(100) != 0) || year.rem_euclid(400) == 0
}

#[inline]
fn days_in_month(year: i64, month: u64) -> u64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant `days_from_civil` converting proleptic Gregorian `(y, m, d)` to days since `1970-01-01`.
#[inline]
fn days_from_civil(year: i64, month: u64, day: u64) -> i64 {
    let m = month as i64;
    let d = day as i64;
    let y = if m <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m_adj = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * m_adj + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Pure-integer RFC-3339 timestamp parser returning Unix epoch nanoseconds.
/// Handles `0..=9` fractional digits, `Z`/`z`, and `±HH:MM` timezone offsets.
pub fn parse_rfc3339_ns(s: &str) -> Result<u64, FeedError> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't') || b[13] != b':' || b[16] != b':' {
        return Err(FeedError::Protocol(format!("invalid RFC-3339 timestamp: {s}")));
    }
    let year = parse_ascii_u64(&b[0..4])? as i64;
    let month = parse_ascii_u64(&b[5..7])?;
    let day = parse_ascii_u64(&b[8..10])?;
    let hour = parse_ascii_u64(&b[11..13])?;
    let minute = parse_ascii_u64(&b[14..16])?;
    let second = parse_ascii_u64(&b[17..19])?;

    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return Err(FeedError::Protocol(format!("invalid RFC-3339 date: {s}")));
    }
    if hour > 23 || minute > 59 || second > 60 {
        return Err(FeedError::Protocol(format!("invalid RFC-3339 time: {s}")));
    }
    let sec_clamped = second.min(59);

    let mut idx = 19;
    let mut nanos = 0u64;
    if idx < b.len() && b[idx] == b'.' {
        idx += 1;
        let frac_start = idx;
        while idx < b.len() && b[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == frac_start {
            return Err(FeedError::Protocol(format!("empty fractional seconds in RFC-3339: {s}")));
        }
        let frac = &b[frac_start..idx];
        let mut mul = 100_000_000u64;
        for &d in frac.iter().take(9) {
            nanos += u64::from(d - b'0') * mul;
            mul /= 10;
        }
    }

    let offset_secs: i64 = if idx < b.len() && (b[idx] == b'Z' || b[idx] == b'z') {
        idx += 1;
        0
    } else if idx + 6 <= b.len() && (b[idx] == b'+' || b[idx] == b'-') && b[idx + 3] == b':' {
        let sign = if b[idx] == b'+' { 1i64 } else { -1i64 };
        let oh = parse_ascii_u64(&b[idx + 1..idx + 3])?;
        let om = parse_ascii_u64(&b[idx + 4..idx + 6])?;
        if oh > 23 || om > 59 {
            return Err(FeedError::Protocol(format!("invalid RFC-3339 timezone offset: {s}")));
        }
        idx += 6;
        sign * ((oh as i64) * 3_600 + (om as i64) * 60)
    } else {
        return Err(FeedError::Protocol(format!("missing/invalid RFC-3339 timezone: {s}")));
    };

    if idx != b.len() {
        return Err(FeedError::Protocol(format!("trailing bytes in RFC-3339 timestamp: {s}")));
    }

    let days = days_from_civil(year, month, day);
    let local_secs = days
        .checked_mul(86_400)
        .and_then(|v| v.checked_add((hour * 3_600 + minute * 60 + sec_clamped) as i64))
        .ok_or_else(|| FeedError::Protocol("RFC-3339 seconds overflow".to_owned()))?;
    let utc_secs = local_secs
        .checked_sub(offset_secs)
        .ok_or_else(|| FeedError::Protocol("RFC-3339 offset overflow".to_owned()))?;
    if utc_secs < 0 {
        return Err(FeedError::Protocol(format!("RFC-3339 timestamp precedes Unix epoch: {s}")));
    }
    let total_ns = (utc_secs as u64)
        .checked_mul(1_000_000_000)
        .and_then(|v| v.checked_add(nanos))
        .ok_or_else(|| FeedError::Protocol("RFC-3339 nanoseconds overflow".to_owned()))?;
    Ok(total_ns)
}

#[derive(Deserialize)]
struct RawAlpacaMsg {
    #[serde(rename = "T")]
    kind: String,
    #[serde(default)]
    msg: Option<String>,
    #[serde(default)]
    code: Option<i64>,
    #[serde(default, rename = "S")]
    symbol: Option<String>,
    #[serde(default)]
    t: Option<String>,
    #[serde(default)]
    bp: Option<f64>,
    #[serde(default)]
    bs: Option<u64>,
    #[serde(default)]
    ap: Option<f64>,
    #[serde(default, rename = "as")]
    ask_size: Option<u64>,
    #[serde(default)]
    p: Option<f64>,
    #[serde(default)]
    s: Option<u64>,
    #[serde(default)]
    i: Option<u64>,
}

/// Alpaca Market Data v2 US equities adapter (`trades` + L1 `quotes`).
/// Compatible with both `sonic-rs` (`native-io`) and `serde_json` (`wasm-parse`).
pub struct AlpacaAdapter {
    spec: InstrumentSpec,
    feed: AlpacaFeed,
    price_scale: f64,
    qty_scale: i64,
}

impl AlpacaAdapter {
    pub fn new(spec: InstrumentSpec, feed: AlpacaFeed) -> Result<Self, FeedError> {
        let price_scale = 10f64.powi(i32::from(spec.price_decimals));
        let qty_scale = 10i64
            .checked_pow(u32::from(spec.qty_decimals))
            .ok_or_else(|| FeedError::Protocol("qty_decimals overflow".to_owned()))?;
        Ok(Self {
            spec,
            feed,
            price_scale,
            qty_scale,
        })
    }

    #[inline]
    pub fn spec(&self) -> &InstrumentSpec {
        &self.spec
    }

    #[inline]
    pub fn feed(&self) -> AlpacaFeed {
        self.feed
    }

    #[inline]
    pub fn ws_url(&self) -> &'static str {
        self.feed.ws_url()
    }

    fn escape_json_str(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for ch in s.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    use std::fmt::Write as _;
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
                c => out.push(c),
            }
        }
        out
    }

    /// Formats the Alpaca WS authentication payload (caller supplies runtime env secrets).
    pub fn auth_message(&self, api_key: &str, api_secret: &str) -> String {
        let k = Self::escape_json_str(api_key);
        let s = Self::escape_json_str(api_secret);
        format!(r#"{{"action":"auth","key":"{k}","secret":"{s}"}}"#)
    }

    /// Formats the Alpaca WS subscribe payload for L1 quotes and trades.
    pub fn subscribe_message(&self) -> String {
        let sym = Self::escape_json_str(&self.spec.symbol.to_ascii_uppercase());
        format!(r#"{{"action":"subscribe","trades":["{sym}"],"quotes":["{sym}"]}}"#)
    }

    #[inline]
    fn scale_price(&self, px: f64) -> Result<Price, FeedError> {
        if !px.is_finite() || px < 0.0 {
            return Err(FeedError::Protocol(format!("invalid Alpaca price: {px}")));
        }
        let scaled = (px * self.price_scale).round();
        if !scaled.is_finite() || scaled > (i64::MAX / 2) as f64 {
            return Err(FeedError::Protocol(format!("Alpaca price overflow: {px}")));
        }
        Ok(Price(scaled as i64))
    }

    #[inline]
    fn scale_qty(&self, units: u64, multiplier: i64) -> Result<Qty, FeedError> {
        let q = i64::try_from(units)
            .ok()
            .and_then(|v| v.checked_mul(multiplier))
            .and_then(|v| v.checked_mul(self.qty_scale))
            .ok_or_else(|| FeedError::Protocol(format!("Alpaca qty overflow: {units}")))?;
        Ok(Qty(q))
    }

    /// Parses one Alpaca v2 WebSocket JSON array frame into typed messages.
    pub fn parse_ws_frame(
        &self,
        raw: &str,
        ts_recv_ns: u64,
    ) -> Result<Vec<AlpacaWsMessage>, FeedError> {
        let items: Vec<RawAlpacaMsg> =
            crate::json::from_str(raw).map_err(FeedError::JsonParse)?;
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            match item.kind.as_str() {
                "success" => match item.msg.as_deref() {
                    Some("connected") => out.push(AlpacaWsMessage::Connected),
                    Some("authenticated") => out.push(AlpacaWsMessage::Authenticated),
                    _ => out.push(AlpacaWsMessage::Ignored),
                },
                "subscription" => out.push(AlpacaWsMessage::Subscribed),
                "error" => out.push(AlpacaWsMessage::Error {
                    code: item.code.unwrap_or(-1),
                    msg: item.msg.unwrap_or_else(|| "unknown error".to_owned()),
                }),
                "q" => {
                    if let Some(ref sym) = item.symbol
                        && !sym.eq_ignore_ascii_case(&self.spec.symbol)
                    {
                        continue;
                    }
                    let (Some(bp), Some(bs), Some(ap), Some(ask_sz)) =
                        (item.bp, item.bs, item.ap, item.ask_size)
                    else {
                        return Err(FeedError::Protocol("incomplete Alpaca quote message".to_owned()));
                    };
                    let ts_exchange_ns = match item.t.as_deref() {
                        Some(ts) => parse_rfc3339_ns(ts)?,
                        None => ts_recv_ns,
                    };
                    // Alpaca equity quote sizes `bs`/`as` are in round lots (100 shares).
                    out.push(AlpacaWsMessage::Quote(AlpacaQuote {
                        ts_exchange_ns,
                        ts_recv_ns,
                        bid_px: self.scale_price(bp)?,
                        bid_qty: self.scale_qty(bs, 100)?,
                        ask_px: self.scale_price(ap)?,
                        ask_qty: self.scale_qty(ask_sz, 100)?,
                    }));
                }
                "t" => {
                    if let Some(ref sym) = item.symbol
                        && !sym.eq_ignore_ascii_case(&self.spec.symbol)
                    {
                        continue;
                    }
                    let (Some(p), Some(s)) = (item.p, item.s) else {
                        return Err(FeedError::Protocol("incomplete Alpaca trade message".to_owned()));
                    };
                    let ts_exchange_ns = match item.t.as_deref() {
                        Some(ts) => parse_rfc3339_ns(ts)?,
                        None => ts_recv_ns,
                    };
                    // Alpaca trade sizes `s` are exact shares (1x multiplier).
                    out.push(AlpacaWsMessage::Trade(AlpacaTrade {
                        ts_exchange_ns,
                        ts_recv_ns,
                        trade_id: item.i.unwrap_or(0),
                        price: self.scale_price(p)?,
                        qty: self.scale_qty(s, 1)?,
                    }));
                }
                _ => out.push(AlpacaWsMessage::Ignored),
            }
        }
        Ok(out)
    }
}

/// Stateful converter from Alpaca L1 quotes/trades to atomic `FlatBook`-safe `NormalizedEvent`s.
/// Cancels prior BBO price levels whenever bid/ask shifts so gap-up/gap-down transitions never
/// trigger false crossed-book errors in `FlatBook::apply_batch`.
pub struct AlpacaBookEmitter {
    symbol_id: SymbolId,
    prev_bid: Option<(Price, Qty)>,
    prev_ask: Option<(Price, Qty)>,
    seq: u64,
}

impl AlpacaBookEmitter {
    pub fn new(symbol_id: SymbolId) -> Self {
        Self {
            symbol_id,
            prev_bid: None,
            prev_ask: None,
            seq: 0,
        }
    }

    pub fn reset(&mut self, ts_recv_ns: u64, out: &mut Vec<NormalizedEvent>) {
        self.prev_bid = None;
        self.prev_ask = None;
        let prev_seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        out.push(NormalizedEvent {
            ts_exchange_ns: ts_recv_ns,
            ts_recv_ns,
            seq: self.seq,
            prev_seq,
            price: Price(0),
            qty: Qty::ZERO,
            symbol_id: self.symbol_id,
            kind: EventKind::BookReset,
            side: Side::Bid,
            venue: Venue::Alpaca,
            flags: 0,
            _pad: [0u8; 8],
        });
    }

    /// Emits an atomic `BookDelta` batch updating the L1 quote (`FLAG_LAST_IN_BATCH` on final event).
    pub fn on_quote(&mut self, q: &AlpacaQuote, out: &mut Vec<NormalizedEvent>) -> bool {
        if q.bid_px.0 <= 0
            || q.ask_px.0 <= 0
            || q.bid_px.0 >= q.ask_px.0
            || q.bid_qty.0 <= 0
            || q.ask_qty.0 <= 0
        {
            return false;
        }
        let prev_seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;

        if let Some((pb, _)) = self.prev_bid
            && pb != q.bid_px
        {
            out.push(NormalizedEvent::book_delta(
                q.ts_exchange_ns,
                q.ts_recv_ns,
                seq,
                prev_seq,
                self.symbol_id,
                Venue::Alpaca,
                Side::Bid,
                pb,
                Qty::ZERO,
                0,
            ));
        }
        if let Some((pa, _)) = self.prev_ask
            && pa != q.ask_px
        {
            out.push(NormalizedEvent::book_delta(
                q.ts_exchange_ns,
                q.ts_recv_ns,
                seq,
                prev_seq,
                self.symbol_id,
                Venue::Alpaca,
                Side::Ask,
                pa,
                Qty::ZERO,
                0,
            ));
        }
        out.push(NormalizedEvent::book_delta(
            q.ts_exchange_ns,
            q.ts_recv_ns,
            seq,
            prev_seq,
            self.symbol_id,
            Venue::Alpaca,
            Side::Bid,
            q.bid_px,
            q.bid_qty,
            0,
        ));
        out.push(NormalizedEvent::book_delta(
            q.ts_exchange_ns,
            q.ts_recv_ns,
            seq,
            prev_seq,
            self.symbol_id,
            Venue::Alpaca,
            Side::Ask,
            q.ask_px,
            q.ask_qty,
            FLAG_LAST_IN_BATCH,
        ));
        self.prev_bid = Some((q.bid_px, q.bid_qty));
        self.prev_ask = Some((q.ask_px, q.ask_qty));
        true
    }

    /// Emits a `Trade` event using Lee–Ready mid-price rule for aggressor side inference.
    pub fn on_trade(&mut self, t: &AlpacaTrade, out: &mut Vec<NormalizedEvent>) {
        let (side, flags) = match (self.prev_bid, self.prev_ask) {
            (Some((pb, _)), Some((pa, _))) => {
                let mid_x2 = pb.0.saturating_add(pa.0);
                if t.price.0.saturating_mul(2) >= mid_x2 {
                    (Side::Bid, 0)
                } else {
                    (Side::Ask, FLAG_BUYER_MAKER)
                }
            }
            _ => (Side::Bid, 0),
        };
        out.push(NormalizedEvent {
            ts_exchange_ns: t.ts_exchange_ns,
            ts_recv_ns: t.ts_recv_ns,
            seq: t.trade_id,
            prev_seq: self.seq,
            price: t.price,
            qty: t.qty,
            symbol_id: self.symbol_id,
            kind: EventKind::Trade,
            side,
            venue: Venue::Alpaca,
            flags,
            _pad: [0u8; 8],
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lob_book::{FlatBook, L2Book};

    #[test]
    fn rfc3339_ns_handles_epoch_leap_day_and_offsets() {
        assert_eq!(parse_rfc3339_ns("1970-01-01T00:00:00Z").unwrap(), 0);
        assert_eq!(
            parse_rfc3339_ns("1970-01-01T00:00:01.123456789Z").unwrap(),
            1_123_456_789
        );
        assert_eq!(
            parse_rfc3339_ns("1970-01-01T00:00:01.5Z").unwrap(),
            1_500_000_000
        );
        // 2024-02-29 is leap day (valid); 2026-02-29 is invalid.
        assert!(parse_rfc3339_ns("2024-02-29T12:00:00Z").is_ok());
        assert!(parse_rfc3339_ns("2026-02-29T12:00:00Z").is_err());
        // Offset equivalence: 14:30+02:00 == 12:30Z == 07:30-05:00.
        let z = parse_rfc3339_ns("2026-12-30T12:30:00.25Z").unwrap();
        let p = parse_rfc3339_ns("2026-12-30T14:30:00.25+02:00").unwrap();
        let m = parse_rfc3339_ns("2026-12-30T07:30:00.25-05:00").unwrap();
        assert_eq!(z, p);
        assert_eq!(z, m);
    }

    #[test]
    fn parses_control_quotes_round_lots_and_trades_without_cross() {
        let spec = InstrumentSpec::new(SymbolId(7), "SPY", 2, 0);
        let ad = AlpacaAdapter::new(spec, AlpacaFeed::Iex).unwrap();

        let ctrl = r#"[{"T":"success","msg":"connected"},{"T":"success","msg":"authenticated"},{"T":"subscription","trades":["SPY"],"quotes":["SPY"]},{"T":"error","code":402,"msg":"auth failed"}]"#;
        let msgs = ad.parse_ws_frame(ctrl, 1).unwrap();
        assert_eq!(
            msgs,
            vec![
                AlpacaWsMessage::Connected,
                AlpacaWsMessage::Authenticated,
                AlpacaWsMessage::Subscribed,
                AlpacaWsMessage::Error {
                    code: 402,
                    msg: "auth failed".to_owned(),
                }
            ]
        );

        let stream = r#"[
            {"T":"q","S":"SPY","bp":590.10,"bs":4,"ap":590.12,"as":7,"t":"2026-12-30T14:30:00.100000000Z"},
            {"T":"t","S":"SPY","i":11,"p":590.12,"s":50,"t":"2026-12-30T14:30:00.110000000Z"},
            {"T":"q","S":"SPY","bp":590.50,"bs":2,"ap":590.55,"as":3,"t":"2026-12-30T14:30:00.120000000Z"},
            {"T":"q","S":"SPY","bp":589.80,"bs":6,"ap":589.85,"as":9,"t":"2026-12-30T14:30:00.130000000Z"},
            {"T":"t","S":"SPY","i":12,"p":589.80,"s":25,"t":"2026-12-30T14:30:00.140000000Z"}
        ]"#;
        let parsed = ad.parse_ws_frame(stream, 999).unwrap();
        let mut emitter = AlpacaBookEmitter::new(SymbolId(7));
        let mut evs = Vec::new();
        for m in &parsed {
            match m {
                AlpacaWsMessage::Quote(q) => {
                    assert!(emitter.on_quote(q, &mut evs));
                }
                AlpacaWsMessage::Trade(t) => emitter.on_trade(t, &mut evs),
                _ => {}
            }
        }

        // Apply all atomic batches through FlatBook<5> verifying round-lot scaling & zero cross.
        let mut book = FlatBook::<5>::with_window(32_768);
        let mut bids = Vec::new();
        let mut asks = Vec::new();
        let mut trade_sides = Vec::new();
        for ev in &evs {
            assert_eq!(ev.venue, Venue::Alpaca);
            match ev.kind {
                EventKind::BookDelta => {
                    match ev.side {
                        Side::Bid => bids.push((ev.price, ev.qty)),
                        Side::Ask => asks.push((ev.price, ev.qty)),
                    }
                    if ev.is_last_in_batch() {
                        book.apply_batch(&bids, &asks).expect("must never cross on gap");
                        bids.clear();
                        asks.clear();
                    }
                }
                EventKind::Trade => trade_sides.push((ev.side, ev.qty.0)),
                _ => {}
            }
        }
        assert_eq!(book.best_bid().unwrap().price, Price(58_980));
        assert_eq!(book.best_bid().unwrap().qty, Qty(600));
        assert_eq!(book.best_ask().unwrap().price, Price(58_985));
        assert_eq!(book.best_ask().unwrap().qty, Qty(900));
        assert_eq!(trade_sides, vec![(Side::Bid, 50), (Side::Ask, 25)]);
    }

    #[test]
    fn json_escaping_and_case_insensitive_symbol_match() {
        let spec = InstrumentSpec::new(SymbolId(9), "spy", 2, 0);
        let ad = AlpacaAdapter::new(spec, AlpacaFeed::Iex).unwrap();

        #[derive(Deserialize)]
        struct AuthPayload {
            action: String,
            key: String,
            secret: String,
        }
        let raw_auth = ad.auth_message("k\"\\1", "s\n\"\\2");
        let parsed_auth: AuthPayload = crate::json::from_str(&raw_auth).expect("valid escaped JSON");
        assert_eq!(parsed_auth.action, "auth");
        assert_eq!(parsed_auth.key, "k\"\\1");
        assert_eq!(parsed_auth.secret, "s\n\"\\2");

        let sub = ad.subscribe_message();
        assert!(sub.contains(r#""SPY""#), "expected uppercased symbol in {sub}");

        let q = r#"[{"T":"q","S":"SPY","bp":500.00,"bs":1,"ap":500.01,"as":2,"t":"2026-12-30T14:30:00Z"}]"#;
        let msgs = ad.parse_ws_frame(q, 1).unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(matches!(msgs[0], AlpacaWsMessage::Quote(_)));
    }
}
