use lob_engine::book::L3Book;
use lob_engine::core::{Price, Qty};
use lob_engine::feed::{
    FastBinanceFrame, apply_itch_event, parse_itch_message, scan_binance_frame,
};
use std::hint::black_box;

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

const ITERATIONS: usize = 50_000;

fn encode_itch_add(order_id: u64, side: u8, shares: u32, price: u32) -> [u8; 36] {
    let mut b = [0u8; 36];
    b[0] = b'A';
    b[1..3].copy_from_slice(&1u16.to_be_bytes());
    b[11..19].copy_from_slice(&order_id.to_be_bytes());
    b[19] = side;
    b[20..24].copy_from_slice(&shares.to_be_bytes());
    b[24..32].copy_from_slice(b"BTCUSDT ");
    b[32..36].copy_from_slice(&price.to_be_bytes());
    b
}

fn encode_itch_delete(order_id: u64) -> [u8; 19] {
    let mut b = [0u8; 19];
    b[0] = b'D';
    b[1..3].copy_from_slice(&1u16.to_be_bytes());
    b[11..19].copy_from_slice(&order_id.to_be_bytes());
    b
}

#[test]
fn wire_parsers_zero_allocations() {
    let mut book = L3Book::with_capacity_and_window(4_096, 32_768);
    let mut bids_buf = [(Price(0), Qty::ZERO); 64];
    let mut asks_buf = [(Price(0), Qty::ZERO); 64];

    let depth_frame = br#"{"stream":"btcusdt@depth@100ms","data":{"e":"depthUpdate","E":1700000000100,"T":1700000000099,"s":"BTCUSDT","U":100,"u":105,"pu":99,"b":[["95000.10","1.500"],["95000.00","2.000"],["94999.90","0.500"]],"a":[["95000.20","0.000"],["95000.30","4.250"]]}}"#;
    let trade_frame = br#"{"stream":"btcusdt@aggTrade","data":{"e":"aggTrade","E":1798464103996,"a":3657319745,"s":"BTCUSDT","p":"48577.60","q":"0.028","nq":"0.028","f":8598257084,"l":8598257084,"T":1798464103976,"m":true,"st":1}}"#;

    let mut sink: u64 = 0;

    let profiler = dhat::Profiler::builder().testing().build();

    for i in 1..=(ITERATIONS as u64) {
        // 1. ITCH 5.0 zero-copy parse + L3Book apply (add + delete).
        let add_msg = encode_itch_add(i, b'B', 100, 950_000);
        let (ev_add, _) = parse_itch_message(&add_msg).unwrap();
        apply_itch_event(&mut book, ev_add).unwrap();

        let del_msg = encode_itch_delete(i);
        let (ev_del, _) = parse_itch_message(&del_msg).unwrap();
        apply_itch_event(&mut book, ev_del).unwrap();

        // 2. Binance USD-M zero-alloc byte-slice scanner (depth + aggTrade).
        if let FastBinanceFrame::DepthUpdate {
            final_u,
            bid_len,
            ask_len,
            ..
        } = scan_binance_frame(depth_frame, 2, 3, i, &mut bids_buf, &mut asks_buf).unwrap()
        {
            sink = sink
                .wrapping_add(final_u)
                .wrapping_add(bid_len as u64)
                .wrapping_add(ask_len as u64);
        }
        if let FastBinanceFrame::AggTrade {
            trade_id,
            price,
            qty,
            ..
        } = scan_binance_frame(trade_frame, 2, 3, i, &mut bids_buf, &mut asks_buf).unwrap()
        {
            sink = sink
                .wrapping_add(trade_id)
                .wrapping_add(price.0 as u64)
                .wrapping_add(qty.0 as u64);
        }
    }

    black_box(sink);
    let stats = dhat::HeapStats::get();
    dhat::assert_eq!(stats.total_blocks, 0);
    dhat::assert_eq!(stats.total_bytes, 0);
    drop(profiler);
}
