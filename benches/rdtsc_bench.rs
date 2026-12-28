use hdrhistogram::Histogram;
use lob_engine::book::{FlatBook, L2Book, L3Book, OrderId};
use lob_engine::core::{Price, Qty, Side, SymbolId};
use lob_engine::oms::{ClOrdId, KillSwitch, Oms, OrderRequest, RiskConfig};
use std::hint::black_box;
use std::time::Instant;

const MID: i64 = 100_000;
const WARMUP: usize = 20_000;
const SAMPLES: usize = 200_000;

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

#[cfg(target_arch = "x86_64")]
#[inline]
fn read_ts() -> u64 {
    unsafe {
        core::arch::x86_64::_mm_lfence();
        core::arch::x86_64::_rdtsc()
    }
}

#[cfg(target_arch = "x86_64")]
fn calibrate_ns_per_cycle() -> f64 {
    let t0 = Instant::now();
    let c0 = read_ts();
    while t0.elapsed() < std::time::Duration::from_millis(50) {
        std::hint::spin_loop();
    }
    let elapsed_ns = t0.elapsed().as_nanos() as f64;
    let cycles = (read_ts().saturating_sub(c0)).max(1) as f64;
    elapsed_ns / cycles
}

fn measure_single_op<F: FnMut(usize)>(mut f: F) -> Histogram<u64> {
    for i in 0..WARMUP {
        f(i);
    }
    let mut hist = Histogram::<u64>::new_with_bounds(1, 60_000_000_000, 3).unwrap();

    #[cfg(target_arch = "x86_64")]
    let ns_per_cycle = calibrate_ns_per_cycle();

    for i in WARMUP..(WARMUP + SAMPLES) {
        #[cfg(target_arch = "x86_64")]
        let ns = {
            let c0 = read_ts();
            f(i);
            let c1 = read_ts();
            ((c1.saturating_sub(c0) as f64) * ns_per_cycle) as u64
        };
        #[cfg(not(target_arch = "x86_64"))]
        let ns = {
            let t0 = Instant::now();
            f(i);
            t0.elapsed().as_nanos() as u64
        };
        hist.record(ns.max(1)).unwrap();
    }
    hist
}

fn print_row(label: &str, h: &Histogram<u64>) {
    println!(
        "| {:<36} | {:>7} | {:>7} | {:>8} | {:>9} | {:>8} |",
        label,
        h.value_at_quantile(0.50),
        h.value_at_quantile(0.99),
        h.value_at_quantile(0.999),
        h.value_at_quantile(0.9999),
        h.max()
    );
}

fn main() {
    let mut rng = SplitMix64(0x1337_C0DE_5678_9ABC);
    let deltas: Vec<(Side, Price, Qty)> = (0..(WARMUP + SAMPLES))
        .map(|_| {
            let r = rng.next_u64();
            let side = if (r & 1) == 0 { Side::Bid } else { Side::Ask };
            let off = 1 + ((r >> 1) % 25) as i64;
            let px = match side {
                Side::Bid => Price(MID - off),
                Side::Ask => Price(MID + off),
            };
            let qty = if (r >> 16).is_multiple_of(3) {
                Qty::ZERO
            } else {
                Qty(1 + ((r >> 24) % 500) as i64)
            };
            (side, px, qty)
        })
        .collect();

    // 1. FlatBook::apply_delta
    let mut flat = FlatBook::<5>::with_window(32_768);
    let bids: Vec<_> = (1..=500i64).map(|i| (Price(MID - i), Qty(100 + i))).collect();
    let asks: Vec<_> = (1..=500i64).map(|i| (Price(MID + i), Qty(100 + i))).collect();
    flat.apply_snapshot(&bids, &asks, 1).unwrap();
    let h_flat = measure_single_op(|i| {
        let (s, p, q) = deltas[i];
        black_box(flat.apply_delta(s, p, q)).unwrap();
    });

    // 2. L3Book add + cancel pair
    let mut l3 = L3Book::with_capacity_and_window(16_384, 32_768);
    for i in 1..=200i64 {
        l3.add_order(OrderId(i as u64), Side::Bid, Price(MID - i), Qty(100))
            .unwrap();
        l3.add_order(OrderId(1_000 + i as u64), Side::Ask, Price(MID + i), Qty(100))
            .unwrap();
    }
    let mut next_oid = 10_000u64;
    let h_l3 = measure_single_op(|i| {
        let oid = OrderId(next_oid);
        next_oid += 1;
        let off = 1 + (i % 25) as i64;
        black_box(l3.add_order(oid, Side::Bid, Price(MID - off), Qty(50))).unwrap();
        black_box(l3.cancel_order(oid)).unwrap();
    });

    // 3. RiskGate + OMS submit/ack/cancel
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
    let h_oms = measure_single_op(|i| {
        let seq = (i as u64) + 1;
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
    });

    #[cfg(target_arch = "x86_64")]
    println!("# Single-Op Hardware Latency (x86_64 lfence+rdtsc, ns/op)");
    #[cfg(not(target_arch = "x86_64"))]
    println!(
        "# Single-Op Latency (non-x86_64 Instant fallback, ns/op)\n\
         Note: macOS arm64 Instant uses 24 MHz cntvct_el0 (41.67 ns tick quantization). \
         Run on bare-metal Linux x86_64 with isolcpus for sub-10 ns rdtsc histograms."
    );
    println!();
    println!(
        "| Single-Op Workload                   |  p50 ns |  p99 ns | p99.9 ns | p99.99 ns |   max ns |"
    );
    println!(
        "| ------------------------------------ | -------:| -------:| --------:| ---------:| --------:|"
    );
    print_row("FlatBook::apply_delta", &h_flat);
    print_row("L3Book add_order + cancel_order", &h_l3);
    print_row("RiskGate + OMS submit/ack/cancel", &h_oms);
}
