use lob_book::{BTreeBook, FlatBook, L2Book, L3Book, OrderId};
use lob_core::{Price, Qty, Side, SymbolId};
use lob_feed::{parse_itch_message, scan_binance_frame};
use lob_oms::{ClOrdId, KillSwitch, Oms, OrderRequest, RiskConfig};

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct WasmBenchResult {
    pub ops: usize,
    pub btree_us: u64,
    pub flat_us: u64,
    pub risk_oms_us: u64,
    pub l3_us: u64,
    pub fast_scan_us: u64,
    pub itch_us: u64,
}

impl WasmBenchResult {
    pub fn btree_ns_per_op(&self) -> u64 {
        (self.btree_us.saturating_mul(1_000)) / (self.ops.max(1) as u64)
    }

    pub fn flat_ns_per_op(&self) -> u64 {
        (self.flat_us.saturating_mul(1_000)) / (self.ops.max(1) as u64)
    }

    pub fn risk_oms_ns_per_op(&self) -> u64 {
        (self.risk_oms_us.saturating_mul(1_000)) / (self.ops.max(1) as u64)
    }

    pub fn l3_ns_per_op(&self) -> u64 {
        (self.l3_us.saturating_mul(1_000)) / (self.ops.max(1) as u64)
    }

    pub fn fast_scan_ns_per_op(&self) -> u64 {
        (self.fast_scan_us.saturating_mul(1_000)) / (self.ops.max(1) as u64)
    }

    pub fn itch_ns_per_op(&self) -> u64 {
        (self.itch_us.saturating_mul(1_000)) / (self.ops.max(1) as u64)
    }
}

/// Runs a deterministic in-browser microbenchmark comparing `BTreeBook<5>`, `FlatBook<5>`,
/// and `RiskGate + Oms submit/ack/cancel` using integer `SplitMix64` deltas.
pub fn run_in_browser_bench(ops: usize, now_us: impl Fn() -> u64) -> WasmBenchResult {
    const MID: i64 = 100_000;
    let mut bids = Vec::with_capacity(200);
    let mut asks = Vec::with_capacity(200);
    for i in 1..=200i64 {
        bids.push((Price(MID - i), Qty(100 + i)));
        asks.push((Price(MID + i), Qty(100 + i)));
    }
    let mut bt = BTreeBook::<5>::new();
    let mut flat = FlatBook::<5>::with_window(32_768);
    bt.apply_snapshot(&bids, &asks, 1).unwrap();
    flat.apply_snapshot(&bids, &asks, 1).unwrap();

    let mut deltas = Vec::with_capacity(ops);
    let mut rng: u64 = 0x5555_6666_7777_8888;
    for _ in 0..ops {
        rng = rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        let r = z ^ (z >> 31);
        let side = if (r & 1) == 0 { Side::Bid } else { Side::Ask };
        let off = 1 + ((r >> 1) % 25) as i64;
        let px = match side {
            Side::Bid => Price(MID - off),
            Side::Ask => Price(MID + off),
        };
        let qty = if (r >> 16).is_multiple_of(3) {
            Qty::ZERO
        } else {
            Qty(1 + ((r >> 24) % 1_000) as i64)
        };
        deltas.push((side, px, qty));
    }

    let t0 = now_us();
    for &(s, p, q) in &deltas {
        std::hint::black_box(bt.apply_delta(s, p, q)).unwrap();
    }
    let btree_us = now_us().saturating_sub(t0);

    let t1 = now_us();
    for &(s, p, q) in &deltas {
        std::hint::black_box(flat.apply_delta(s, p, q)).unwrap();
    }
    let flat_us = now_us().saturating_sub(t1);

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
    let t2 = now_us();
    for i in 1..=(ops as u64) {
        let req = OrderRequest {
            cl_ord_id: ClOrdId(i),
            symbol_id: SymbolId(1),
            side: Side::Bid,
            price: Price(MID - 1),
            qty: Qty(1),
        };
        std::hint::black_box(oms.submit_order(req, Some(MID * 2), &ks, i * 1_000)).unwrap();
        std::hint::black_box(oms.on_ack(req.cl_ord_id)).unwrap();
        std::hint::black_box(oms.on_cancel(req.cl_ord_id)).unwrap();
    }
    let risk_oms_us = now_us().saturating_sub(t2);

    // L3Book add + cancel pairs
    let mut l3 = L3Book::with_capacity_and_window(4_096, 32_768);
    for i in 1..=200i64 {
        l3.add_order(OrderId(i as u64), Side::Bid, Price(MID - i), Qty(100))
            .unwrap();
        l3.add_order(
            OrderId(1_000 + i as u64),
            Side::Ask,
            Price(MID + i),
            Qty(100),
        )
        .unwrap();
    }
    let t3 = now_us();
    for i in 0..(ops as u64) {
        let oid = OrderId(10_000 + i);
        let px = Price(MID - 1 - (i % 25) as i64);
        std::hint::black_box(l3.add_order(oid, Side::Bid, px, Qty(50))).unwrap();
        std::hint::black_box(l3.cancel_order(oid)).unwrap();
    }
    let l3_us = now_us().saturating_sub(t3);

    // Zero-alloc Binance byte-slice scanner
    let depth_frame = br#"{"stream":"btcusdt@depth@100ms","data":{"e":"depthUpdate","E":1700000000100,"T":1700000000099,"s":"BTCUSDT","U":100,"u":105,"pu":99,"b":[["95000.10","1.500"],["95000.00","2.000"]],"a":[["95000.20","0.000"],["95000.30","4.250"]]}}"#;
    let mut b_buf = [(Price(0), Qty::ZERO); 16];
    let mut a_buf = [(Price(0), Qty::ZERO); 16];
    let t4 = now_us();
    for i in 0..(ops as u64) {
        std::hint::black_box(scan_binance_frame(
            depth_frame,
            2,
            3,
            i,
            &mut b_buf,
            &mut a_buf,
        ))
        .unwrap();
    }
    let fast_scan_us = now_us().saturating_sub(t4);

    // Zero-copy ITCH 5.0 AddOrder 36B
    let mut itch_msg = [0u8; 36];
    itch_msg[0] = b'A';
    itch_msg[1..3].copy_from_slice(&7u16.to_be_bytes());
    itch_msg[11..19].copy_from_slice(&42u64.to_be_bytes());
    itch_msg[19] = b'B';
    itch_msg[20..24].copy_from_slice(&100u32.to_be_bytes());
    itch_msg[24..32].copy_from_slice(b"AAPL    ");
    itch_msg[32..36].copy_from_slice(&1_500_000u32.to_be_bytes());
    let t5 = now_us();
    for _ in 0..ops {
        std::hint::black_box(parse_itch_message(&itch_msg)).unwrap();
    }
    let itch_us = now_us().saturating_sub(t5);

    WasmBenchResult {
        ops,
        btree_us,
        flat_us,
        risk_oms_us,
        l3_us,
        fast_scan_us,
        itch_us,
    }
}
