use lob_engine::book::{BookLevel, FlatBook, L2Book, event_channel};
use lob_engine::core::{NormalizedEvent, Price, Qty, Side, SymbolId, Venue};
use lob_engine::oms::{ClOrdId, KillSwitch, Oms, OrderRequest, RiskConfig};
use std::hint::black_box;

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

const OPS: usize = 100_000;
const MID: i64 = 100_000;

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

#[test]
fn hot_path_zero_allocations() {
    // Warm up and pre-allocate everything outside the dhat measurement scope.
    let mut book = FlatBook::<5>::with_window(32_768);
    let mut bids = Vec::with_capacity(200);
    let mut asks = Vec::with_capacity(200);
    for i in 1..=200i64 {
        bids.push((Price(MID - i), Qty(100 + i)));
        asks.push((Price(MID + i), Qty(100 + i)));
    }
    book.apply_snapshot(&bids, &asks, 1).unwrap();

    let risk_cfg = RiskConfig {
        max_order_qty: 100,
        max_position: 10_000,
        max_order_notional: i128::MAX / 4,
        max_position_notional: i128::MAX / 4,
        max_mid_deviation_bps: 500,
        rate_limit_per_sec: 1_000_000_000,
        rate_limit_burst: 1_000_000,
    };
    let mut oms = Oms::new(1024, risk_cfg);
    let kill_switch = KillSwitch::new();

    let (mut tx, mut rx) = event_channel(4096);
    let mut rng = SplitMix64(0xDEAD_BEEF_CAFE_BABE);
    let mut events = Vec::with_capacity(OPS);
    for seq in 2..=(OPS as u64 + 1) {
        let r = rng.next_u64();
        let side = if (r & 1) == 0 { Side::Bid } else { Side::Ask };
        // Stay strictly non-crossing around mid: bids in [MID-500, MID-1], asks in [MID+1, MID+500].
        let offset = 1 + ((r >> 1) % 500) as i64;
        let price = match side {
            Side::Bid => Price(MID - offset),
            Side::Ask => Price(MID + offset),
        };
        let qty = if (r >> 16).is_multiple_of(5) {
            Qty::ZERO
        } else {
            Qty(1 + ((r >> 24) % 500) as i64)
        };
        events.push(NormalizedEvent::book_delta(
            seq,
            seq,
            seq,
            seq - 1,
            SymbolId(1),
            Venue::BinanceUsdm,
            side,
            price,
            qty,
            0,
        ));
    }

    let mut top_buf = [BookLevel::default(); 5];
    let mut sink: i128 = 0;

    // Single profiler instance for the entire test binary.
    let profiler = dhat::Profiler::builder().testing().build();

    for (idx, ev) in events.iter().enumerate() {
        let seq = (idx as u64) + 1;
        tx.try_push(*ev).unwrap();
        let popped = rx.try_pop().unwrap();
        book.apply_delta(popped.side, popped.price, popped.qty)
            .unwrap();
        if let Some(b) = book.best_bid() {
            sink = sink.wrapping_add(i128::from(b.price.0));
        }
        if let Some(a) = book.best_ask() {
            sink = sink.wrapping_add(i128::from(a.price.0));
        }
        let mid_x2 = book.mid_price_x2();
        if let Some(m) = mid_x2 {
            sink = sink.wrapping_add(i128::from(m));
        }
        if let Some(mp) = book.microprice_scaled() {
            sink = sink.wrapping_add(i128::from(mp));
        }
        sink = sink.wrapping_add(i128::from(book.top_k_obi_ppm()));
        let n = book.top_k_levels(Side::Bid, &mut top_buf);
        sink = sink.wrapping_add(n as i128);

        // Alternate Bid/Ask orders and fill on odd stride 11 so fills alternate sides too.
        let ord_side = if idx.is_multiple_of(2) {
            Side::Bid
        } else {
            Side::Ask
        };
        let ord_price = match ord_side {
            Side::Bid => Price(MID - 1),
            Side::Ask => Price(MID + 1),
        };
        let req = OrderRequest {
            cl_ord_id: ClOrdId(seq),
            symbol_id: SymbolId(1),
            side: ord_side,
            price: ord_price,
            qty: Qty(1),
        };
        oms.submit_order(req, mid_x2, &kill_switch, seq * 1_000)
            .unwrap();
        oms.on_ack(req.cl_ord_id).unwrap();
        if idx.is_multiple_of(11) {
            let fill = oms
                .on_fill(req.cl_ord_id, ord_price, Qty(1), seq * 1_000 + 100, true)
                .unwrap();
            sink = sink.wrapping_add(i128::from(fill.qty.0));
        } else {
            oms.on_cancel(req.cl_ord_id).unwrap();
        }
    }

    black_box(sink);

    let stats = dhat::HeapStats::get();
    dhat::assert_eq!(stats.total_blocks, 0);
    dhat::assert_eq!(stats.total_bytes, 0);
    drop(profiler);
}
