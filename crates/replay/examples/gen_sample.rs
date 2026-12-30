use lob_core::{
    EventKind, FLAG_BUYER_MAKER, FLAG_LAST_IN_BATCH, NormalizedEvent, Price, Qty, Side, SymbolId,
    Venue,
};
use lob_replay::RkyvZstdRecorder;
use std::path::PathBuf;

/// Generates a deterministic ~5,000-event BTCUSDT capture (`LOBE0001` `rkyv + zstd`)
/// for embedding in `crates/ui-gpui/assets/sample_capture.lobe`.
fn main() {
    let out_path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("crates/ui-gpui/assets/sample_capture.lobe"));
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }

    let sym = SymbolId(1);
    let make = |kind, ts_ns, seq, side, price, qty, flags| NormalizedEvent {
        ts_exchange_ns: ts_ns,
        ts_recv_ns: ts_ns,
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

    let mut rec = RkyvZstdRecorder::create(&out_path).expect("create recorder");
    let mut ts: u64 = 1_700_000_000_000_000_000;
    let base_mid: i64 = 9_500_000; // $95,000.00 (2 decimals)

    rec.push(&make(EventKind::BookReset, ts, 1, Side::Bid, 0, 0, 0))
        .unwrap();
    for i in 1..=15i64 {
        rec.push(&make(
            EventKind::SnapshotLevel,
            ts,
            1,
            Side::Bid,
            base_mid - i * 10,
            1_000 + i * 120,
            0,
        ))
        .unwrap();
        rec.push(&make(
            EventKind::SnapshotLevel,
            ts,
            1,
            Side::Ask,
            base_mid + i * 10,
            1_000 + i * 100,
            0,
        ))
        .unwrap();
    }
    rec.push(&make(
        EventKind::SnapshotEnd,
        ts,
        1,
        Side::Bid,
        0,
        0,
        FLAG_LAST_IN_BATCH,
    ))
    .unwrap();

    // 1,650 steps * 3 events (~4,950 events) + 32 snapshot events ≈ 4,982 events total.
    let mut rng: u64 = 0xCAFE_BABE_1234_5678;
    let mut next_u64 = || {
        rng = rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };

    // Multi-regime trending + mean-reverting BTCUSDT stream (~5,000 events)
    // with clean mid shifts so FlatBook stays uncrossed and IC/ICIR are non-flat.
    let mut mid: i64 = base_mid;
    for step in 2..=1_651u64 {
        ts += 1_000_000; // 1 ms spacing
        let regime = (step / 120) % 4;
        let r = next_u64();
        let move_now = step.is_multiple_of(12);
        let dir: i64 = match regime {
            0 => if (r & 3) != 0 { 10 } else { -10 },  // uptrend
            1 => if (r & 1) == 0 { 10 } else { -10 },  // choppy MR
            2 => if (r & 3) != 0 { -10 } else { 10 },  // downtrend
            _ => if mid > base_mid { -10 } else { 10 }, // revert toward base
        };

        let old_mid = mid;
        if move_now {
            let next_mid = (mid + dir).clamp(base_mid - 300, base_mid + 300);
            if next_mid != mid {
                mid = next_mid;
                // Clear old inner level that would otherwise cross the shifted book.
                let (c_side, c_px) = if mid > old_mid {
                    (Side::Ask, old_mid + 10)
                } else {
                    (Side::Bid, old_mid - 10)
                };
                rec.push(&make(EventKind::BookDelta, ts, step, c_side, c_px, 0, 0))
                    .unwrap();
            }
        }

        let bid_top = mid - 10;
        let ask_top = mid + 10;
        let (bid_qty, ask_qty) = if dir > 0 {
            (4_200 + (r % 800) as i64, 600 + ((r >> 12) % 400) as i64)
        } else {
            (600 + (r % 400) as i64, 4_200 + ((r >> 12) % 800) as i64)
        };

        rec.push(&make(
            EventKind::BookDelta,
            ts,
            step,
            Side::Bid,
            bid_top,
            bid_qty,
            0,
        ))
        .unwrap();
        rec.push(&make(
            EventKind::BookDelta,
            ts,
            step,
            Side::Ask,
            ask_top,
            ask_qty,
            FLAG_LAST_IN_BATCH,
        ))
        .unwrap();

        ts += 250_000;
        let sell_hit = if regime == 0 {
            (r % 5) == 0
        } else if regime == 2 {
            (r % 5) != 0
        } else {
            step.is_multiple_of(2)
        };
        let (t_side, t_px, t_flags) = if sell_hit {
            (Side::Ask, bid_top, FLAG_BUYER_MAKER)
        } else {
            (Side::Bid, ask_top, 0)
        };
        let t_qty = 1_500 + ((r >> 24) % 3_500) as i64;
        rec.push(&make(
            EventKind::Trade,
            ts,
            step * 10,
            t_side,
            t_px,
            t_qty,
            t_flags,
        ))
        .unwrap();
    }

    let total = rec.finish().expect("finish capture");
    let size = std::fs::metadata(&out_path).unwrap().len();
    println!(
        "Wrote {total} events to {} ({size} bytes)",
        out_path.display()
    );
}
