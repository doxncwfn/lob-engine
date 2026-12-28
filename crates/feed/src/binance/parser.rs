use crate::decimal::InstrumentSpec;
use crate::error::FeedError;
use crate::traits::{ParsedWsMessage, RawDepthDelta, RawDepthSnapshot, RawTrade, VenueAdapter};
use lob_core::{Price, Qty, Venue};
use serde::Deserialize;
use std::borrow::Cow;

const BINANCE_PUBLIC_WS_BASE: &str = "wss://fstream.binance.com/public/stream";
const BINANCE_MARKET_WS_BASE: &str = "wss://fstream.binance.com/market/stream";
const BINANCE_REST_BASE: &str = "https://fapi.binance.com/fapi/v1/depth";
const MS_TO_NS: u64 = 1_000_000;

/// Binance USD-M Futures adapter (`<symbol>@depth@100ms` + `<symbol>@aggTrade`).
pub struct BinanceUsdmAdapter {
    spec: InstrumentSpec,
    symbol_lower: String,
    symbol_upper: String,
}

impl BinanceUsdmAdapter {
    pub fn new(spec: InstrumentSpec) -> Self {
        let symbol_lower = spec.symbol.to_ascii_lowercase();
        let symbol_upper = spec.symbol.to_ascii_uppercase();
        Self {
            spec,
            symbol_lower,
            symbol_upper,
        }
    }

    /// Routed `/public` stream URL for high-frequency diff depth updates (`@depth@100ms`).
    pub fn depth_ws_url(&self) -> String {
        format!(
            "{BINANCE_PUBLIC_WS_BASE}?streams={}@depth@100ms",
            self.symbol_lower
        )
    }

    /// Routed `/market` stream URL for regular market streams (`@aggTrade`).
    /// Binance USD-M Futures silently drops `@aggTrade` on unrouted `/stream` paths.
    pub fn trades_ws_url(&self) -> String {
        format!(
            "{BINANCE_MARKET_WS_BASE}?streams={}@aggTrade",
            self.symbol_lower
        )
    }

    fn parse_levels(&self, raw: &[[Cow<'_, str>; 2]]) -> Result<Vec<(Price, Qty)>, FeedError> {
        let mut out = Vec::with_capacity(raw.len());
        for pair in raw {
            let price = self.spec.parse_price(&pair[0])?;
            let qty = self.spec.parse_qty(&pair[1])?;
            out.push((price, qty));
        }
        Ok(out)
    }

    fn parse_event(
        &self,
        event: BinanceEvent<'_>,
        ts_recv_ns: u64,
    ) -> Result<ParsedWsMessage, FeedError> {
        match event {
            BinanceEvent::DepthUpdate(d) => Ok(ParsedWsMessage::DepthDelta(RawDepthDelta {
                ts_exchange_ns: d.event_time_ms.saturating_mul(MS_TO_NS),
                ts_recv_ns,
                first_u: d.first_u,
                final_u: d.final_u,
                prev_u: d.prev_u,
                bids: self.parse_levels(&d.bids)?,
                asks: self.parse_levels(&d.asks)?,
            })),
            BinanceEvent::AggTrade(t) => Ok(ParsedWsMessage::Trade(RawTrade {
                ts_exchange_ns: t.trade_time_ms.saturating_mul(MS_TO_NS),
                ts_recv_ns,
                trade_id: t.agg_trade_id,
                price: self.spec.parse_price(&t.price)?,
                qty: self.spec.parse_qty(&t.qty)?,
                is_buyer_maker: t.is_buyer_maker,
            })),
            BinanceEvent::Other => Ok(ParsedWsMessage::Ignored),
        }
    }
}

#[derive(Deserialize)]
struct CombinedStream<'a> {
    #[serde(borrow)]
    data: BinanceEvent<'a>,
}

#[derive(Deserialize)]
#[serde(tag = "e")]
enum BinanceEvent<'a> {
    #[serde(rename = "depthUpdate")]
    DepthUpdate(#[serde(borrow)] BinanceDepthUpdate<'a>),
    #[serde(rename = "aggTrade")]
    AggTrade(#[serde(borrow)] BinanceAggTrade<'a>),
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct BinanceDepthUpdate<'a> {
    #[serde(rename = "E")]
    event_time_ms: u64,
    #[serde(rename = "U")]
    first_u: u64,
    #[serde(rename = "u")]
    final_u: u64,
    #[serde(rename = "pu")]
    prev_u: u64,
    #[serde(rename = "b", borrow)]
    bids: Vec<[Cow<'a, str>; 2]>,
    #[serde(rename = "a", borrow)]
    asks: Vec<[Cow<'a, str>; 2]>,
}

#[derive(Deserialize)]
struct BinanceAggTrade<'a> {
    #[serde(rename = "a")]
    agg_trade_id: u64,
    #[serde(rename = "p", borrow)]
    price: Cow<'a, str>,
    #[serde(rename = "q", borrow)]
    qty: Cow<'a, str>,
    #[serde(rename = "T")]
    trade_time_ms: u64,
    #[serde(rename = "m")]
    is_buyer_maker: bool,
}

#[derive(Deserialize)]
struct BinanceRestSnapshot<'a> {
    #[serde(rename = "lastUpdateId")]
    last_update_id: u64,
    #[serde(borrow)]
    bids: Vec<[Cow<'a, str>; 2]>,
    #[serde(borrow)]
    asks: Vec<[Cow<'a, str>; 2]>,
}

#[derive(Deserialize)]
struct AckProbe {
    #[serde(default)]
    result: Option<()>,
    #[serde(default)]
    id: Option<u64>,
}

impl VenueAdapter for BinanceUsdmAdapter {
    fn venue(&self) -> Venue {
        Venue::BinanceUsdm
    }

    fn spec(&self) -> &InstrumentSpec {
        &self.spec
    }

    fn ws_url(&self) -> String {
        self.depth_ws_url()
    }

    fn subscribe_messages(&self) -> Vec<String> {
        // Combined stream URL auto-subscribes on connect.
        Vec::new()
    }

    fn rest_snapshot_url(&self) -> Option<String> {
        Some(format!(
            "{BINANCE_REST_BASE}?symbol={}&limit=1000",
            self.symbol_upper
        ))
    }

    fn parse_ws_frame(&self, raw: &str, ts_recv_ns: u64) -> Result<Vec<ParsedWsMessage>, FeedError> {
        if let Ok(wrapped) = crate::json::from_str::<CombinedStream<'_>>(raw) {
            return Ok(vec![self.parse_event(wrapped.data, ts_recv_ns)?]);
        }
        if let Ok(event) = crate::json::from_str::<BinanceEvent<'_>>(raw) {
            return Ok(vec![self.parse_event(event, ts_recv_ns)?]);
        }
        if let Ok(ack) = crate::json::from_str::<AckProbe>(raw)
            && ack.id.is_some()
            && ack.result.is_none()
        {
            return Ok(vec![ParsedWsMessage::Ignored]);
        }
        Err(FeedError::JsonParse(format!(
            "unrecognized Binance WS frame: {raw}"
        )))
    }

    fn parse_rest_snapshot(&self, raw: &str, ts_recv_ns: u64) -> Result<RawDepthSnapshot, FeedError> {
        let snap: BinanceRestSnapshot<'_> =
            crate::json::from_str(raw).map_err(FeedError::JsonParse)?;
        Ok(RawDepthSnapshot {
            ts_recv_ns,
            last_update_id: snap.last_update_id,
            bids: self.parse_levels(&snap.bids)?,
            asks: self.parse_levels(&snap.asks)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lob_core::SymbolId;

    fn adapter() -> BinanceUsdmAdapter {
        BinanceUsdmAdapter::new(InstrumentSpec::new(SymbolId(1), "BTCUSDT", 2, 3))
    }

    #[test]
    fn parses_combined_depth_and_agg_trade_and_rest_snapshot() {
        let ad = adapter();
        assert_eq!(
            ad.ws_url(),
            "wss://fstream.binance.com/public/stream?streams=btcusdt@depth@100ms"
        );
        assert_eq!(
            ad.trades_ws_url(),
            "wss://fstream.binance.com/market/stream?streams=btcusdt@aggTrade"
        );
        assert_eq!(
            ad.rest_snapshot_url().as_deref(),
            Some("https://fapi.binance.com/fapi/v1/depth?symbol=BTCUSDT&limit=1000")
        );

        let depth_json = r#"{"stream":"btcusdt@depth@100ms","data":{"e":"depthUpdate","E":1700000000100,"T":1700000000099,"s":"BTCUSDT","U":100,"u":105,"pu":99,"b":[["95000.10","1.500"]],"a":[["95000.20","0.000"]]}}"#;
        let msgs = ad.parse_ws_frame(depth_json, 1234).unwrap();
        assert_eq!(msgs.len(), 1);
        match &msgs[0] {
            ParsedWsMessage::DepthDelta(d) => {
                assert_eq!(d.first_u, 100);
                assert_eq!(d.final_u, 105);
                assert_eq!(d.prev_u, 99);
                assert_eq!(d.bids, vec![(Price(9_500_010), Qty(1_500))]);
                assert_eq!(d.asks, vec![(Price(9_500_020), Qty(0))]);
            }
            other => panic!("unexpected {other:?}"),
        }

        let trade_json = r#"{"stream":"btcusdt@aggTrade","data":{"e":"aggTrade","E":1700000000200,"a":42,"s":"BTCUSDT","p":"95000.10","q":"0.250","f":1,"l":2,"T":1700000000199,"m":true}}"#;
        let msgs = ad.parse_ws_frame(trade_json, 5678).unwrap();
        match &msgs[0] {
            ParsedWsMessage::Trade(t) => {
                assert_eq!(t.trade_id, 42);
                assert_eq!(t.price, Price(9_500_010));
                assert_eq!(t.qty, Qty(250));
                assert!(t.is_buyer_maker);
            }
            other => panic!("unexpected {other:?}"),
        }

        let snap_json = r#"{"lastUpdateId":102,"E":1700000000050,"T":1700000000049,"bids":[["95000.00","2.000"]],"asks":[["95000.20","3.000"]]}"#;
        let snap = ad.parse_rest_snapshot(snap_json, 999).unwrap();
        assert_eq!(snap.last_update_id, 102);
        assert_eq!(snap.bids, vec![(Price(9_500_000), Qty(2_000))]);
        assert_eq!(snap.asks, vec![(Price(9_500_020), Qty(3_000))]);
    }

    #[test]
    fn parses_live_binance_usdm_agg_trade_with_nq_and_st_fields() {
        let ad = adapter();
        let live_trade_json = r#"{"stream":"btcusdt@aggTrade","data":{"e":"aggTrade","E":1798464103996,"a":3657319745,"s":"BTCUSDT","p":"48577.60","q":"0.028","nq":"0.028","f":8598257084,"l":8598257084,"T":1798464103976,"m":true,"st":1}}"#;
        let msgs = ad.parse_ws_frame(live_trade_json, 9_999).unwrap();
        assert_eq!(msgs.len(), 1);
        match &msgs[0] {
            ParsedWsMessage::Trade(t) => {
                assert_eq!(t.trade_id, 3_657_319_745);
                assert_eq!(t.price, Price(4_857_760));
                assert_eq!(t.qty, Qty(28));
                assert_eq!(t.ts_exchange_ns, 1_798_464_103_976 * MS_TO_NS);
                assert!(t.is_buyer_maker);
            }
            other => panic!("expected Trade, got {other:?}"),
        }
    }
}
