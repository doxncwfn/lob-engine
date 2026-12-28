#[cfg(any(feature = "native-io", feature = "wasm-parse"))]
pub mod parser;
mod snapshot_emit;

#[cfg(any(feature = "native-io", feature = "wasm-parse"))]
pub use parser::HyperliquidAdapter;
pub use snapshot_emit::{emit_snapshot_events, trade_to_event};
