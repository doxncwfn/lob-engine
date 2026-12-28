use clap::{Parser, Subcommand};
use hdrhistogram::Histogram;
use lob_book::{FlatBook, L2Book};
use lob_core::{Price, Qty, Side, SymbolId};
use lob_feed::{
    BinanceUsdmAdapter, FeedEngineConsumer, HyperliquidAdapter, InstrumentSpec, NoopRecorder,
    run_binance_feed, run_hyperliquid_feed,
};
use lob_oms::{ClOrdId, KillSwitch, Oms, OrderRequest, RiskConfig};
use lob_replay::{
    ReplayConfig, ReplayEngine, RkyvZstdReader, RkyvZstdRecorder, SimpleMakerStrategy,
};
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
        #[arg(long, default_value_t = 3)]
        qty_decimals: u8,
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
        #[arg(long, default_value_t = 3)]
        qty_decimals: u8,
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
            out,
            seconds,
            pin_core,
        } => {
            let spec = InstrumentSpec::new(SymbolId(1), &symbol, price_decimals, qty_decimals);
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
            let io_stats = match venue.as_str() {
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
            seconds,
            pin_core,
        } => {
            let spec = InstrumentSpec::new(SymbolId(1), &symbol, price_decimals, qty_decimals);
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
            let io_stats = match venue.as_str() {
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
    }
}
