#[cfg(any(feature = "native-io", feature = "wasm-parse"))]
pub mod alpaca;
pub mod binance;
#[cfg(any(feature = "native-io", feature = "wasm-parse"))]
pub mod coinbase;
pub mod decimal;
pub mod engine_bridge;
pub mod error;
pub mod hyperliquid;
pub mod itch;
#[cfg(any(feature = "native-io", feature = "wasm-parse"))]
mod json;
pub mod recorder;
#[cfg(feature = "native-io")]
pub mod runner;
pub mod traits;

#[cfg(any(feature = "native-io", feature = "wasm-parse"))]
pub use alpaca::{
    AlpacaAdapter, AlpacaBookEmitter, AlpacaFeed, AlpacaQuote, AlpacaTrade, AlpacaWsMessage,
    parse_rfc3339_ns,
};
pub use binance::{
    BinanceSyncFsm, FastBinanceFrame, FastScanError, FsmAction, SyncState, parse_scaled_bytes,
    scan_binance_frame,
};
#[cfg(any(feature = "native-io", feature = "wasm-parse"))]
pub use binance::BinanceUsdmAdapter;
#[cfg(any(feature = "native-io", feature = "wasm-parse"))]
pub use coinbase::{
    COINBASE_WS_URL, apply_live_l3_event, coinbase_full_subscribe, hash_coinbase_order_id,
    parse_coinbase_full,
};
pub use decimal::{InstrumentSpec, parse_scaled_i64};
pub use engine_bridge::{EngineStats, FeedEngineConsumer};
pub use error::FeedError;
pub use hyperliquid::emit_snapshot_events;
#[cfg(any(feature = "native-io", feature = "wasm-parse"))]
pub use hyperliquid::HyperliquidAdapter;
pub use itch::{ItchError, L3Event, apply_itch_event, parse_itch_framed, parse_itch_message};
pub use recorder::{EventRecorder, NoopRecorder, VecRecorder};
#[cfg(feature = "native-io")]
pub use runner::{FeedIoStats, run_alpaca_feed, run_binance_feed, run_hyperliquid_feed};
pub use traits::{ParsedWsMessage, RawDepthDelta, RawDepthSnapshot, RawTrade, VenueAdapter};
