use crate::decimal::InstrumentSpec;
use crate::error::FeedError;
use lob_core::{Price, Qty, Venue};

/// Parsed exchange depth delta frame (e.g., Binance USD-M `depthUpdate`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RawDepthDelta {
    pub ts_exchange_ns: u64,
    pub ts_recv_ns: u64,
    pub first_u: u64,
    pub final_u: u64,
    pub prev_u: u64,
    pub bids: Vec<(Price, Qty)>,
    pub asks: Vec<(Price, Qty)>,
}

/// Parsed full depth snapshot (Binance REST `/fapi/v1/depth` or Hyperliquid `l2Book`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RawDepthSnapshot {
    pub ts_recv_ns: u64,
    pub last_update_id: u64,
    pub bids: Vec<(Price, Qty)>,
    pub asks: Vec<(Price, Qty)>,
}

/// Parsed public trade print.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RawTrade {
    pub ts_exchange_ns: u64,
    pub ts_recv_ns: u64,
    pub trade_id: u64,
    pub price: Price,
    pub qty: Qty,
    pub is_buyer_maker: bool,
}

/// Unified parsed output from a venue WebSocket frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ParsedWsMessage {
    DepthDelta(RawDepthDelta),
    DepthSnapshot(RawDepthSnapshot),
    Trade(RawTrade),
    Ignored,
}

/// Pluggable venue market data adapter contract.
pub trait VenueAdapter: Send {
    fn venue(&self) -> Venue;
    fn spec(&self) -> &InstrumentSpec;
    fn ws_url(&self) -> String;
    fn subscribe_messages(&self) -> Vec<String>;
    fn rest_snapshot_url(&self) -> Option<String>;
    fn parse_ws_frame(&self, raw: &str, ts_recv_ns: u64) -> Result<Vec<ParsedWsMessage>, FeedError>;
    fn parse_rest_snapshot(&self, raw: &str, ts_recv_ns: u64) -> Result<RawDepthSnapshot, FeedError>;
}
