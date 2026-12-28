use hdrhistogram::Histogram;
use lob_engine::book::{BTreeBook, FlatBook, L2Book};
use lob_engine::core::{Price, Qty, Side, SymbolId};
use lob_engine::oms::{ClOrdId, KillSwitch, Oms, OrderRequest, RiskConfig};
use std::hint::black_box;
use std::time::Instant;

const MID: i64 = 100_000;
const DEPTH: i64 = 500;
const WARMUP: usize = 20_000;
const SAMPLES: usize = 200_000;
const BATCH_OPS: usize = 64;

struct SplitMix64(u64);

impl SplitMix64 {
    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

fn seed_book<B: L2Book>(book: &mut B) {
    let mut bids = Vec::with_capacity(DEPTH as usize);
    let mut asks = Vec::with_capacity(DEPTH as usize);
    for i in 1..=DEPTH {
        bids.push((Price(MID - i), Qty(100 + i)));
        asks.push((Price(MID + i), Qty(100 + i)));
    }
    book.apply_snapshot(&bids, &asks, 1).unwrap();
}

fn gen_deltas(seed: u64, n: usize) -> Vec<(Side, Price, Qty)> {
    let mut rng = SplitMix64(seed);
    (0..n)
        .map(|_| {
            let r = rng.next_u64();
            let side = if (r & 1) == 0 { Side::Bid } else { Side::Ask };
            let offset = 1 + ((r >> 1) % 25) as i64;
            let price = match side {
                Side::Bid => Price(MID - offset),
                Side::Ask => Price(MID + offset),
            };
            let qty = if (r >> 16).is_multiple_of(3) {
                Qty::ZERO
            } else {
                Qty(1 + ((r >> 24) % 1000) as i64)
            };
            (side, price, qty)
        })
        .collect()
}

fn risk_cfg() -> RiskConfig {
    RiskConfig {
        max_order_qty: 100,
        max_position: 10_000,
        max_order_notional: i128::MAX / 4,
        max_position_notional: i128::MAX / 4,
        max_mid_deviation_bps: 500,
        rate_limit_per_sec: 1_000_000_000,
        rate_limit_burst: 1_000_000,
    }
}

fn measure_risk_oms_batched() -> Histogram<u64> {
    let mut oms = Oms::new(1024, risk_cfg());
    let ks = KillSwitch::new();
    let mut seq = 1u64;
    for _ in 0..WARMUP {
        let req = OrderRequest {
            cl_ord_id: ClOrdId(seq),
            symbol_id: SymbolId(1),
            side: Side::Bid,
            price: Price(MID - 1),
            qty: Qty(1),
        };
        black_box(oms.submit_order(req, Some(MID * 2), &ks, seq * 1_000)).unwrap();
        black_box(oms.on_ack(req.cl_ord_id)).unwrap();
        black_box(oms.on_cancel(req.cl_ord_id)).unwrap();
        seq += 1;
    }
    let mut hist = Histogram::<u64>::new_with_bounds(1, 60_000_000_000, 3).unwrap();
    for _ in 0..(SAMPLES / BATCH_OPS) {
        let t0 = Instant::now();
        for _ in 0..BATCH_OPS {
            let req = OrderRequest {
                cl_ord_id: ClOrdId(seq),
                symbol_id: SymbolId(1),
                side: Side::Bid,
                price: Price(MID - 1),
                qty: Qty(1),
            };
            black_box(oms.submit_order(req, Some(MID * 2), &ks, seq * 1_000)).unwrap();
            black_box(oms.on_ack(req.cl_ord_id)).unwrap();
            black_box(oms.on_cancel(req.cl_ord_id)).unwrap();
            seq += 1;
        }
        let ns_per_op = (t0.elapsed().as_nanos() / BATCH_OPS as u128) as u64;
        hist.record(ns_per_op.max(1)).unwrap();
    }
    hist
}

fn measure_full_t2t_batched<B: L2Book>(
    book: &mut B,
    deltas: &[(Side, Price, Qty)],
) -> Histogram<u64> {
    seed_book(book);
    let mut oms = Oms::new(1024, risk_cfg());
    let ks = KillSwitch::new();
    let mut seq = 1u64;
    for &(s, p, q) in &deltas[..WARMUP] {
        black_box(book.apply_delta(s, p, q)).unwrap();
        let mid_x2 = black_box(book.mid_price_x2());
        let _ = black_box(book.microprice_scaled());
        let _ = black_box(book.top_k_obi_ppm());
        let req = OrderRequest {
            cl_ord_id: ClOrdId(seq),
            symbol_id: SymbolId(1),
            side: Side::Bid,
            price: Price(MID - 1),
            qty: Qty(1),
        };
        black_box(oms.submit_order(req, mid_x2, &ks, seq * 1_000)).unwrap();
        black_box(oms.on_ack(req.cl_ord_id)).unwrap();
        black_box(oms.on_cancel(req.cl_ord_id)).unwrap();
        seq += 1;
    }

    let mut hist = Histogram::<u64>::new_with_bounds(1, 60_000_000_000, 3).unwrap();
    for chunk in deltas[WARMUP..WARMUP + SAMPLES]
        .as_chunks::<BATCH_OPS>()
        .0
    {
        let t0 = Instant::now();
        for &(s, p, q) in chunk {
            black_box(book.apply_delta(s, p, q)).unwrap();
            let mid_x2 = black_box(book.mid_price_x2());
            let _ = black_box(book.microprice_scaled());
            let _ = black_box(book.top_k_obi_ppm());
            let req = OrderRequest {
                cl_ord_id: ClOrdId(seq),
                symbol_id: SymbolId(1),
                side: Side::Bid,
                price: Price(MID - 1),
                qty: Qty(1),
            };
            black_box(oms.submit_order(req, mid_x2, &ks, seq * 1_000)).unwrap();
            black_box(oms.on_ack(req.cl_ord_id)).unwrap();
            black_box(oms.on_cancel(req.cl_ord_id)).unwrap();
            seq += 1;
        }
        let ns_per_op = (t0.elapsed().as_nanos() / BATCH_OPS as u128) as u64;
        hist.record(ns_per_op.max(1)).unwrap();
    }
    hist
}

fn print_row(label: &str, h: &Histogram<u64>) {
    println!(
        "| {:<38} | {:>8} | {:>8} | {:>8} | {:>10} |",
        label,
        h.value_at_quantile(0.50),
        h.value_at_quantile(0.99),
        h.value_at_quantile(0.999),
        h.max()
    );
}

fn main() {
    let deltas = gen_deltas(0xABCD_EF01_2345_6789, WARMUP + SAMPLES);

    let risk_oms = measure_risk_oms_batched();
    let mut bt = BTreeBook::<5>::new();
    let bt_t2t = measure_full_t2t_batched(&mut bt, &deltas);
    let mut flat = FlatBook::<5>::with_window(32_768);
    let flat_t2t = measure_full_t2t_batched(&mut flat, &deltas);

    println!("# Internal Engine Tick-to-Trade Latency (64-op batched, ns/op)");
    println!(
        "Note: Excludes external WS/JSON parse latency (µs–ms). macOS arm64 Instant uses \
         24 MHz cntvct_el0 (41.67 ns quantization)."
    );
    println!();
    println!("| Pipeline                               |   p50 ns |   p99 ns | p99.9 ns |     max ns |");
    println!("| -------------------------------------- | --------:| --------:| --------:| ----------:|");
    print_row("risk_gate + oms submit/ack/cancel", &risk_oms);
    print_row("t2t BTreeBook + metrics + risk + oms", &bt_t2t);
    print_row("t2t FlatBook + metrics + risk + oms", &flat_t2t);
}
