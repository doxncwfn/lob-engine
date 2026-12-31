use lob_engine::book::{FlatBook, L2Book, event_channel};
use lob_engine::core::{Price, Qty, Side, SymbolId, Venue};
use lob_engine::feed::hyperliquid::trade_to_event;
use lob_engine::feed::{
    AlpacaAdapter, AlpacaBookEmitter, AlpacaFeed, AlpacaWsMessage, BinanceSyncFsm,
    BinanceUsdmAdapter, FeedEngineConsumer, FsmAction, HyperliquidAdapter, InstrumentSpec,
    ParsedWsMessage, SyncState, VenueAdapter, emit_snapshot_events,
};
use lob_engine::replay::{RkyvZstdReader, RkyvZstdRecorder};
use lob_strategy::{ResearchConfig, run_latency_decay_sweep, run_markout_analysis, StrategyId};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

fn push_all(tx: &mut lob_engine::book::EventProducer, events: &[lob_engine::core::NormalizedEvent]) {
    for ev in events {
        while tx.try_push(*ev).is_err() {
            thread::yield_now();
        }
    }
}

#[test]
fn binance_full_sync_and_spsc_engine_thread() {
    let spec = InstrumentSpec::new(SymbolId(1), "BTCUSDT", 2, 3);
    let adapter = BinanceUsdmAdapter::new(spec);
    let mut fsm = BinanceSyncFsm::new(SymbolId(1));

    let (mut tx, rx) = event_channel(256);
    let done = Arc::new(AtomicBool::new(false));
    let done_eng = Arc::clone(&done);

    let engine = thread::spawn(move || {
        let mut consumer = FeedEngineConsumer::new(FlatBook::<5>::with_window(32_768), rx);
        while !done_eng.load(Ordering::Acquire) || !consumer.is_empty() {
            if consumer.poll_batch() == 0 {
                thread::yield_now();
            }
        }
        let b = consumer.book();
        (
            b.best_bid(),
            b.best_ask(),
            b.qty_at(Side::Bid, Price(9_500_000)),
            b.qty_at(Side::Ask, Price(9_500_200)),
            b.last_update_id(),
            b.mid_price_x2(),
            b.top_k_obi_ppm(),
            consumer.stats(),
        )
    });

    let mut out = Vec::new();

    // 1. Delta strictly older than snapshot (u=99 < lastUpdateId=102) -> must be discarded.
    let old_delta = r#"{"stream":"btcusdt@depth@100ms","data":{"e":"depthUpdate","E":1,"U":90,"u":99,"pu":89,"b":[["95000.00","99.000"]],"a":[]}}"#;
    // 2. First aligned delta: U=100 <= 102 && u=105 >= 102.
    let aligned_delta = r#"{"stream":"btcusdt@depth@100ms","data":{"e":"depthUpdate","E":2,"U":100,"u":105,"pu":99,"b":[["95000.00","2.500"]],"a":[["95002.00","0.000"],["95001.50","1.500"]]}}"#;
    // 3. Chained delta: pu=105 == prev_u=105, u=110 > 105.
    let chained_delta = r#"{"stream":"btcusdt@depth@100ms","data":{"e":"depthUpdate","E":3,"U":106,"u":110,"pu":105,"b":[["95000.50","3.000"]],"a":[]}}"#;
    // 4. REST snapshot with lastUpdateId=102.
    let snapshot_json = r#"{"lastUpdateId":102,"bids":[["95000.00","1.000"],["94999.00","2.000"]],"asks":[["95002.00","4.000"],["95003.00","2.000"]]}"#;
    // 5. AggTrade while synced.
    let trade_json = r#"{"stream":"btcusdt@aggTrade","data":{"e":"aggTrade","E":4,"a":777,"p":"95000.50","q":"0.500","T":4,"m":false}}"#;

    for raw in [old_delta, aligned_delta, chained_delta] {
        for msg in adapter.parse_ws_frame(raw, 100).unwrap() {
            if let ParsedWsMessage::DepthDelta(d) = msg {
                assert_eq!(fsm.on_delta(d, &mut out), FsmAction::Continue);
            }
        }
    }
    assert!(out.is_empty());

    let snap = adapter.parse_rest_snapshot(snapshot_json, 200).unwrap();
    assert_eq!(fsm.on_snapshot(snap, &mut out), FsmAction::Continue);
    assert_eq!(fsm.state(), SyncState::Synced { prev_u: 110 });
    push_all(&mut tx, &out);

    out.clear();
    for msg in adapter.parse_ws_frame(trade_json, 300).unwrap() {
        if let ParsedWsMessage::Trade(t) = msg {
            fsm.on_trade(&t, &mut out);
        }
    }
    push_all(&mut tx, &out);

    done.store(true, Ordering::Release);
    let (bb, ba, bid_95000, ask_95002, last_id, mid_x2, obi, stats) = engine.join().unwrap();

    assert_eq!(bb.unwrap().price, Price(9_500_050));
    assert_eq!(bb.unwrap().qty, Qty(3_000));
    assert_eq!(ba.unwrap().price, Price(9_500_150));
    assert_eq!(ba.unwrap().qty, Qty(1_500));
    // Old delta (99.000) was discarded; aligned delta set 95000.00 -> 2.500.
    assert_eq!(bid_95000, Qty(2_500));
    // Ask 95002.00 was deleted by aligned delta.
    assert_eq!(ask_95002, Qty::ZERO);
    assert_eq!(last_id, 110);
    assert_eq!(mid_x2, Some(9_500_050 + 9_500_150));
    // Bids sum = 3000 + 2500 + 2000 = 7500; asks sum = 1500 + 2000 = 3500;
    // obi = (7500 - 3500) * 1_000_000 / 11000 = 363_636
    assert_eq!(obi, 363_636);
    assert_eq!(stats.snapshots_applied, 1);
    assert_eq!(stats.batches_applied, 2);
    assert_eq!(stats.trades_seen, 1);
    assert_eq!(stats.cross_resets, 0);
}

#[test]
fn binance_gap_triggers_book_reset_and_resync() {
    let adapter = BinanceUsdmAdapter::new(InstrumentSpec::new(SymbolId(1), "BTCUSDT", 2, 3));
    let mut fsm = BinanceSyncFsm::new(SymbolId(1));
    let (mut tx, rx) = event_channel(256);
    let mut consumer = FeedEngineConsumer::new(FlatBook::<5>::with_window(32_768), rx);
    let mut out = Vec::new();

    // Sync round 1.
    let s1 = adapter
        .parse_rest_snapshot(
            r#"{"lastUpdateId":10,"bids":[["100.00","1.000"]],"asks":[["101.00","1.000"]]}"#,
            1,
        )
        .unwrap();
    assert_eq!(fsm.on_snapshot(s1, &mut out), FsmAction::Continue);
    let d1 = r#"{"e":"depthUpdate","E":2,"U":10,"u":12,"pu":9,"b":[["100.10","2.000"]],"a":[]}"#;
    if let ParsedWsMessage::DepthDelta(d) = adapter.parse_ws_frame(d1, 2).unwrap().pop().unwrap() {
        assert_eq!(fsm.on_delta(d, &mut out), FsmAction::Continue);
    }
    push_all(&mut tx, &out);
    while consumer.poll_batch() > 0 {}
    assert_eq!(consumer.book().best_bid().unwrap().price, Price(10_010));

    // Gap: pu=99 != prev_u=12 -> BookReset + NeedResync.
    out.clear();
    let gap = r#"{"e":"depthUpdate","E":3,"U":100,"u":101,"pu":99,"b":[["100.50","5.000"]],"a":[]}"#;
    if let ParsedWsMessage::DepthDelta(d) = adapter.parse_ws_frame(gap, 3).unwrap().pop().unwrap() {
        assert_eq!(fsm.on_delta(d, &mut out), FsmAction::NeedResync);
    }
    assert_eq!(fsm.state(), SyncState::Buffering);
    push_all(&mut tx, &out);
    while consumer.poll_batch() > 0 {}
    assert_eq!(consumer.book().best_bid(), None);
    assert_eq!(consumer.book().best_ask(), None);

    // Sync round 2 recovers cleanly.
    out.clear();
    let s2 = adapter
        .parse_rest_snapshot(
            r#"{"lastUpdateId":200,"bids":[["102.00","3.000"]],"asks":[["103.00","4.000"]]}"#,
            4,
        )
        .unwrap();
    assert_eq!(fsm.on_snapshot(s2, &mut out), FsmAction::Continue);
    push_all(&mut tx, &out);
    while consumer.poll_batch() > 0 {}
    assert_eq!(consumer.book().best_bid().unwrap().price, Price(10_200));
    assert_eq!(consumer.book().best_ask().unwrap().price, Price(10_300));
    assert_eq!(consumer.book().last_update_id(), 200);
    assert_eq!(consumer.stats().snapshots_applied, 2);
    assert!(consumer.stats().resets_seen >= 3);
}

#[test]
fn hyperliquid_adapter_through_spsc_engine() {
    let adapter = HyperliquidAdapter::new(InstrumentSpec::new(SymbolId(2), "BTC", 1, 4));
    let (mut tx, rx) = event_channel(128);
    let mut consumer = FeedEngineConsumer::new(FlatBook::<5>::with_window(32_768), rx);
    let mut out = Vec::new();

    let book_json = r#"{"channel":"l2Book","data":{"coin":"BTC","time":5000,"levels":[[{"px":"95000.5","sz":"1.2500","n":2},{"px":"95000.0","sz":"2.0000","n":1}],[{"px":"95001.0","sz":"0.7500","n":1}]]}}"#;
    let trades_json = r#"{"channel":"trades","data":[{"coin":"BTC","side":"B","px":"95001.0","sz":"0.2500","time":5001,"tid":11},{"coin":"BTC","side":"A","px":"95000.5","sz":"0.5000","time":5002,"tid":12}]}"#;

    for raw in [book_json, trades_json] {
        for msg in adapter.parse_ws_frame(raw, 10).unwrap() {
            match msg {
                ParsedWsMessage::DepthSnapshot(s) => {
                    emit_snapshot_events(&s, SymbolId(2), Venue::Hyperliquid, &mut out);
                }
                ParsedWsMessage::Trade(t) => {
                    out.push(trade_to_event(&t, SymbolId(2), Venue::Hyperliquid));
                }
                _ => {}
            }
        }
    }

    push_all(&mut tx, &out);
    while consumer.poll_batch() > 0 {}

    assert_eq!(consumer.book().best_bid().unwrap().price, Price(950_005));
    assert_eq!(consumer.book().best_bid().unwrap().qty, Qty(12_500));
    assert_eq!(consumer.book().best_ask().unwrap().price, Price(950_010));
    assert_eq!(consumer.book().best_ask().unwrap().qty, Qty(7_500));
    assert_eq!(consumer.book().last_update_id(), 5000);
    assert_eq!(consumer.stats().snapshots_applied, 1);
    assert_eq!(consumer.stats().trades_seen, 2);
}

#[test]
fn alpaca_adapter_spsc_lobe_and_research_e2e() {
    let spec = InstrumentSpec::new(SymbolId(3), "SPY", 2, 0);
    let adapter = AlpacaAdapter::new(spec, AlpacaFeed::Iex).unwrap();
    let mut emitter = AlpacaBookEmitter::new(SymbolId(3));
    let mut out = Vec::new();
    let mut raw_events = Vec::new();

    // Gap-up and gap-down L1 quotes (round lots -> x100 shares) + trades spanning >200ms.
    let frames = [
        r#"[{"T":"q","S":"SPY","bp":590.10,"bs":4,"ap":590.12,"as":7,"t":"2026-12-30T14:30:00.000000000Z"}]"#,
        r#"[{"T":"t","S":"SPY","i":1,"p":590.12,"s":100,"t":"2026-12-30T14:30:00.050000000Z"}]"#,
        r#"[{"T":"q","S":"SPY","bp":590.50,"bs":5,"ap":590.54,"as":6,"t":"2026-12-30T14:30:00.120000000Z"}]"#,
        r#"[{"T":"t","S":"SPY","i":2,"p":590.50,"s":150,"t":"2026-12-30T14:30:00.180000000Z"}]"#,
        r#"[{"T":"q","S":"SPY","bp":589.80,"bs":3,"ap":589.85,"as":8,"t":"2026-12-30T14:30:00.260000000Z"}]"#,
        r#"[{"T":"t","S":"SPY","i":3,"p":589.80,"s":200,"t":"2026-12-30T14:30:00.320000000Z"}]"#,
        r#"[{"T":"q","S":"SPY","bp":589.90,"bs":4,"ap":589.94,"as":5,"t":"2026-12-30T14:30:00.450000000Z"}]"#,
    ];
    for (idx, raw) in frames.iter().enumerate() {
        out.clear();
        for msg in adapter.parse_ws_frame(raw, 1_700_000_000_000_000_000 + idx as u64).unwrap() {
            match msg {
                AlpacaWsMessage::Quote(q) => {
                    assert!(emitter.on_quote(&q, &mut out));
                }
                AlpacaWsMessage::Trade(t) => emitter.on_trade(&t, &mut out),
                _ => {}
            }
        }
        raw_events.extend_from_slice(&out);
    }

    // Drive through lock-free SPSC ring buffer into FeedEngineConsumer<FlatBook<5>>.
    let (mut tx, rx) = event_channel(256);
    let mut consumer = FeedEngineConsumer::new(FlatBook::<5>::with_window(32_768), rx);
    push_all(&mut tx, &raw_events);
    while consumer.poll_batch() > 0 {}
    assert_eq!(consumer.stats().cross_resets, 0);
    assert_eq!(consumer.stats().trades_seen, 3);
    assert_eq!(consumer.book().best_bid().unwrap().price, Price(58_990));
    assert_eq!(consumer.book().best_bid().unwrap().qty, Qty(400));
    assert_eq!(consumer.book().best_ask().unwrap().price, Price(58_994));
    assert_eq!(consumer.book().best_ask().unwrap().qty, Qty(500));

    // Round-trip through LOBE0001 rkyv + zstd codec preserving Venue::Alpaca.
    let mut buf = Vec::new();
    {
        let mut rec = RkyvZstdRecorder::new(&mut buf, 64, 3).unwrap();
        for ev in &raw_events {
            rec.push(ev).unwrap();
        }
        rec.finish().unwrap();
    }
    let decoded: Vec<_> = RkyvZstdReader::new(std::io::Cursor::new(buf))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(decoded.len(), raw_events.len());
    assert!(decoded.iter().all(|e| e.venue == Venue::Alpaca));

    // Drive decoded equity capture directly through markout & latency-decay research pipelines.
    let cfg = ResearchConfig {
        price_decimals: 2,
        qty_decimals: 0,
        ..ResearchConfig::default()
    };
    let mk = run_markout_analysis(&decoded, &cfg);
    assert_eq!(mk.len(), StrategyId::RESEARCH_ALL.len());
    let ld = run_latency_decay_sweep(&decoded, &[StrategyId::OfiMicro, StrategyId::OfiDefensiveMm], &[0, 1_000], &cfg);
    assert_eq!(ld.len(), 2);
}
