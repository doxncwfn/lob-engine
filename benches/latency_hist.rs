use hdrhistogram::Histogram;
use lob_engine::book::{BTreeBook, FlatBook, L2Book};
use lob_engine::core::{Price, Qty, Side};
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

fn gen_churn_deltas(seed: u64, n: usize) -> Vec<(Side, Price, Qty)> {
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

type DepthBatch = (Vec<(Price, Qty)>, Vec<(Price, Qty)>);

fn gen_batches(seed: u64, count: usize) -> Vec<DepthBatch> {
    let mut rng = SplitMix64(seed);
    (0..count)
        .map(|_| {
            let mut bids = Vec::with_capacity(10);
            let mut asks = Vec::with_capacity(10);
            for _ in 0..10 {
                let r = rng.next_u64();
                let off = 1 + (r % 40) as i64;
                let qty = if (r >> 16).is_multiple_of(4) {
                    Qty::ZERO
                } else {
                    Qty(1 + ((r >> 24) % 500) as i64)
                };
                bids.push((Price(MID - off), qty));
            }
            for _ in 0..10 {
                let r = rng.next_u64();
                let off = 1 + (r % 40) as i64;
                let qty = if (r >> 16).is_multiple_of(4) {
                    Qty::ZERO
                } else {
                    Qty(1 + ((r >> 24) % 500) as i64)
                };
                asks.push((Price(MID + off), qty));
            }
            (bids, asks)
        })
        .collect()
}

fn measure_delta_per_op<B: L2Book>(
    book: &mut B,
    deltas: &[(Side, Price, Qty)],
) -> Histogram<u64> {
    seed_book(book);
    for &(s, p, q) in &deltas[..WARMUP] {
        black_box(book.apply_delta(s, p, q)).unwrap();
    }
    let mut hist = Histogram::<u64>::new_with_bounds(1, 60_000_000_000, 3).unwrap();
    for &(s, p, q) in &deltas[WARMUP..WARMUP + SAMPLES] {
        let t0 = Instant::now();
        let res = book.apply_delta(s, p, q);
        black_box(res).unwrap();
        let ns = t0.elapsed().as_nanos() as u64;
        hist.record(ns.max(1)).unwrap();
    }
    hist
}

/// Measures amortized ns/op across `BATCH_OPS` consecutive operations to reduce
/// hardware timer quantization (`cntvct_el0` on Apple Silicon = 41.67 ns/tick).
fn measure_delta_batched<B: L2Book>(
    book: &mut B,
    deltas: &[(Side, Price, Qty)],
) -> Histogram<u64> {
    seed_book(book);
    for &(s, p, q) in &deltas[..WARMUP] {
        black_box(book.apply_delta(s, p, q)).unwrap();
    }
    let mut hist = Histogram::<u64>::new_with_bounds(1, 60_000_000_000, 3).unwrap();
    for chunk in deltas[WARMUP..WARMUP + SAMPLES]
        .as_chunks::<BATCH_OPS>()
        .0
    {
        let t0 = Instant::now();
        for &(s, p, q) in chunk {
            black_box(book.apply_delta(s, p, q)).unwrap();
        }
        let ns_per_op = (t0.elapsed().as_nanos() / BATCH_OPS as u128) as u64;
        hist.record(ns_per_op.max(1)).unwrap();
    }
    hist
}

fn measure_batch20_per_op<B: L2Book>(book: &mut B, batches: &[DepthBatch]) -> Histogram<u64> {
    seed_book(book);
    for i in 0..WARMUP {
        let (b, a) = &batches[i % batches.len()];
        black_box(book.apply_batch(b, a)).unwrap();
    }
    let mut hist = Histogram::<u64>::new_with_bounds(1, 60_000_000_000, 3).unwrap();
    for i in 0..SAMPLES {
        let (b, a) = &batches[(WARMUP + i) % batches.len()];
        let t0 = Instant::now();
        let res = book.apply_batch(b, a);
        black_box(res).unwrap();
        let ns = t0.elapsed().as_nanos() as u64;
        hist.record(ns.max(1)).unwrap();
    }
    hist
}

fn print_row(label: &str, h: &Histogram<u64>) {
    println!(
        "| {:<30} | {:>8} | {:>8} | {:>8} | {:>10} |",
        label,
        h.value_at_quantile(0.50),
        h.value_at_quantile(0.99),
        h.value_at_quantile(0.999),
        h.max()
    );
}

fn main() {
    let deltas = gen_churn_deltas(0x5555_6666_7777_8888, WARMUP + SAMPLES);
    let batches = gen_batches(0x9999_AAAA_BBBB_CCCC, 4096);

    let mut bt = BTreeBook::<5>::new();
    let mut flat = FlatBook::<5>::with_window(32_768);

    let bt_delta_single = measure_delta_per_op(&mut bt, &deltas);
    bt.clear();
    let flat_delta_single = measure_delta_per_op(&mut flat, &deltas);
    flat.clear();

    let bt_delta_batched = measure_delta_batched(&mut bt, &deltas);
    bt.clear();
    let flat_delta_batched = measure_delta_batched(&mut flat, &deltas);
    flat.clear();

    let bt_batch20 = measure_batch20_per_op(&mut bt, &batches);
    bt.clear();
    let flat_batch20 = measure_batch20_per_op(&mut flat, &batches);

    println!("# HdrHistogram Internal Engine Latency (ns/op)");
    println!(
        "Note: macOS arm64 Instant uses 24 MHz cntvct_el0 (41.67 ns quantization); \
         batched rows amortize timer overhead across {BATCH_OPS} ops."
    );
    println!();
    println!("| Workload                       |   p50 ns |   p99 ns | p99.9 ns |     max ns |");
    println!("| ------------------------------ | --------:| --------:| --------:| ----------:|");
    print_row("delta_churn per-op BTreeBook", &bt_delta_single);
    print_row("delta_churn per-op FlatBook", &flat_delta_single);
    print_row("delta_churn 64-op BTreeBook", &bt_delta_batched);
    print_row("delta_churn 64-op FlatBook", &flat_delta_batched);
    print_row("apply_batch_20 BTreeBook", &bt_batch20);
    print_row("apply_batch_20 FlatBook", &flat_batch20);
}
