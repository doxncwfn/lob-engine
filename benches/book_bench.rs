use criterion::{Criterion, black_box, criterion_group, criterion_main};
use lob_engine::book::{BTreeBook, FlatBook, L2Book};
use lob_engine::core::{Price, Qty, Side};

const MID: i64 = 100_000;
const DEPTH: i64 = 500;
const WORKLOAD_LEN: usize = 65_536;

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

fn gen_hot_deltas(seed: u64, n: usize) -> Vec<(Side, Price, Qty)> {
    let mut rng = SplitMix64(seed);
    (0..n)
        .map(|_| {
            let r = rng.next_u64();
            let side = if (r & 1) == 0 { Side::Bid } else { Side::Ask };
            // Update existing levels within top 20 ticks of mid (no inserts/deletes).
            let offset = 1 + ((r >> 1) % 20) as i64;
            let price = match side {
                Side::Bid => Price(MID - offset),
                Side::Ask => Price(MID + offset),
            };
            let qty = Qty(1 + ((r >> 16) % 1000) as i64);
            (side, price, qty)
        })
        .collect()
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
            // ~33% delete rate exercises top-K eviction/refill + bitset / BTreeMap structural updates.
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

fn bench_apply_delta_hot(c: &mut Criterion) {
    let workload = gen_hot_deltas(0x1111_2222_3333_4444, WORKLOAD_LEN);
    let mut bt = BTreeBook::<5>::new();
    let mut flat = FlatBook::<5>::with_window(32_768);
    seed_book(&mut bt);
    seed_book(&mut flat);

    let mut group = c.benchmark_group("apply_delta_hot");
    let mut i = 0usize;
    group.bench_function("BTreeBook", |b| {
        b.iter(|| {
            let (s, p, q) = workload[i & (WORKLOAD_LEN - 1)];
            i = i.wrapping_add(1);
            black_box(bt.apply_delta(s, p, q)).unwrap();
        });
    });
    let mut j = 0usize;
    group.bench_function("FlatBook", |b| {
        b.iter(|| {
            let (s, p, q) = workload[j & (WORKLOAD_LEN - 1)];
            j = j.wrapping_add(1);
            black_box(flat.apply_delta(s, p, q)).unwrap();
        });
    });
    group.finish();
}

fn bench_apply_delta_churn(c: &mut Criterion) {
    let workload = gen_churn_deltas(0x5555_6666_7777_8888, WORKLOAD_LEN);
    let mut bt = BTreeBook::<5>::new();
    let mut flat = FlatBook::<5>::with_window(32_768);
    seed_book(&mut bt);
    seed_book(&mut flat);

    let mut group = c.benchmark_group("apply_delta_churn");
    let mut i = 0usize;
    group.bench_function("BTreeBook", |b| {
        b.iter(|| {
            let (s, p, q) = workload[i & (WORKLOAD_LEN - 1)];
            i = i.wrapping_add(1);
            black_box(bt.apply_delta(s, p, q)).unwrap();
        });
    });
    let mut j = 0usize;
    group.bench_function("FlatBook", |b| {
        b.iter(|| {
            let (s, p, q) = workload[j & (WORKLOAD_LEN - 1)];
            j = j.wrapping_add(1);
            black_box(flat.apply_delta(s, p, q)).unwrap();
        });
    });
    group.finish();
}

fn bench_apply_batch_20(c: &mut Criterion) {
    let batches = gen_batches(0x9999_AAAA_BBBB_CCCC, 4096);
    let mut bt = BTreeBook::<5>::new();
    let mut flat = FlatBook::<5>::with_window(32_768);
    seed_book(&mut bt);
    seed_book(&mut flat);

    let mut group = c.benchmark_group("apply_batch_20");
    let mut i = 0usize;
    group.bench_function("BTreeBook", |b| {
        b.iter(|| {
            let (bids, asks) = &batches[i & 4095];
            i = i.wrapping_add(1);
            black_box(bt.apply_batch(bids, asks)).unwrap();
        });
    });
    let mut j = 0usize;
    group.bench_function("FlatBook", |b| {
        b.iter(|| {
            let (bids, asks) = &batches[j & 4095];
            j = j.wrapping_add(1);
            black_box(flat.apply_batch(bids, asks)).unwrap();
        });
    });
    group.finish();
}

fn bench_metrics_read(c: &mut Criterion) {
    let mut bt = BTreeBook::<5>::new();
    let mut flat = FlatBook::<5>::with_window(32_768);
    seed_book(&mut bt);
    seed_book(&mut flat);

    let mut group = c.benchmark_group("metrics_read");
    group.bench_function("BTreeBook", |b| {
        b.iter(|| {
            let x = (
                bt.best_bid(),
                bt.best_ask(),
                bt.microprice_scaled(),
                bt.top_k_obi_ppm(),
            );
            black_box(x)
        });
    });
    group.bench_function("FlatBook", |b| {
        b.iter(|| {
            let x = (
                flat.best_bid(),
                flat.best_ask(),
                flat.microprice_scaled(),
                flat.top_k_obi_ppm(),
            );
            black_box(x)
        });
    });
    group.finish();
}

criterion_group!(
    benches,
    bench_apply_delta_hot,
    bench_apply_delta_churn,
    bench_apply_batch_20,
    bench_metrics_read
);
criterion_main!(benches);
