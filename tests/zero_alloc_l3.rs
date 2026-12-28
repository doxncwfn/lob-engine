use lob_engine::book::{L3Book, OrderId};
use lob_engine::core::{Price, Qty, Side};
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
fn l3_hot_path_zero_allocations() {
    let mut book = L3Book::with_capacity_and_window(8_192, 32_768);
    let mut next_id = 1u64;

    // Seed 200 levels per side with 4 orders per level (1,600 active orders).
    let mut live_bids = Vec::with_capacity(2_048);
    let mut live_asks = Vec::with_capacity(2_048);
    for i in 1..=200i64 {
        for _ in 0..4 {
            let bid_id = OrderId(next_id);
            next_id += 1;
            book.add_order(bid_id, Side::Bid, Price(MID - i), Qty(100))
                .unwrap();
            live_bids.push(bid_id);

            let ask_id = OrderId(next_id);
            next_id += 1;
            book.add_order(ask_id, Side::Ask, Price(MID + i), Qty(100))
                .unwrap();
            live_asks.push(ask_id);
        }
    }

    let mut rng = SplitMix64(0xCAFE_BABE_1234_5678);
    let mut sink: i128 = 0;

    let profiler = dhat::Profiler::builder().testing().build();

    for i in 0..OPS {
        let r = rng.next_u64();
        let is_bid = (r & 1) == 0;
        let side = if is_bid { Side::Bid } else { Side::Ask };
        let live = if is_bid {
            &mut live_bids
        } else {
            &mut live_asks
        };
        let slot = (r as usize) % live.len();
        let off = 1 + ((r >> 8) % 50) as i64;
        let price = match side {
            Side::Bid => Price(MID - off),
            Side::Ask => Price(MID + off),
        };

        match i % 6 {
            0 => {
                // Cancel + add replacement in-window.
                let old_id = live[slot];
                let canceled = book.cancel_order(old_id).unwrap();
                sink = sink.wrapping_add(i128::from(canceled.qty.0));
                let new_id = OrderId(next_id);
                next_id += 1;
                book.add_order(new_id, side, price, Qty(100)).unwrap();
                live[slot] = new_id;
            }
            1 => {
                // Modify reduce (keeps priority).
                let oid = live[slot];
                let cur = book.get_order(oid).unwrap();
                let new_qty = Qty((cur.qty.0 - 5).max(10));
                book.modify_order(oid, cur.price, new_qty).unwrap();
            }
            2 => {
                // Modify increase (moves to tail).
                let oid = live[slot];
                let cur = book.get_order(oid).unwrap();
                let new_qty = Qty((cur.qty.0 + 5).min(500));
                book.modify_order(oid, cur.price, new_qty).unwrap();
            }
            3 => {
                // Modify reprice inside the same side.
                let oid = live[slot];
                let cur = book.get_order(oid).unwrap();
                book.modify_order(oid, price, cur.qty).unwrap();
            }
            4 => {
                // Partial execute + full execute if depleted, then replenish.
                let oid = live[slot];
                let cur = book.get_order(oid).unwrap();
                let exec_qty = if cur.qty.0 > 20 {
                    Qty(20)
                } else {
                    cur.qty
                };
                let res = book.execute_order(oid, exec_qty).unwrap();
                sink = sink.wrapping_add(i128::from(res.executed_qty.0));
                if res.fully_filled {
                    let new_id = OrderId(next_id);
                    next_id += 1;
                    book.add_order(new_id, side, price, Qty(100)).unwrap();
                    live[slot] = new_id;
                }
            }
            _ => {
                // Execute head + replenish if fully filled.
                let best_px = match side {
                    Side::Bid => book.best_bid().map(|l| l.price),
                    Side::Ask => book.best_ask().map(|l| l.price),
                };
                if let Some(px) = best_px {
                    let mut head_buf = [(OrderId(0), Qty::ZERO); 1];
                    if book.level_orders(side, px, &mut head_buf) == 1 {
                        let exec_qty = Qty(head_buf[0].1.0.min(10));
                        let res = book.execute_head(side, px, exec_qty).unwrap();
                        sink = sink.wrapping_add(i128::from(res.executed_qty.0));
                        if res.fully_filled {
                            let new_id = OrderId(next_id);
                            next_id += 1;
                            book.add_order(new_id, side, px, Qty(100)).unwrap();
                            if let Some(pos) = live.iter().position(|id| *id == res.order_id) {
                                live[pos] = new_id;
                            }
                        }
                    }
                }
            }
        }

        if let Some(bb) = book.best_bid() {
            sink = sink.wrapping_add(i128::from(bb.price.0));
        }
        if let Some(ba) = book.best_ask() {
            sink = sink.wrapping_add(i128::from(ba.price.0));
        }
        if let Some(ahead) = book.qty_ahead(live[slot]) {
            sink = sink.wrapping_add(i128::from(ahead.0));
        }
    }

    black_box(sink);
    let stats = dhat::HeapStats::get();
    dhat::assert_eq!(stats.total_blocks, 0);
    dhat::assert_eq!(stats.total_bytes, 0);
    drop(profiler);
}
