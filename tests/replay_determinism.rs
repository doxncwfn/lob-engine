use lob_engine::book::FlatBook;
use lob_engine::core::{
    EventKind, FLAG_LAST_IN_BATCH, NormalizedEvent, Price, Qty, Side, SymbolId, Venue,
};
use lob_engine::oms::{KillSwitch, Oms, RiskConfig};
use lob_engine::replay::{
    ReplayConfig, ReplayEngine, RkyvZstdReader, RkyvZstdRecorder, SimpleMakerStrategy,
};
use std::time::{SystemTime, UNIX_EPOCH};

fn build_capture() -> Vec<NormalizedEvent> {
    let mut events = Vec::new();
    let mut ts = 1_000_000_000u64;
    let sym = SymbolId(1);
    let make = |kind, ts_recv_ns, seq, side, price, qty, flags| NormalizedEvent {
        ts_exchange_ns: ts_recv_ns,
        ts_recv_ns,
        seq,
        prev_seq: seq.saturating_sub(1),
        price: Price(price),
        qty: Qty(qty),
        symbol_id: sym,
        kind,
        side,
        venue: Venue::BinanceUsdm,
        flags,
        _pad: [0u8; 8],
    };

    events.push(make(EventKind::BookReset, ts, 1, Side::Bid, 0, 0, 0));
    for i in 1..=5i64 {
        events.push(make(
            EventKind::SnapshotLevel,
            ts,
            1,
            Side::Bid,
            100_000 - i,
            if i == 1 { 5 } else { 50 },
            0,
        ));
        events.push(make(
            EventKind::SnapshotLevel,
            ts,
            1,
            Side::Ask,
            100_000 + i,
            if i == 1 { 5 } else { 10 },
            0,
        ));
    }
    events.push(make(
        EventKind::SnapshotEnd,
        ts,
        1,
        Side::Bid,
        0,
        0,
        FLAG_LAST_IN_BATCH,
    ));

    for step in 2..=300u64 {
        ts += 1_000_000;
        let bid_qty = if (step % 40) < 20 { 60 } else { 5 };
        let ask_qty = if (step % 40) < 20 { 5 } else { 60 };
        events.push(make(
            EventKind::BookDelta,
            ts,
            step,
            Side::Bid,
            99_999,
            bid_qty,
            0,
        ));
        events.push(make(
            EventKind::BookDelta,
            ts,
            step,
            Side::Ask,
            100_001,
            ask_qty,
            FLAG_LAST_IN_BATCH,
        ));
        // Periodic trades sweeping both sides to consume queue ahead and trigger passive fills.
        ts += 200_000;
        if step.is_multiple_of(3) {
            events.push(make(
                EventKind::Trade,
                ts,
                step * 10,
                Side::Ask,
                99_999,
                30,
                0,
            ));
        } else {
            events.push(make(
                EventKind::Trade,
                ts,
                step * 10,
                Side::Bid,
                100_001,
                30,
                0,
            ));
        }
    }
    events
}

fn run_once(events: &[NormalizedEvent], config: ReplayConfig) -> lob_engine::replay::ReplayResult {
    let mut book = FlatBook::<5>::with_window(32_768);
    let risk_cfg = RiskConfig {
        max_order_qty: 100,
        max_position: 500,
        max_order_notional: i128::MAX / 4,
        max_position_notional: i128::MAX / 4,
        max_mid_deviation_bps: 500,
        rate_limit_per_sec: 1_000_000,
        rate_limit_burst: 1_000,
    };
    let mut oms = Oms::new(256, risk_cfg);
    let ks = KillSwitch::new();
    let mut strategy = SimpleMakerStrategy::new(SymbolId(1), Qty(5), 50_000);
    ReplayEngine::run(events, &mut book, &mut oms, &ks, &mut strategy, config)
}

#[test]
fn rkyv_zstd_replay_is_bit_exact_and_latency_sensitive() {
    let capture = build_capture();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("lob_engine_replay_test_{nonce}.lobe"));

    {
        let mut rec = RkyvZstdRecorder::create(&path).unwrap();
        for ev in &capture {
            rec.push(ev).unwrap();
        }
        let written = rec.finish().unwrap();
        assert_eq!(written, capture.len() as u64);
    }

    let decoded: Vec<NormalizedEvent> = RkyvZstdReader::open(&path)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(decoded, capture);

    let cfg_a = ReplayConfig {
        md_latency_ns: 500_000,
        order_latency_ns: 100_000,
    };
    let r1 = run_once(&decoded, cfg_a);
    let r2 = run_once(&decoded, cfg_a);

    assert!(!r1.fills.is_empty(), "replay test must produce real fills");
    assert_eq!(r1.fills, r2.fills);
    assert_eq!(r1.fills_hash, r2.fills_hash);
    assert_eq!(r1.book_hash, r2.book_hash);
    assert_eq!(r1.net_position, r1.total_bought_qty - r1.total_sold_qty);

    // Significantly higher order latency shifts arrival timestamps / queue positions.
    let cfg_b = ReplayConfig {
        md_latency_ns: 500_000,
        order_latency_ns: 25_000_000,
    };
    let r3 = run_once(&decoded, cfg_b);
    assert_ne!(r1.fills_hash, r3.fills_hash);
}
