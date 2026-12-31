use clap::{Parser, Subcommand};
use hdrhistogram::Histogram;
use lob_book::{FlatBook, L2Book};
use lob_core::{NormalizedEvent, Price, Qty, Side, SymbolId, Venue};
use lob_feed::{
    AlpacaAdapter, AlpacaFeed, BinanceUsdmAdapter, EventRecorder, FeedEngineConsumer,
    HyperliquidAdapter, InstrumentSpec, NoopRecorder, run_alpaca_feed, run_binance_feed,
    run_hyperliquid_feed,
};
use lob_oms::{ClOrdId, KillSwitch, Oms, OrderRequest, RiskConfig};
use lob_replay::{
    ReplayConfig, ReplayEngine, RkyvZstdReader, RkyvZstdRecorder, SimpleMakerStrategy,
};
use lob_strategy::{
    CrossVenueMmParams, DEFAULT_LEAD_LAG_LABELS, DEFAULT_MARKOUT_LABELS, FeeModel,
    LeadLagDirectionReport, MarkoutBucketSummary, ResearchConfig, SplitConfig, StrategyArena,
    StrategyId, SweepTarget, analyze_cross_venue_lead_lag, compare_l1_vs_l5_ofi,
    run_cross_venue_fee_sweep, run_cross_venue_latency_decay, run_cross_venue_strategy,
    run_cross_venue_sweep, run_fee_sweep, run_latency_decay_sweep, run_markout_analysis,
    run_multi_regime_sweep, run_parameter_sweep, run_single_venue_on_laggard, summarize_capture,
};
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

#[derive(Parser)]
#[command(name = "lob-runner", about = "Deterministic L2 Order Book & Replay CLI")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Record live market data to an `rkyv + zstd` binary tick log.
    Record {
        #[arg(long, default_value = "binance")]
        venue: String,
        #[arg(long, default_value = "BTCUSDT")]
        symbol: String,
        #[arg(long, default_value_t = 2)]
        price_decimals: u8,
        /// Defaults to 0 for alpaca, 5 for hyperliquid, 3 for binance.
        #[arg(long)]
        qty_decimals: Option<u8>,
        /// Alpaca feed tier (`iex`, `sip`, or `test`).
        #[arg(long, default_value = "iex")]
        alpaca_feed: String,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 10)]
        seconds: u64,
        /// Optional CPU core index to pin the single-writer engine thread to.
        #[arg(long)]
        pin_core: Option<usize>,
    },
    /// Replay an `rkyv + zstd` capture deterministically and print state hashes.
    Replay {
        #[arg(long)]
        input: PathBuf,
        #[arg(long, default_value_t = 0)]
        md_latency_ns: u64,
        #[arg(long, default_value_t = 0)]
        order_latency_ns: u64,
    },
    /// Run live feed + dedicated lock-free engine thread in paper mode.
    LivePaper {
        #[arg(long, default_value = "binance")]
        venue: String,
        #[arg(long, default_value = "BTCUSDT")]
        symbol: String,
        #[arg(long, default_value_t = 2)]
        price_decimals: u8,
        /// Defaults to 0 for alpaca, 5 for hyperliquid, 3 for binance.
        #[arg(long)]
        qty_decimals: Option<u8>,
        /// Alpaca feed tier (`iex`, `sip`, or `test`).
        #[arg(long, default_value = "iex")]
        alpaca_feed: String,
        #[arg(long, default_value_t = 10)]
        seconds: u64,
        /// Optional CPU core index to pin the single-writer engine thread to.
        #[arg(long)]
        pin_core: Option<usize>,
    },
    /// Run synthetic internal tick-to-trade benchmark (excludes external WS/JSON parse).
    Bench {
        #[arg(long, default_value_t = 100_000)]
        ops: usize,
    },
    /// Evaluate all 5 strategies on a `.lobe` capture with native Instant timing.
    EvalStrat {
        input: PathBuf,
        #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
        maker_bps: f64,
        #[arg(long, default_value_t = 4.0, allow_hyphen_values = true)]
        taker_bps: f64,
        #[arg(long, default_value_t = 10)]
        horizon: usize,
        #[arg(long, default_value_t = 2)]
        price_decimals: u8,
        #[arg(long, default_value_t = 3)]
        qty_decimals: u8,
    },
    /// Compute post-fill markout & adverse selection decomposition on a `.lobe` capture.
    Markout {
        input: PathBuf,
        #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
        maker_bps: f64,
        #[arg(long, default_value_t = 4.0, allow_hyphen_values = true)]
        taker_bps: f64,
        #[arg(long, default_value_t = 2)]
        price_decimals: u8,
        #[arg(long, default_value_t = 3)]
        qty_decimals: u8,
        #[arg(long, default_value_t = 0)]
        md_latency_us: u64,
        #[arg(long, default_value_t = 0)]
        order_latency_us: u64,
    },
    /// Sweep symmetric (Δ_md, Δ_ord) latencies across a `.lobe` capture.
    LatencyDecay {
        input: PathBuf,
        #[arg(long, default_value = "0,100,500,1000,5000,20000,50000")]
        latencies_us: String,
        #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
        maker_bps: f64,
        #[arg(long, default_value_t = 4.0, allow_hyphen_values = true)]
        taker_bps: f64,
        #[arg(long, default_value = "all")]
        strategy: String,
        #[arg(long, default_value_t = 2)]
        price_decimals: u8,
        #[arg(long, default_value_t = 3)]
        qty_decimals: u8,
    },
    /// Parallel parameter sweep with purged/embargoed CSCV PBO & multi-trial DSR(K).
    Sweep {
        input: Option<PathBuf>,
        /// Comma-separated list of `.lobe` captures for multi-regime cross-validation.
        #[arg(long)]
        inputs: Option<String>,
        #[arg(long, default_value = "all")]
        strategy: String,
        #[arg(long, default_value_t = 8)]
        blocks: usize,
        #[arg(long, default_value_t = 200)]
        embargo_events: usize,
        #[arg(long, default_value_t = 10)]
        purge_bars: usize,
        #[arg(long, default_value_t = 0)]
        purge_ms: u64,
        #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
        maker_bps: f64,
        #[arg(long, default_value_t = 4.0, allow_hyphen_values = true)]
        taker_bps: f64,
        #[arg(long, default_value_t = 2)]
        price_decimals: u8,
        #[arg(long, default_value_t = 3)]
        qty_decimals: u8,
        #[arg(long, default_value_t = 0)]
        md_latency_us: u64,
        #[arg(long, default_value_t = 0)]
        order_latency_us: u64,
    },
    /// Compare L1-only OFI vs distance-weighted L1..L5 OFI IC/ICIR across markout horizons.
    SignalIc {
        input: PathBuf,
        #[arg(long, default_value_t = 0.5)]
        lambda: f64,
        #[arg(long, default_value_t = 2)]
        price_decimals: u8,
        #[arg(long, default_value_t = 3)]
        qty_decimals: u8,
    },
    /// Sweep maker fee/rebate bps across a `.lobe` capture for breakeven analysis.
    FeeSweep {
        input: PathBuf,
        #[arg(
            long,
            default_value = "-1.0,-0.5,-0.2,0.0,0.2,0.5,1.0",
            allow_hyphen_values = true
        )]
        maker_bps_grid: String,
        #[arg(long, default_value_t = 4.0, allow_hyphen_values = true)]
        taker_bps: f64,
        #[arg(long, default_value = "all")]
        strategy: String,
        #[arg(long, default_value_t = 2)]
        price_decimals: u8,
        #[arg(long, default_value_t = 3)]
        qty_decimals: u8,
        #[arg(long, default_value_t = 0)]
        md_latency_us: u64,
        #[arg(long, default_value_t = 0)]
        order_latency_us: u64,
    },
    /// Simultaneously record Binance USD-M + Hyperliquid into one `.lobe` capture.
    RecordDual {
        #[arg(long, default_value = "BTCUSDT")]
        binance_symbol: String,
        #[arg(long, default_value = "BTC")]
        hl_symbol: String,
        #[arg(long, default_value_t = 2)]
        price_decimals: u8,
        #[arg(long, default_value_t = 5)]
        qty_decimals: u8,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 900)]
        seconds: u64,
    },
    /// Measure empirical bidirectional cross-venue lead-lag IC/ICIR on a dual `.lobe` capture.
    LeadLag {
        input: PathBuf,
        #[arg(long, default_value_t = 2)]
        price_decimals: u8,
        #[arg(long, default_value_t = 5)]
        qty_decimals: u8,
    },
    /// Compare single-venue DMM vs Cross-Venue DMM on a dual `.lobe` capture.
    CrossVenueEval {
        input: PathBuf,
        #[arg(long, default_value = "hyperliquid")]
        laggard: String,
        #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
        maker_bps: f64,
        #[arg(long, default_value_t = 4.0, allow_hyphen_values = true)]
        taker_bps: f64,
        #[arg(long, default_value_t = 2)]
        price_decimals: u8,
        #[arg(long, default_value_t = 5)]
        qty_decimals: u8,
        #[arg(long, default_value = "0,100,500,1000,5000,20000,50000")]
        latencies_us: String,
        #[arg(
            long,
            default_value = "-1.0,-0.5,-0.2,0.0,0.2,0.5,1.0",
            allow_hyphen_values = true
        )]
        maker_bps_grid: String,
        #[arg(long, default_value_t = false)]
        sweep: bool,
        #[arg(long, default_value_t = 8)]
        blocks: usize,
        #[arg(long, default_value_t = 200)]
        embargo_events: usize,
    },
}

struct SharedRecorder(Arc<Mutex<RkyvZstdRecorder<std::fs::File>>>);

impl EventRecorder for SharedRecorder {
    #[inline]
    fn record(&mut self, event: &NormalizedEvent) {
        if let Ok(mut guard) = self.0.lock() {
            guard.record(event);
        }
    }
}

fn print_lead_lag_dir(label: &str, dir: &LeadLagDirectionReport) {
    println!("\n[{label}]");
    println!(
        "{:>8} | {:>9} | {:>9} | {:>9} | {:>9} | {:>9}",
        "Horizon", "Samples", "Mid IC", "Mid ICIR", "OFI IC", "OFI ICIR"
    );
    println!("{}", "-".repeat(66));
    let fmt = |o: Option<f64>| {
        o.map(|v| format!("{:+.3}", clean_zero_3(v)))
            .unwrap_or_else(|| "n/a".to_owned())
    };
    for (h, hl) in DEFAULT_LEAD_LAG_LABELS.iter().enumerate() {
        let st = &dir.horizons[h];
        println!(
            "{:>8} | {:>9} | {:>9} | {:>9} | {:>9} | {:>9}",
            hl,
            st.samples,
            fmt(st.mid_ic),
            fmt(st.mid_icir),
            fmt(st.ofi_ic),
            fmt(st.ofi_icir)
        );
    }
}

#[inline]
fn clean_zero(v: f64) -> f64 {
    if v.abs() < 0.005 { 0.0 } else { v }
}

#[inline]
fn clean_zero_3(v: f64) -> f64 {
    if v.abs() < 0.0005 { 0.0 } else { v }
}

#[inline]
fn clean_zero_4(v: f64) -> f64 {
    if v.abs() < 0.00005 { 0.0 } else { v }
}

fn print_markout_bucket(bucket_name: &str, bucket: &MarkoutBucketSummary) {
    if bucket.fills == 0 {
        println!("  {bucket_name:<5} | fills=0");
        return;
    }
    for (h, label) in DEFAULT_MARKOUT_LABELS.iter().enumerate() {
        let st = &bucket.horizons[h];
        if st.resolved_fills == 0 {
            println!(
                "  {bucket_name:<5} | {label:>6} | res=0/{:<4} | SC={:+6.2}bp (${:+8.2}) | AdvSel=   n/a | Markout=   n/a | Net=   n/a",
                bucket.fills,
                clean_zero(bucket.all_fills_spread_capture_bps),
                clean_zero(bucket.all_fills_spread_capture_usd)
            );
        } else {
            println!(
                "  {bucket_name:<5} | {label:>6} | res={:>4}/{:<4} | SC={:+6.2}bp (${:+8.2}) | AdvSel={:+6.2}bp (${:+8.2}) | Markout={:+6.2}bp (${:+8.2}) | Net={:+6.2}bp",
                st.resolved_fills,
                bucket.fills,
                clean_zero(st.spread_capture_bps),
                clean_zero(st.spread_capture_usd),
                clean_zero(st.adverse_selection_bps),
                clean_zero(st.adverse_selection_usd),
                clean_zero(st.markout_pnl_bps),
                clean_zero(st.markout_pnl_usd),
                clean_zero(st.net_markout_bps)
            );
        }
    }
}

fn parse_strategy_filter(spec: &str) -> Vec<StrategyId> {
    match spec.to_ascii_lowercase().as_str() {
        "all" => StrategyId::RESEARCH_ALL.to_vec(),
        "ofi" => vec![StrategyId::OfiMicro],
        "as" | "avellaneda" => vec![StrategyId::AvellanedaStoikov],
        "ichi" | "ichimoku" => vec![StrategyId::IchimokuGex],
        "b76" | "gamma" => vec![StrategyId::Black76GammaScalp],
        "kalman" | "ou" => vec![StrategyId::KalmanOu],
        "dmm" | "defensive" => vec![StrategyId::OfiDefensiveMm],
        other => {
            eprintln!("error: unknown --strategy '{other}' (expected ofi|as|ichi|b76|kalman|dmm|all)");
            std::process::exit(2);
        }
    }
}

fn parse_sweep_target(spec: &str) -> SweepTarget {
    match spec.to_ascii_lowercase().as_str() {
        "ofi" => SweepTarget::Ofi,
        "as" | "avellaneda" => SweepTarget::AvellanedaStoikov,
        "kalman" | "ou" => SweepTarget::Kalman,
        "dmm" | "defensive" => SweepTarget::DefensiveMm,
        "all" => SweepTarget::All,
        other => {
            eprintln!("error: unknown --strategy value '{other}' (expected ofi|as|kalman|dmm|all)");
            std::process::exit(2);
        }
    }
}

fn parse_f64_grid(spec: &str, flag: &str) -> Vec<f64> {
    let vals: Vec<f64> = spec
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s.parse::<f64>() {
            Ok(v) if v.is_finite() => v,
            _ => {
                eprintln!("error: invalid float '{s}' in {flag}");
                std::process::exit(2);
            }
        })
        .collect();
    if vals.is_empty() {
        eprintln!("error: {flag} must contain at least one value");
        std::process::exit(2);
    }
    vals
}

fn parse_latencies_us(spec: &str) -> Vec<u64> {
    let mut vals = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match part.parse::<u64>() {
            Ok(v) => vals.push(v),
            Err(_) => {
                eprintln!("error: invalid u64 '{part}' in --latencies-us");
                std::process::exit(2);
            }
        }
    }
    if vals.is_empty() {
        eprintln!("error: --latencies-us must contain at least one value");
        std::process::exit(2);
    }
    vals
}

fn resolve_qty_decimals(venue: &str, opt: Option<u8>) -> u8 {
    opt.unwrap_or(match venue {
        "alpaca" => 0,
        "hyperliquid" => 5,
        _ => 3,
    })
}

fn read_alpaca_credentials() -> (String, String) {
    let key = std::env::var("APCA_API_KEY_ID").unwrap_or_default();
    let secret = std::env::var("APCA_API_SECRET_KEY").unwrap_or_default();
    if key.is_empty() || secret.is_empty() {
        eprintln!(
            "error: Alpaca venue requires non-empty APCA_API_KEY_ID and APCA_API_SECRET_KEY env vars"
        );
        std::process::exit(2);
    }
    (key, secret)
}

fn hex(bytes: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn pin_engine_thread(pin_core: Option<usize>) {
    let Some(idx) = pin_core else {
        return;
    };
    let Some(cores) = core_affinity::get_core_ids() else {
        tracing::warn!(core = idx, "failed to query available CPU cores for pinning");
        return;
    };
    if let Some(&core_id) = cores.get(idx) {
        if core_affinity::set_for_current(core_id) {
            tracing::info!(core = idx, "pinned engine thread to CPU core");
        } else {
            tracing::warn!(core = idx, "OS rejected CPU core affinity request");
        }
    } else {
        tracing::warn!(core = idx, available = cores.len(), "requested CPU core out of range");
    }
}

fn poll_backoff(idle_spins: &mut u32) {
    if *idle_spins < 1_000 {
        *idle_spins += 1;
        std::hint::spin_loop();
    } else {
        *idle_spins = 0;
        thread::yield_now();
    }
}

fn run_bench(ops: usize) {
    const MID: i64 = 100_000;
    let mut book = FlatBook::<5>::with_window(32_768);
    let mut bids = Vec::with_capacity(200);
    let mut asks = Vec::with_capacity(200);
    for i in 1..=200i64 {
        bids.push((Price(MID - i), Qty(100 + i)));
        asks.push((Price(MID + i), Qty(100 + i)));
    }
    book.apply_snapshot(&bids, &asks, 1).unwrap();

    let cfg = RiskConfig {
        max_order_qty: 100,
        max_position: 10_000,
        max_order_notional: i128::MAX / 4,
        max_position_notional: i128::MAX / 4,
        max_mid_deviation_bps: 500,
        rate_limit_per_sec: 1_000_000_000,
        rate_limit_burst: 1_000_000,
    };
    let mut oms = Oms::new(1024, cfg);
    let ks = KillSwitch::new();
    let mut hist = Histogram::<u64>::new_with_bounds(1, 60_000_000_000, 3).unwrap();

    let mut state = 0xDEAD_BEEF_CAFE_BABEu64;
    let mut next_u64 = || {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };

    for i in 1..=(ops as u64) {
        let r = next_u64();
        let side = if (r & 1) == 0 { Side::Bid } else { Side::Ask };
        let off = 1 + ((r >> 1) % 25) as i64;
        let price = match side {
            Side::Bid => Price(MID - off),
            Side::Ask => Price(MID + off),
        };
        let qty = if (r >> 16).is_multiple_of(4) {
            Qty::ZERO
        } else {
            Qty(1 + ((r >> 24) % 500) as i64)
        };
        let req = OrderRequest {
            cl_ord_id: ClOrdId(i),
            symbol_id: SymbolId(1),
            side: Side::Bid,
            price: Price(MID - 1),
            qty: Qty(1),
        };

        let t0 = Instant::now();
        black_box(book.apply_delta(side, price, qty)).unwrap();
        let mid_x2 = black_box(book.mid_price_x2());
        let _ = black_box(book.microprice_scaled());
        let _ = black_box(book.top_k_obi_ppm());
        black_box(oms.submit_order(req, mid_x2, &ks, i * 1_000)).unwrap();
        black_box(oms.on_ack(req.cl_ord_id)).unwrap();
        black_box(oms.on_cancel(req.cl_ord_id)).unwrap();
        hist.record((t0.elapsed().as_nanos() as u64).max(1))
            .unwrap();
    }

    println!(
        "Internal tick-to-trade (FlatBook::apply_delta + metrics + RiskGate + OMS submit/ack/cancel, n={ops}):"
    );
    println!(
        "  p50={} ns  p99={} ns  p99.9={} ns  max={} ns",
        hist.value_at_quantile(0.50),
        hist.value_at_quantile(0.99),
        hist.value_at_quantile(0.999),
        hist.max()
    );
    println!(
        "  (Note: macOS arm64 Instant uses 24 MHz cntvct_el0 = 41.67 ns quantization; \
         excludes external WS/JSON parse latency)"
    );
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();
    let cli = Cli::parse();

    match cli.command {
        Command::Bench { ops } => run_bench(ops),
        Command::Replay {
            input,
            md_latency_ns,
            order_latency_ns,
        } => {
            let reader = RkyvZstdReader::open(&input).expect("failed to open replay file");
            let events: Vec<_> = reader
                .collect::<Result<Vec<_>, _>>()
                .expect("failed to decode replay stream");
            let mut book = FlatBook::<5>::with_window(32_768);
            let mut oms = Oms::new(1024, RiskConfig::default());
            let ks = KillSwitch::new();
            let mut strat = SimpleMakerStrategy::new(SymbolId(1), Qty(1), 100_000);
            let res = ReplayEngine::run(
                &events,
                &mut book,
                &mut oms,
                &ks,
                &mut strat,
                ReplayConfig {
                    md_latency_ns,
                    order_latency_ns,
                },
            );
            println!("events_processed={}", res.events_processed);
            println!("orders_submitted={}", res.orders_submitted);
            println!("orders_rejected={}", res.orders_rejected);
            println!("fills={}", res.fills.len());
            println!("net_position={}", res.net_position);
            println!("fills_hash={}", hex(&res.fills_hash));
            println!("book_hash={}", hex(&res.book_hash));
        }
        Command::Record {
            venue,
            symbol,
            price_decimals,
            qty_decimals,
            alpaca_feed,
            out,
            seconds,
            pin_core,
        } => {
            let venue_lc = venue.to_ascii_lowercase();
            let qdec = resolve_qty_decimals(&venue_lc, qty_decimals);
            let alpaca_ctx = if venue_lc == "alpaca" {
                let (key, secret) = read_alpaca_credentials();
                let feed = AlpacaFeed::parse(&alpaca_feed).unwrap_or_else(|e| {
                    eprintln!("error: {e}");
                    std::process::exit(2);
                });
                Some((key, secret, feed))
            } else {
                None
            };
            let spec = InstrumentSpec::new(SymbolId(1), &symbol, price_decimals, qdec);
            let (mut tx, rx) = lob_book::event_channel(8_192);
            let stop = Arc::new(AtomicBool::new(false));
            let stop_eng = Arc::clone(&stop);
            let stop_timer = Arc::clone(&stop);
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(seconds)).await;
                stop_timer.store(true, Ordering::Release);
            });
            let engine = thread::spawn(move || {
                pin_engine_thread(pin_core);
                let mut consumer = FeedEngineConsumer::new(FlatBook::<5>::with_window(32_768), rx);
                let mut idle_spins = 0u32;
                while !stop_eng.load(Ordering::Acquire) || !consumer.is_empty() {
                    if consumer.poll_batch() == 0 {
                        poll_backoff(&mut idle_spins);
                    } else {
                        idle_spins = 0;
                    }
                }
                consumer.stats()
            });
            let mut recorder = RkyvZstdRecorder::create(&out).expect("failed to create output file");
            let io_stats = match venue_lc.as_str() {
                "alpaca" => {
                    let (key, secret, feed) = alpaca_ctx.expect("alpaca ctx");
                    let ad = AlpacaAdapter::new(spec, feed).expect("invalid alpaca spec");
                    run_alpaca_feed(&ad, &key, &secret, &mut tx, &mut recorder, stop)
                        .await
                        .expect("feed error")
                }
                "hyperliquid" => {
                    let ad = HyperliquidAdapter::new(spec);
                    run_hyperliquid_feed(&ad, &mut tx, &mut recorder, stop)
                        .await
                        .expect("feed error")
                }
                _ => {
                    let ad = BinanceUsdmAdapter::new(spec);
                    run_binance_feed(&ad, &mut tx, &mut recorder, stop)
                        .await
                        .expect("feed error")
                }
            };
            let written = recorder.finish().expect("failed to flush replay file");
            let eng_stats = engine.join().unwrap();
            println!(
                "recorded={written} ws_frames={} resyncs={} engine_events={}",
                io_stats.ws_frames, io_stats.resyncs, eng_stats.events_processed
            );
        }
        Command::LivePaper {
            venue,
            symbol,
            price_decimals,
            qty_decimals,
            alpaca_feed,
            seconds,
            pin_core,
        } => {
            let venue_lc = venue.to_ascii_lowercase();
            let qdec = resolve_qty_decimals(&venue_lc, qty_decimals);
            let alpaca_ctx = if venue_lc == "alpaca" {
                let (key, secret) = read_alpaca_credentials();
                let feed = AlpacaFeed::parse(&alpaca_feed).unwrap_or_else(|e| {
                    eprintln!("error: {e}");
                    std::process::exit(2);
                });
                Some((key, secret, feed))
            } else {
                None
            };
            let spec = InstrumentSpec::new(SymbolId(1), &symbol, price_decimals, qdec);
            let (mut tx, rx) = lob_book::event_channel(8_192);
            let stop = Arc::new(AtomicBool::new(false));
            let stop_eng = Arc::clone(&stop);
            let stop_timer = Arc::clone(&stop);
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(seconds)).await;
                stop_timer.store(true, Ordering::Release);
            });
            let engine = thread::spawn(move || {
                pin_engine_thread(pin_core);
                let mut consumer = FeedEngineConsumer::new(FlatBook::<5>::with_window(32_768), rx);
                let mut idle_spins = 0u32;
                while !stop_eng.load(Ordering::Acquire) || !consumer.is_empty() {
                    if consumer.poll_batch() == 0 {
                        poll_backoff(&mut idle_spins);
                    } else {
                        idle_spins = 0;
                    }
                }
                (
                    consumer.stats(),
                    consumer.book().best_bid(),
                    consumer.book().best_ask(),
                    consumer.book().top_k_obi_ppm(),
                )
            });
            let mut recorder = NoopRecorder;
            let io_stats = match venue_lc.as_str() {
                "alpaca" => {
                    let (key, secret, feed) = alpaca_ctx.expect("alpaca ctx");
                    let ad = AlpacaAdapter::new(spec, feed).expect("invalid alpaca spec");
                    run_alpaca_feed(&ad, &key, &secret, &mut tx, &mut recorder, stop)
                        .await
                        .expect("feed error")
                }
                "hyperliquid" => {
                    let ad = HyperliquidAdapter::new(spec);
                    run_hyperliquid_feed(&ad, &mut tx, &mut recorder, stop)
                        .await
                        .expect("feed error")
                }
                _ => {
                    let ad = BinanceUsdmAdapter::new(spec);
                    run_binance_feed(&ad, &mut tx, &mut recorder, stop)
                        .await
                        .expect("feed error")
                }
            };
            let (eng_stats, bb, ba, obi) = engine.join().unwrap();
            println!(
                "ws_frames={} resyncs={} events={} bb={bb:?} ba={ba:?} obi_ppm={obi}",
                io_stats.ws_frames, io_stats.resyncs, eng_stats.events_processed
            );
        }
        Command::EvalStrat {
            input,
            maker_bps,
            taker_bps,
            horizon,
            price_decimals,
            qty_decimals,
        } => {
            let reader = RkyvZstdReader::open(&input).expect("open capture");
            let events: Vec<_> = reader.collect::<Result<Vec<_>, _>>().expect("decode capture");
            let mut arena = StrategyArena::new(
                FeeModel {
                    maker_bps,
                    taker_bps,
                },
                horizon,
            );
            let mut book = FlatBook::<5>::with_window(32_768);
            let mut snap_bids = Vec::with_capacity(128);
            let mut snap_asks = Vec::with_capacity(128);
            let mut step_counter = 0u64;
            let mut step_hist = Histogram::<u64>::new(3).unwrap();
            let t_all = Instant::now();

            for ev in &events {
                match ev.kind {
                    lob_core::EventKind::BookReset => {
                        book.clear();
                        snap_bids.clear();
                        snap_asks.clear();
                    }
                    lob_core::EventKind::SnapshotLevel => match ev.side {
                        Side::Bid => snap_bids.push((ev.price, ev.qty)),
                        Side::Ask => snap_asks.push((ev.price, ev.qty)),
                    },
                    lob_core::EventKind::SnapshotEnd => {
                        let _ = book.apply_snapshot(&snap_bids, &snap_asks, ev.seq);
                        snap_bids.clear();
                        snap_asks.clear();
                    }
                    lob_core::EventKind::BookDelta => {
                        let _ = book.apply_delta(ev.side, ev.price, ev.qty);
                        step_counter += 1;
                        if step_counter.is_multiple_of(4) {
                            let t0 = Instant::now();
                            arena.on_step(
                                &book,
                                None,
                                0.58,
                                false,
                                price_decimals,
                                qty_decimals,
                                ev.ts_recv_ns,
                                || t_all.elapsed().as_nanos() as u64,
                            );
                            let _ = step_hist.record(t0.elapsed().as_nanos() as u64);
                        }
                    }
                    lob_core::EventKind::Trade => {
                        let t0 = Instant::now();
                        arena.on_step(
                            &book,
                            Some((ev.side, ev.price.0, ev.qty.0)),
                            0.58,
                            false,
                            price_decimals,
                            qty_decimals,
                            ev.ts_recv_ns,
                            || t_all.elapsed().as_nanos() as u64,
                        );
                        let _ = step_hist.record(t0.elapsed().as_nanos() as u64);
                    }
                    lob_core::EventKind::Heartbeat => {}
                }
            }

            let snap = arena.snapshot();
            println!(
                "events={} total_ms={:.2} arena_step p50={}ns p99={}ns fees={:.1}/{:.1}bp h={}b",
                events.len(),
                t_all.elapsed().as_secs_f64() * 1000.0,
                step_hist.value_at_quantile(0.50),
                step_hist.value_at_quantile(0.99),
                maker_bps,
                taker_bps,
                horizon
            );
            println!(
                "{:<18} | {:>7} | {:>9} | {:>8} | {:>8} | {:>6} | {:>7} | {:>11} | {:>8} | {:>6} | {:>11}",
                "Strategy",
                "Pos",
                "Net PnL",
                "Fees",
                "MDD",
                "Maker%",
                "NW t",
                "IC/ICIR",
                "SR(1D)",
                "DSR",
                "ewma/max ns"
            );
            println!("{}", "-".repeat(126));
            for lane in &snap.lanes {
                let st = &lane.stats;
                let nw = st
                    .nw_t_stat
                    .map(|v| format!("{v:+.2}"))
                    .unwrap_or_else(|| format!("T{}/60", st.bars));
                let ic = match (st.ic, st.icir) {
                    (Some(c), Some(ir)) => format!("{c:+.2}/{ir:+.1}"),
                    (Some(c), None) => format!("{c:+.2}/-"),
                    _ if st.ic_samples >= 30 => "flat".to_owned(),
                    _ => format!("n{}/30", st.ic_samples),
                };
                let sr = st
                    .sr_1d
                    .map(|v| format!("{v:+.2}"))
                    .unwrap_or_else(|| "-".to_owned());
                let dsr = st
                    .dsr_prob
                    .map(|p| format!("{:.1}%", p * 100.0))
                    .unwrap_or_else(|| format!("T{}/120", st.bars));
                println!(
                    "{:<18} | {:>+7.3} | {:>+9.2} | {:>8.2} | {:>8.2} | {:>5.0}% | {:>7} | {:>11} | {:>8} | {:>6} | {:>5.0}/{:<5}",
                    lane.id.label(),
                    st.position_btc,
                    st.net_pnl_usd,
                    st.fees_usd,
                    st.max_drawdown_usd,
                    st.maker_pct,
                    nw,
                    ic,
                    sr,
                    dsr,
                    lane.ewma_compute_ns,
                    lane.max_compute_ns
                );
            }
        }
        Command::Markout {
            input,
            maker_bps,
            taker_bps,
            price_decimals,
            qty_decimals,
            md_latency_us,
            order_latency_us,
        } => {
            let reader = RkyvZstdReader::open(&input).expect("open capture");
            let events: Vec<_> = reader.collect::<Result<Vec<_>, _>>().expect("decode capture");
            let cfg = ResearchConfig {
                fees: FeeModel {
                    maker_bps,
                    taker_bps,
                },
                price_decimals,
                qty_decimals,
                md_latency_ns: md_latency_us.saturating_mul(1_000),
                order_latency_ns: order_latency_us.saturating_mul(1_000),
                ..ResearchConfig::default()
            };
            let reports = run_markout_analysis(&events, &cfg);
            let meta = summarize_capture(&events, price_decimals);
            println!(
                "events={} duration={:.2}s trades={} deltas={} snapshots={} spread_bps={:.3}/{:.3} (mean/med) rvol_ann={:.2}% fees={:.1}/{:.1}bp md_lat={}us ord_lat={}us",
                meta.events,
                meta.duration_s,
                meta.trades,
                meta.book_deltas,
                meta.snapshots,
                meta.mean_spread_bps,
                meta.median_spread_bps,
                meta.realized_vol_ann_pct,
                maker_bps,
                taker_bps,
                md_latency_us,
                order_latency_us
            );
            for rep in &reports {
                println!(
                    "\n[{}] fills={} maker={:.1}% gross=${:+.2} fees=${:.2} net=${:+.2}",
                    rep.label,
                    rep.stats.fills,
                    rep.stats.maker_pct,
                    rep.stats.gross_pnl_usd,
                    rep.stats.fees_usd,
                    rep.stats.net_pnl_usd
                );
                print_markout_bucket("All", &rep.markout.all);
                print_markout_bucket("Maker", &rep.markout.maker);
                print_markout_bucket("Taker", &rep.markout.taker);
            }
        }
        Command::LatencyDecay {
            input,
            latencies_us,
            maker_bps,
            taker_bps,
            strategy,
            price_decimals,
            qty_decimals,
        } => {
            let reader = RkyvZstdReader::open(&input).expect("open capture");
            let events: Vec<_> = reader.collect::<Result<Vec<_>, _>>().expect("decode capture");
            let strategies = parse_strategy_filter(&strategy);
            let lats = parse_latencies_us(&latencies_us);
            let base_cfg = ResearchConfig {
                fees: FeeModel {
                    maker_bps,
                    taker_bps,
                },
                price_decimals,
                qty_decimals,
                ..ResearchConfig::default()
            };
            let series = run_latency_decay_sweep(&events, &strategies, &lats, &base_cfg);
            println!(
                "events={} fees={:.1}/{:.1}bp latencies_us={:?}",
                events.len(),
                maker_bps,
                taker_bps,
                lats
            );
            for s in &series {
                println!("\n[{}]", s.label);
                println!(
                    "{:>12} | {:>5} | {:>6} | {:>9} | {:>9} | {:>15} | {:>15} | {:>6} | {:>6} | {:>8}",
                    "Latency (µs)",
                    "Fills",
                    "Maker%",
                    "Gross PnL",
                    "Net PnL",
                    "Spread Cap (bp)",
                    "AdvSel +1s (bp)",
                    "IC",
                    "NW t",
                    "SR(1D)"
                );
                println!("{}", "-".repeat(118));
                for row in &s.rows {
                    let adv = row
                        .adv_sel_1s_bps
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    let ic = row
                        .ic
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    let nw = row
                        .nw_t
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    let sr = row
                        .sr_1d
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    println!(
                        "{:>12} | {:>5} | {:>5.1}% | {:>+9.2} | {:>+9.2} | {:>+15.2} | {:>15} | {:>6} | {:>6} | {:>8}",
                        row.latency_us,
                        row.fills,
                        row.maker_pct,
                        clean_zero(row.gross_pnl_usd),
                        clean_zero(row.net_pnl_usd),
                        clean_zero(row.spread_capture_bps),
                        adv,
                        ic,
                        nw,
                        sr
                    );
                }
            }
        }
        Command::Sweep {
            input,
            inputs,
            strategy,
            blocks,
            embargo_events,
            purge_bars,
            purge_ms,
            maker_bps,
            taker_bps,
            price_decimals,
            qty_decimals,
            md_latency_us,
            order_latency_us,
        } => {
            if blocks < 4 || !blocks.is_multiple_of(2) {
                eprintln!("error: --blocks must be an even integer >= 4 (got {blocks})");
                std::process::exit(2);
            }
            let paths: Vec<PathBuf> = if let Some(spec) = inputs {
                spec.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect()
            } else if let Some(p) = input {
                vec![p]
            } else {
                eprintln!("error: provide either <input.lobe> or --inputs cap1.lobe,cap2.lobe");
                std::process::exit(2);
            };
            if paths.is_empty() {
                eprintln!("error: no input captures specified");
                std::process::exit(2);
            }
            let streams: Vec<Vec<_>> = paths
                .iter()
                .map(|p| {
                    let reader = RkyvZstdReader::open(p).expect("open capture");
                    reader.collect::<Result<Vec<_>, _>>().expect("decode capture")
                })
                .collect();
            let total_events: usize = streams.iter().map(Vec::len).sum();
            let target = parse_sweep_target(&strategy);
            let research_cfg = ResearchConfig {
                fees: FeeModel {
                    maker_bps,
                    taker_bps,
                },
                price_decimals,
                qty_decimals,
                md_latency_ns: md_latency_us.saturating_mul(1_000),
                order_latency_ns: order_latency_us.saturating_mul(1_000),
                ..ResearchConfig::default()
            };
            let split_cfg = SplitConfig {
                n_blocks: blocks,
                purge_bars,
                purge_ns: purge_ms.saturating_mul(1_000_000),
                embargo_events,
            };
            let (rep, loro_opt, per_trial_loro) = if streams.len() == 1 {
                let r = run_parameter_sweep(&streams[0], target, &research_cfg, split_cfg);
                let n = r.k_trials;
                (r, None, vec![None; n])
            } else {
                let refs: Vec<&[_]> = streams.iter().map(Vec::as_slice).collect();
                let mr = run_multi_regime_sweep(&refs, target, &research_cfg, split_cfg);
                println!(
                    "regimes={} bars_per_regime={:?} loro_sel_OOS_SR={}",
                    mr.n_regimes,
                    mr.regime_bar_counts,
                    mr.loro_selected_oos_sr
                        .map(|v| format!("{:+.3}", clean_zero_3(v)))
                        .unwrap_or_else(|| "n/a".to_owned())
                );
                (mr.sweep, mr.loro_selected_oos_sr, mr.per_trial_loro_oos_sr)
            };
            let _ = loro_opt;
            let c = &rep.cscv;
            println!(
                "events={} strategy={} K={} S={} splits={}/{} purge_bars={} purge_ms={} embargo_events={} fees={:.1}/{:.1}bp lat={}/{}us",
                total_events,
                strategy,
                rep.k_trials,
                c.n_blocks,
                c.valid_splits,
                c.n_splits,
                purge_bars,
                purge_ms,
                embargo_events,
                maker_bps,
                taker_bps,
                md_latency_us,
                order_latency_us
            );
            let wf_sel = c
                .wf_selected_oos_sr
                .map(|v| format!("{:+.3}", clean_zero_3(v)))
                .unwrap_or_else(|| "n/a".to_owned());
            if c.valid_splits == 0 {
                println!(
                    "V[SR]={:.6} SR_0(K)={:+.4} PBO=n/a P(OOS<0)=n/a med_logit=n/a med_IS_SR=n/a med_OOS_SR=n/a med_deg=n/a wf_sel_OOS_SR={wf_sel}",
                    rep.dsr.sr_var,
                    clean_zero_4(rep.dsr.sr_benchmark),
                );
            } else {
                println!(
                    "V[SR]={:.6} SR_0(K)={:+.4} PBO={:.1}% P(OOS<0)={:.1}% med_logit={:+.3} med_IS_SR={:+.3} med_OOS_SR={:+.3} med_deg={:+.3} wf_sel_OOS_SR={wf_sel}",
                    rep.dsr.sr_var,
                    clean_zero_4(rep.dsr.sr_benchmark),
                    c.pbo * 100.0,
                    c.prob_oos_loss * 100.0,
                    clean_zero_3(c.median_logit),
                    clean_zero_3(c.median_is_sr),
                    clean_zero_3(c.median_oos_sr),
                    clean_zero_3(c.median_sr_degradation)
                );
            }
            println!(
                "\n{:>4} | {:<32} | {:>5} | {:>9} | {:>7} | {:>7} | {:>7} | {:>7} | {:>6} | {:>7}",
                "Rank",
                "Config",
                "Fills",
                "Net PnL",
                "IS SR",
                "OOS SR",
                "WF OOS",
                "LORO",
                "NW t",
                "DSR(K)"
            );
            println!("{}", "-".repeat(124));
            for (rank, t) in rep.ranked_trials.iter().take(5).enumerate() {
                let oos = if c.valid_splits == 0 {
                    "n/a".to_owned()
                } else {
                    format!("{:+.3}", clean_zero_3(t.cscv_oos_sr))
                };
                let wf = t
                    .wf_oos_sr
                    .map(|v| format!("{:+.3}", clean_zero_3(v)))
                    .unwrap_or_else(|| "n/a".to_owned());
                let loro = per_trial_loro[t.grid_idx]
                    .map(|v| format!("{:+.3}", clean_zero_3(v)))
                    .unwrap_or_else(|| "n/a".to_owned());
                let nw = t
                    .nw_t
                    .map(|v| format!("{:+.2}", clean_zero(v)))
                    .unwrap_or_else(|| "n/a".to_owned());
                println!(
                    "{:>4} | {:<32} | {:>5} | {:>+9.2} | {:>+7.3} | {:>7} | {:>7} | {:>7} | {:>6} | {:>6.1}%",
                    rank + 1,
                    t.label,
                    t.fills,
                    clean_zero(t.net_pnl_usd),
                    clean_zero_3(t.is_sr_bar),
                    oos,
                    wf,
                    loro,
                    nw,
                    t.dsr_k * 100.0
                );
            }
        }
        Command::SignalIc {
            input,
            lambda,
            price_decimals,
            qty_decimals,
        } => {
            let reader = RkyvZstdReader::open(&input).expect("open capture");
            let events: Vec<_> = reader.collect::<Result<Vec<_>, _>>().expect("decode capture");
            let cfg = ResearchConfig {
                price_decimals,
                qty_decimals,
                ..ResearchConfig::default()
            };
            let rep = compare_l1_vs_l5_ofi(&events, &cfg, lambda);
            println!("events={} lambda={:.3}", events.len(), rep.lambda);
            println!(
                "{:>8} | {:>9} | {:>9} | {:>9} | {:>9} | {:>9} | {:>9}",
                "Horizon", "L1 n", "L1 IC", "L1 ICIR", "L5 n", "L5 IC", "L5 ICIR"
            );
            println!("{}", "-".repeat(78));
            for (h, label) in DEFAULT_MARKOUT_LABELS.iter().enumerate() {
                let s1 = &rep.l1_horizons[h];
                let s5 = &rep.l5_horizons[h];
                let f = |o: Option<f64>| {
                    o.map(|v| format!("{:+.3}", clean_zero_3(v)))
                        .unwrap_or_else(|| "n/a".to_owned())
                };
                println!(
                    "{:>8} | {:>9} | {:>9} | {:>9} | {:>9} | {:>9} | {:>9}",
                    label,
                    s1.samples,
                    f(s1.ic),
                    f(s1.icir),
                    s5.samples,
                    f(s5.ic),
                    f(s5.icir)
                );
            }
        }
        Command::FeeSweep {
            input,
            maker_bps_grid,
            taker_bps,
            strategy,
            price_decimals,
            qty_decimals,
            md_latency_us,
            order_latency_us,
        } => {
            let reader = RkyvZstdReader::open(&input).expect("open capture");
            let events: Vec<_> = reader.collect::<Result<Vec<_>, _>>().expect("decode capture");
            let strategies = parse_strategy_filter(&strategy);
            let grid = parse_f64_grid(&maker_bps_grid, "--maker-bps-grid");
            let base_cfg = ResearchConfig {
                fees: FeeModel {
                    maker_bps: 0.0,
                    taker_bps,
                },
                price_decimals,
                qty_decimals,
                md_latency_ns: md_latency_us.saturating_mul(1_000),
                order_latency_ns: order_latency_us.saturating_mul(1_000),
                ..ResearchConfig::default()
            };
            let series = run_fee_sweep(&events, &strategies, &grid, taker_bps, &base_cfg);
            println!(
                "events={} taker_bps={:.2}bp md_lat={}us ord_lat={}us maker_bps_grid={:?}",
                events.len(),
                taker_bps,
                md_latency_us,
                order_latency_us,
                grid
            );
            for s in &series {
                println!("\n[{}]", s.label);
                println!(
                    "{:>14} | {:>5} | {:>6} | {:>10} | {:>10} | {:>15} | {:>18} | {:>15} | {:>18} | {:>8}",
                    "Maker Fee (bp)",
                    "Fills",
                    "Maker%",
                    "Gross PnL",
                    "Net PnL",
                    "Spread Cap (bp)",
                    "AdvSel +100ms (bp)",
                    "AdvSel +1s (bp)",
                    "Net Markout +1s bp",
                    "SR(1D)"
                );
                println!("{}", "-".repeat(142));
                for row in &s.rows {
                    let a100 = row
                        .adv_sel_100ms_bps
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    let a1s = row
                        .adv_sel_1s_bps
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    let nm1s = row
                        .net_markout_1s_bps
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    let sr = row
                        .sr_1d
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    println!(
                        "{:>+14.2} | {:>5} | {:>5.1}% | {:>+10.2} | {:>+10.2} | {:>+15.2} | {:>18} | {:>15} | {:>18} | {:>8}",
                        clean_zero(row.maker_bps),
                        row.fills,
                        row.maker_pct,
                        clean_zero(row.gross_pnl_usd),
                        clean_zero(row.net_pnl_usd),
                        clean_zero(row.spread_capture_bps),
                        a100,
                        a1s,
                        nm1s,
                        sr
                    );
                }
            }
        }
        Command::RecordDual {
            binance_symbol,
            hl_symbol,
            price_decimals,
            qty_decimals,
            out,
            seconds,
        } => {
            let bn_spec = InstrumentSpec::new(SymbolId(1), &binance_symbol, price_decimals, qty_decimals);
            let hl_spec = InstrumentSpec::new(SymbolId(1), &hl_symbol, price_decimals, qty_decimals);
            let (mut bn_tx, bn_rx) = lob_book::event_channel(16_384);
            let (mut hl_tx, hl_rx) = lob_book::event_channel(8_192);
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bn_eng = Arc::clone(&stop);
            let stop_hl_eng = Arc::clone(&stop);
            let stop_bn_feed = Arc::clone(&stop);
            let stop_hl_feed = Arc::clone(&stop);
            let stop_timer = Arc::clone(&stop);

            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(seconds)).await;
                stop_timer.store(true, Ordering::Release);
            });

            let bn_engine = thread::spawn(move || {
                let mut consumer = FeedEngineConsumer::new(FlatBook::<5>::with_window(32_768), bn_rx);
                let mut idle_spins = 0u32;
                while !stop_bn_eng.load(Ordering::Acquire) || !consumer.is_empty() {
                    if consumer.poll_batch() == 0 {
                        poll_backoff(&mut idle_spins);
                    } else {
                        idle_spins = 0;
                    }
                }
                consumer.stats()
            });
            let hl_engine = thread::spawn(move || {
                let mut consumer = FeedEngineConsumer::new(FlatBook::<5>::with_window(32_768), hl_rx);
                let mut idle_spins = 0u32;
                while !stop_hl_eng.load(Ordering::Acquire) || !consumer.is_empty() {
                    if consumer.poll_batch() == 0 {
                        poll_backoff(&mut idle_spins);
                    } else {
                        idle_spins = 0;
                    }
                }
                consumer.stats()
            });

            let shared = Arc::new(Mutex::new(
                RkyvZstdRecorder::create(&out).expect("failed to create dual output file"),
            ));
            let mut bn_rec = SharedRecorder(Arc::clone(&shared));
            let mut hl_rec = SharedRecorder(Arc::clone(&shared));
            let bn_ad = BinanceUsdmAdapter::new(bn_spec);
            let hl_ad = HyperliquidAdapter::new(hl_spec);

            let (bn_res, hl_res) = tokio::join!(
                run_binance_feed(&bn_ad, &mut bn_tx, &mut bn_rec, stop_bn_feed),
                run_hyperliquid_feed(&hl_ad, &mut hl_tx, &mut hl_rec, stop_hl_feed)
            );
            let bn_stats = bn_res.expect("binance feed error");
            let hl_stats = hl_res.expect("hyperliquid feed error");
            let bn_eng = bn_engine.join().unwrap();
            let hl_eng = hl_engine.join().unwrap();
            drop(bn_rec);
            drop(hl_rec);
            let rec = Arc::try_unwrap(shared)
                .ok()
                .expect("shared recorder still referenced")
                .into_inner()
                .expect("recorder mutex poisoned");
            let written = rec.finish().expect("failed to flush dual replay file");
            println!(
                "recorded={written} bn_frames={} bn_resyncs={} bn_events={} hl_frames={} hl_resyncs={} hl_events={}",
                bn_stats.ws_frames,
                bn_stats.resyncs,
                bn_eng.events_processed,
                hl_stats.ws_frames,
                hl_stats.resyncs,
                hl_eng.events_processed
            );
        }
        Command::LeadLag {
            input,
            price_decimals,
            qty_decimals,
        } => {
            let reader = RkyvZstdReader::open(&input).expect("open capture");
            let events: Vec<_> = reader.collect::<Result<Vec<_>, _>>().expect("decode capture");
            let cfg = ResearchConfig {
                price_decimals,
                qty_decimals,
                ..ResearchConfig::default()
            };
            let rep = analyze_cross_venue_lead_lag(&events, &cfg);
            println!(
                "events={} bn_events={} hl_events={} duration={:.2}s basis_bps={:+.3}/{:+.3} (mean/med)",
                rep.total_events,
                rep.binance_events,
                rep.hyperliquid_events,
                rep.duration_s,
                clean_zero_3(rep.mean_basis_bps),
                clean_zero_3(rep.median_basis_bps)
            );
            print_lead_lag_dir("Binance -> Hyperliquid", &rep.bn_to_hl);
            print_lead_lag_dir("Hyperliquid -> Binance", &rep.hl_to_bn);
        }
        Command::CrossVenueEval {
            input,
            laggard,
            maker_bps,
            taker_bps,
            price_decimals,
            qty_decimals,
            latencies_us,
            maker_bps_grid,
            sweep,
            blocks,
            embargo_events,
        } => {
            let (laggard_venue, leader_venue) = match laggard.to_ascii_lowercase().as_str() {
                "hyperliquid" | "hl" => (Venue::Hyperliquid, Venue::BinanceUsdm),
                "binance" | "bn" => (Venue::BinanceUsdm, Venue::Hyperliquid),
                other => {
                    eprintln!("error: unknown --laggard '{other}' (expected hyperliquid|binance)");
                    std::process::exit(2);
                }
            };
            let reader = RkyvZstdReader::open(&input).expect("open capture");
            let events: Vec<_> = reader.collect::<Result<Vec<_>, _>>().expect("decode capture");
            let lats = parse_latencies_us(&latencies_us);
            let fee_grid = parse_f64_grid(&maker_bps_grid, "--maker-bps-grid");
            let base_cfg = ResearchConfig {
                fees: FeeModel {
                    maker_bps,
                    taker_bps,
                },
                price_decimals,
                qty_decimals,
                ..ResearchConfig::default()
            };
            let params = CrossVenueMmParams::default();

            let single = run_single_venue_on_laggard(&events, laggard_venue, leader_venue, &base_cfg);
            let cross = run_cross_venue_strategy(&events, laggard_venue, leader_venue, params, &base_cfg);
            println!(
                "events={} laggard={laggard_venue:?} leader={leader_venue:?} fees={:.1}/{:.1}bp",
                events.len(),
                maker_bps,
                taker_bps
            );
            for rep in [&single, &cross] {
                println!(
                    "\n[{}] fills={} maker={:.1}% gross=${:+.2} fees=${:.2} net=${:+.2}",
                    rep.label,
                    rep.stats.fills,
                    rep.stats.maker_pct,
                    clean_zero(rep.stats.gross_pnl_usd),
                    rep.stats.fees_usd,
                    clean_zero(rep.stats.net_pnl_usd)
                );
                print_markout_bucket("All", &rep.markout.all);
                print_markout_bucket("Maker", &rep.markout.maker);
                print_markout_bucket("Taker", &rep.markout.taker);
            }

            let (ld_single, ld_cross) = run_cross_venue_latency_decay(
                &events,
                laggard_venue,
                leader_venue,
                params,
                &lats,
                &base_cfg,
            );
            for s in [&ld_single, &ld_cross] {
                println!("\n[Latency Decay: {}]", s.label);
                println!(
                    "{:>12} | {:>5} | {:>6} | {:>9} | {:>9} | {:>15} | {:>15} | {:>6} | {:>6} | {:>8}",
                    "Latency (µs)",
                    "Fills",
                    "Maker%",
                    "Gross PnL",
                    "Net PnL",
                    "Spread Cap (bp)",
                    "AdvSel +1s (bp)",
                    "IC",
                    "NW t",
                    "SR(1D)"
                );
                println!("{}", "-".repeat(118));
                for row in &s.rows {
                    let adv = row
                        .adv_sel_1s_bps
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    let ic = row
                        .ic
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    let nw = row
                        .nw_t
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    let sr = row
                        .sr_1d
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    println!(
                        "{:>12} | {:>5} | {:>5.1}% | {:>+9.2} | {:>+9.2} | {:>+15.2} | {:>15} | {:>6} | {:>6} | {:>8}",
                        row.latency_us,
                        row.fills,
                        row.maker_pct,
                        clean_zero(row.gross_pnl_usd),
                        clean_zero(row.net_pnl_usd),
                        clean_zero(row.spread_capture_bps),
                        adv,
                        ic,
                        nw,
                        sr
                    );
                }
            }

            let (fs_single, fs_cross) = run_cross_venue_fee_sweep(
                &events,
                laggard_venue,
                leader_venue,
                params,
                &fee_grid,
                taker_bps,
                &base_cfg,
            );
            for s in [&fs_single, &fs_cross] {
                println!("\n[Fee Sweep: {}]", s.label);
                println!(
                    "{:>14} | {:>5} | {:>6} | {:>10} | {:>10} | {:>15} | {:>18} | {:>15} | {:>18} | {:>8}",
                    "Maker Fee (bp)",
                    "Fills",
                    "Maker%",
                    "Gross PnL",
                    "Net PnL",
                    "Spread Cap (bp)",
                    "AdvSel +100ms (bp)",
                    "AdvSel +1s (bp)",
                    "Net Markout +1s bp",
                    "SR(1D)"
                );
                println!("{}", "-".repeat(142));
                for row in &s.rows {
                    let a100 = row
                        .adv_sel_100ms_bps
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    let a1s = row
                        .adv_sel_1s_bps
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    let nm1s = row
                        .net_markout_1s_bps
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    let sr = row
                        .sr_1d
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    println!(
                        "{:>+14.2} | {:>5} | {:>5.1}% | {:>+10.2} | {:>+10.2} | {:>+15.2} | {:>18} | {:>15} | {:>18} | {:>8}",
                        clean_zero(row.maker_bps),
                        row.fills,
                        row.maker_pct,
                        clean_zero(row.gross_pnl_usd),
                        clean_zero(row.net_pnl_usd),
                        clean_zero(row.spread_capture_bps),
                        a100,
                        a1s,
                        nm1s,
                        sr
                    );
                }
            }

            if sweep {
                if blocks < 4 || !blocks.is_multiple_of(2) {
                    eprintln!("error: --blocks must be an even integer >= 4 (got {blocks})");
                    std::process::exit(2);
                }
                let split_cfg = SplitConfig {
                    n_blocks: blocks,
                    purge_bars: 10,
                    purge_ns: 0,
                    embargo_events,
                };
                let rep = run_cross_venue_sweep(
                    &events,
                    laggard_venue,
                    leader_venue,
                    &base_cfg,
                    split_cfg,
                );
                let c = &rep.cscv;
                println!(
                    "\n[Cross-Venue Sweep] K={} S={} splits={}/{} V[SR]={:.6} SR_0(K)={:+.4} PBO={:.1}% P(OOS<0)={:.1}% med_IS={:+.3} med_OOS={:+.3}",
                    rep.k_trials,
                    c.n_blocks,
                    c.valid_splits,
                    c.n_splits,
                    rep.dsr.sr_var,
                    clean_zero_4(rep.dsr.sr_benchmark),
                    c.pbo * 100.0,
                    c.prob_oos_loss * 100.0,
                    clean_zero_3(c.median_is_sr),
                    clean_zero_3(c.median_oos_sr)
                );
                println!(
                    "{:>4} | {:<32} | {:>5} | {:>9} | {:>7} | {:>7} | {:>7} | {:>6} | {:>7}",
                    "Rank", "Config", "Fills", "Net PnL", "IS SR", "OOS SR", "WF OOS", "NW t", "DSR(K)"
                );
                println!("{}", "-".repeat(114));
                for (rank, t) in rep.ranked_trials.iter().take(5).enumerate() {
                    let oos = if c.valid_splits == 0 {
                        "n/a".to_owned()
                    } else {
                        format!("{:+.3}", clean_zero_3(t.cscv_oos_sr))
                    };
                    let wf = t
                        .wf_oos_sr
                        .map(|v| format!("{:+.3}", clean_zero_3(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    let nw = t
                        .nw_t
                        .map(|v| format!("{:+.2}", clean_zero(v)))
                        .unwrap_or_else(|| "n/a".to_owned());
                    println!(
                        "{:>4} | {:<32} | {:>5} | {:>+9.2} | {:>+7.3} | {:>7} | {:>7} | {:>6} | {:>6.1}%",
                        rank + 1,
                        t.label,
                        t.fills,
                        clean_zero(t.net_pnl_usd),
                        clean_zero_3(t.is_sr_bar),
                        oos,
                        wf,
                        nw,
                        t.dsr_k * 100.0
                    );
                }
            }
        }
    }
}
