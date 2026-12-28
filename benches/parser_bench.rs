use criterion::{Criterion, Throughput, black_box, criterion_group, criterion_main};
use lob_engine::core::{Price, Qty, SymbolId};
use lob_engine::feed::{
    BinanceUsdmAdapter, InstrumentSpec, VenueAdapter, parse_itch_message, scan_binance_frame,
};

fn build_depth_20_frame() -> String {
    let mut bids = String::new();
    let mut asks = String::new();
    for i in 0..10 {
        if i > 0 {
            bids.push(',');
            asks.push(',');
        }
        bids.push_str(&format!("[\"95000.{:02}\",\"1.{:03}\"]", 90 - i, 100 + i * 7));
        asks.push_str(&format!("[\"95001.{:02}\",\"2.{:03}\"]", 10 + i, 200 + i * 5));
    }
    format!(
        r#"{{"stream":"btcusdt@depth@100ms","data":{{"e":"depthUpdate","E":1700000000100,"T":1700000000099,"s":"BTCUSDT","U":100,"u":105,"pu":99,"b":[{bids}],"a":[{asks}]}}}}"#
    )
}

fn bench_binance_depth_20(c: &mut Criterion) {
    let frame = build_depth_20_frame();
    let bytes = frame.as_bytes();
    let adapter = BinanceUsdmAdapter::new(InstrumentSpec::new(SymbolId(1), "BTCUSDT", 2, 3));
    let mut bids_buf = [(Price(0), Qty::ZERO); 64];
    let mut asks_buf = [(Price(0), Qty::ZERO); 64];

    let mut group = c.benchmark_group("binance_depth_20");
    group.throughput(Throughput::Bytes(bytes.len() as u64));
    group.bench_function("sonic_rs", |b| {
        b.iter(|| {
            black_box(adapter.parse_ws_frame(black_box(&frame), 1234)).unwrap();
        });
    });
    group.bench_function("fast_scan_zero_alloc", |b| {
        b.iter(|| {
            black_box(scan_binance_frame(
                black_box(bytes),
                2,
                3,
                1234,
                &mut bids_buf,
                &mut asks_buf,
            ))
            .unwrap();
        });
    });
    group.finish();
}

fn bench_binance_agg_trade(c: &mut Criterion) {
    let frame = r#"{"stream":"btcusdt@aggTrade","data":{"e":"aggTrade","E":1798464103996,"a":3657319745,"s":"BTCUSDT","p":"48577.60","q":"0.028","nq":"0.028","f":8598257084,"l":8598257084,"T":1798464103976,"m":true,"st":1}}"#;
    let bytes = frame.as_bytes();
    let adapter = BinanceUsdmAdapter::new(InstrumentSpec::new(SymbolId(1), "BTCUSDT", 2, 3));
    let mut bids_buf = [(Price(0), Qty::ZERO); 16];
    let mut asks_buf = [(Price(0), Qty::ZERO); 16];

    let mut group = c.benchmark_group("binance_agg_trade");
    group.throughput(Throughput::Bytes(bytes.len() as u64));
    group.bench_function("sonic_rs", |b| {
        b.iter(|| {
            black_box(adapter.parse_ws_frame(black_box(frame), 1234)).unwrap();
        });
    });
    group.bench_function("fast_scan_zero_alloc", |b| {
        b.iter(|| {
            black_box(scan_binance_frame(
                black_box(bytes),
                2,
                3,
                1234,
                &mut bids_buf,
                &mut asks_buf,
            ))
            .unwrap();
        });
    });
    group.finish();
}

fn bench_itch_add_order(c: &mut Criterion) {
    let mut msg = [0u8; 36];
    msg[0] = b'A';
    msg[1..3].copy_from_slice(&7u16.to_be_bytes());
    msg[11..19].copy_from_slice(&42u64.to_be_bytes());
    msg[19] = b'B';
    msg[20..24].copy_from_slice(&100u32.to_be_bytes());
    msg[24..32].copy_from_slice(b"AAPL    ");
    msg[32..36].copy_from_slice(&1_500_000u32.to_be_bytes());

    let mut group = c.benchmark_group("itch_5_0");
    group.throughput(Throughput::Bytes(msg.len() as u64));
    group.bench_function("parse_add_order_36B", |b| {
        b.iter(|| {
            black_box(parse_itch_message(black_box(&msg))).unwrap();
        });
    });
    group.finish();
}

criterion_group!(
    benches,
    bench_binance_depth_20,
    bench_binance_agg_trade,
    bench_itch_add_order
);
criterion_main!(benches);
