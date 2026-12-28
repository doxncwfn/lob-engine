use crate::decimal::InstrumentSpec;
use crate::error::FeedError;
use crate::traits::{ParsedWsMessage, RawDepthSnapshot, RawTrade, VenueAdapter};
use lob_core::{Price, Qty, Venue};
use serde::Deserialize;
use std::borrow::Cow;

const HYPERLIQUID_WS_URL: &str = "wss://api.hyperliquid.xyz/ws";
const MS_TO_NS: u64 = 1_000_000;

/// Secondary venue adapter for Hyperliquid (`l2Book` full snapshots + `trades`).
pub struct HyperliquidAdapter {
    spec: InstrumentSpec,
}

impl HyperliquidAdapter {
    pub fn new(spec: InstrumentSpec) -> Self {
        Self { spec }
    }

    fn parse_levels(&self, raw: &[HlLevel<'_>]) -> Result<Vec<(Price, Qty)>, FeedError> {
        let mut out = Vec::with_capacity(raw.len());
        for lvl in raw {
            out.push((self.spec.parse_price(&lvl.px)?, self.spec.parse_qty(&lvl.sz)?));
        }
        Ok(out)
    }
}

#[derive(Deserialize)]
#[serde(tag = "channel", content = "data")]
enum HlMessage<'a> {
    #[serde(rename = "l2Book")]
    L2Book(#[serde(borrow)] HlBookData<'a>),
    #[serde(rename = "trades")]
    Trades(#[serde(borrow)] Vec<HlTrade<'a>>),
}

#[derive(Deserialize)]
struct HlChannelProbe<'a> {
    #[serde(borrow)]
    channel: Cow<'a, str>,
}

#[derive(Deserialize)]
struct HlBookData<'a> {
    time: u64,
    #[serde(borrow)]
    levels: [Vec<HlLevel<'a>>; 2],
}

#[derive(Deserialize)]
struct HlLevel<'a> {
    #[serde(borrow)]
    px: Cow<'a, str>,
    #[serde(borrow)]
    sz: Cow<'a, str>,
}

#[derive(Deserialize)]
struct HlTrade<'a> {
    #[serde(borrow)]
    px: Cow<'a, str>,
    #[serde(borrow)]
    sz: Cow<'a, str>,
    #[serde(borrow)]
    side: Cow<'a, str>,
    time: u64,
    tid: u64,
}

impl VenueAdapter for HyperliquidAdapter {
    fn venue(&self) -> Venue {
        Venue::Hyperliquid
    }

    fn spec(&self) -> &InstrumentSpec {
        &self.spec
    }

    fn ws_url(&self) -> String {
        HYPERLIQUID_WS_URL.to_owned()
    }

    fn subscribe_messages(&self) -> Vec<String> {
        let coin = &self.spec.symbol;
        vec![
            format!(
                r#"{{"method":"subscribe","subscription":{{"type":"l2Book","coin":"{coin}"}}}}"#
            ),
            format!(
                r#"{{"method":"subscribe","subscription":{{"type":"trades","coin":"{coin}"}}}}"#
            ),
        ]
    }

    fn rest_snapshot_url(&self) -> Option<String> {
        None
    }

    fn parse_ws_frame(&self, raw: &str, ts_recv_ns: u64) -> Result<Vec<ParsedWsMessage>, FeedError> {
        if let Ok(msg) = crate::json::from_str::<HlMessage<'_>>(raw) {
            return match msg {
                HlMessage::L2Book(book) => {
                    let bids = self.parse_levels(&book.levels[0])?;
                    let asks = self.parse_levels(&book.levels[1])?;
                    Ok(vec![ParsedWsMessage::DepthSnapshot(RawDepthSnapshot {
                        ts_recv_ns,
                        last_update_id: book.time,
                        bids,
                        asks,
                    })])
                }
                HlMessage::Trades(trades) => {
                    let mut out = Vec::with_capacity(trades.len());
                    for t in trades {
                        // Hyperliquid uses "B" = buyer aggressor, "A" = seller aggressor (buyer maker).
                        let is_buyer_maker = t.side.as_ref() == "A";
                        out.push(ParsedWsMessage::Trade(RawTrade {
                            ts_exchange_ns: t.time.saturating_mul(MS_TO_NS),
                            ts_recv_ns,
                            trade_id: t.tid,
                            price: self.spec.parse_price(&t.px)?,
                            qty: self.spec.parse_qty(&t.sz)?,
                            is_buyer_maker,
                        }));
                    }
                    Ok(out)
                }
            };
        }
        if let Ok(probe) = crate::json::from_str::<HlChannelProbe<'_>>(raw)
            && !matches!(probe.channel.as_ref(), "l2Book" | "trades")
        {
            return Ok(vec![ParsedWsMessage::Ignored]);
        }
        Err(FeedError::JsonParse(format!(
            "unrecognized Hyperliquid WS frame: {raw}"
        )))
    }

    fn parse_rest_snapshot(
        &self,
        _raw: &str,
        _ts_recv_ns: u64,
    ) -> Result<RawDepthSnapshot, FeedError> {
        Err(FeedError::Protocol(
            "Hyperliquid delivers snapshots over WebSocket l2Book".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lob_core::SymbolId;

    #[test]
    fn parses_hyperliquid_l2book_and_trades() {
        let ad = HyperliquidAdapter::new(InstrumentSpec::new(SymbolId(2), "BTC", 1, 4));
        assert_eq!(ad.subscribe_messages().len(), 2);
        assert!(ad.rest_snapshot_url().is_none());

        let book_json = r#"{"channel":"l2Book","data":{"coin":"BTC","time":1700000001000,"levels":[[{"px":"95000.5","sz":"1.2500","n":3}],[{"px":"95001.0","sz":"0.5000","n":1}]]}}"#;
        let msgs = ad.parse_ws_frame(book_json, 42).unwrap();
        match &msgs[0] {
            ParsedWsMessage::DepthSnapshot(s) => {
                assert_eq!(s.last_update_id, 1700000001000);
                assert_eq!(s.bids, vec![(Price(950_005), Qty(12_500))]);
                assert_eq!(s.asks, vec![(Price(950_010), Qty(5_000))]);
            }
            other => panic!("unexpected {other:?}"),
        }

        let trades_json = r#"{"channel":"trades","data":[{"coin":"BTC","side":"A","px":"95000.5","sz":"0.1000","time":1700000001050,"tid":99}]}"#;
        let msgs = ad.parse_ws_frame(trades_json, 43).unwrap();
        match &msgs[0] {
            ParsedWsMessage::Trade(t) => {
                assert_eq!(t.trade_id, 99);
                assert_eq!(t.price, Price(950_005));
                assert_eq!(t.qty, Qty(1_000));
                assert!(t.is_buyer_maker);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
