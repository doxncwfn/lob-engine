pub mod fast_scan;
pub mod fsm;
#[cfg(any(feature = "native-io", feature = "wasm-parse"))]
pub mod parser;

pub use fast_scan::{FastBinanceFrame, FastScanError, parse_scaled_bytes, scan_binance_frame};
pub use fsm::{BinanceSyncFsm, FsmAction, SyncState};
#[cfg(any(feature = "native-io", feature = "wasm-parse"))]
pub use parser::BinanceUsdmAdapter;
