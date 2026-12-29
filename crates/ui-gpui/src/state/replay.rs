use super::{CandleAggregator, CandleTimeframe, SAMPLE_CAPTURE_BYTES, hex_sha256};
use lob_book::FlatBook;
use lob_core::{EventKind, FLAG_BUYER_MAKER, NormalizedEvent, Qty, SymbolId};
use lob_oms::{KillSwitch, Oms, RiskConfig};
use lob_replay::{ReplayConfig, ReplayEngine, ReplayResult, RkyvZstdReader, SimpleMakerStrategy};
use std::io::Cursor;

#[derive(Clone, Debug)]
pub struct ReplayVerification {
    pub result: ReplayResult,
    pub bit_exact_match: bool,
    pub fills_hash_hex: String,
    pub book_hash_hex: String,
    pub fills_hash_2_hex: String,
    pub book_hash_2_hex: String,
}

/// Pure-Rust deterministic replay controller backed by embedded or dropped `.lobe` captures.
pub struct ReplayState {
    pub capture_name: String,
    pub events: Vec<NormalizedEvent>,
    pub md_latency_us: u64,
    pub ord_latency_us: u64,
    pub obi_threshold_ppm: i32,
    pub flow_candles: CandleAggregator,
    pub last_run: Option<ReplayVerification>,
    pub error: Option<String>,
}

impl Default for ReplayState {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplayState {
    pub fn new() -> Self {
        let mut s = Self {
            capture_name: "Embedded 5k BTCUSDT (.lobe)".to_owned(),
            events: Vec::new(),
            md_latency_us: 500,
            ord_latency_us: 200,
            obi_threshold_ppm: 50_000,
            flow_candles: CandleAggregator::new(CandleTimeframe::S1),
            last_run: None,
            error: None,
        };
        s.load_lobe_bytes("Embedded 5k BTCUSDT (.lobe)", SAMPLE_CAPTURE_BYTES);
        s.run_and_verify();
        s
    }

    pub fn load_lobe_bytes(&mut self, name: &str, bytes: &[u8]) {
        match RkyvZstdReader::new(Cursor::new(bytes)) {
            Ok(reader) => match reader.collect::<Result<Vec<_>, _>>() {
                Ok(events) => {
                    self.capture_name = format!("{name} ({} events)", events.len());
                    self.events = events;
                    self.error = None;
                    self.last_run = None;
                }
                Err(e) => {
                    self.error = Some(format!("decode error: {e}"));
                }
            },
            Err(e) => {
                self.error = Some(format!("invalid .lobe file: {e}"));
            }
        }
    }

    fn execute_once(&self) -> ReplayResult {
        let mut book = FlatBook::<5>::with_window(32_768);
        let risk_cfg = RiskConfig {
            max_order_qty: 10_000,
            max_position: 50_000,
            max_order_notional: i128::MAX / 4,
            max_position_notional: i128::MAX / 4,
            max_mid_deviation_bps: 500,
            rate_limit_per_sec: 1_000_000,
            rate_limit_burst: 10_000,
        };
        let mut oms = Oms::new(1024, risk_cfg);
        let ks = KillSwitch::new();
        let mut strat = SimpleMakerStrategy::new(SymbolId(1), Qty(500), self.obi_threshold_ppm);
        let cfg = ReplayConfig {
            md_latency_ns: self.md_latency_us.saturating_mul(1_000),
            order_latency_ns: self.ord_latency_us.saturating_mul(1_000),
        };
        ReplayEngine::run(&self.events, &mut book, &mut oms, &ks, &mut strat, cfg)
    }

    pub fn run_and_verify(&mut self) {
        if self.events.is_empty() {
            self.error = Some("no replay events loaded".to_owned());
            return;
        }
        let r1 = self.execute_once();
        let r2 = self.execute_once();
        let bit_exact_match =
            r1.fills_hash == r2.fills_hash && r1.book_hash == r2.book_hash && r1.fills == r2.fills;
        let fills_hash_hex = hex_sha256(&r1.fills_hash);
        let book_hash_hex = hex_sha256(&r1.book_hash);
        let fills_hash_2_hex = hex_sha256(&r2.fills_hash);
        let book_hash_2_hex = hex_sha256(&r2.book_hash);
        let md_lat_ns = self.md_latency_us.saturating_mul(1_000);
        self.flow_candles.clear();
        for ev in &self.events {
            if ev.kind == EventKind::Trade {
                let ts = ev.ts_exchange_ns.max(ev.ts_recv_ns).saturating_add(md_lat_ns);
                let is_buy = (ev.flags & FLAG_BUYER_MAKER) == 0;
                self.flow_candles.on_trade(ts, ev.price.0, ev.qty.0, is_buy);
            }
        }
        self.last_run = Some(ReplayVerification {
            result: r1,
            bit_exact_match,
            fills_hash_hex,
            book_hash_hex,
            fills_hash_2_hex,
            book_hash_2_hex,
        });
        self.error = None;
    }
}
