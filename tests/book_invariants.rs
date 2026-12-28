use lob_engine::book::{
    BTreeBook, BookLevel, FlatBook, L2Book, compute_microprice_scaled, compute_mid_x2,
    compute_obi_ppm, compute_spread_ticks,
};
use lob_engine::core::{Price, Qty, Side};
use proptest::prelude::*;
use std::collections::BTreeMap;

const K: usize = 5;

#[derive(Clone, Debug)]
enum Action {
    Delta {
        side: Side,
        price: Price,
        qty: Qty,
    },
    Batch {
        bids: Vec<(Price, Qty)>,
        asks: Vec<(Price, Qty)>,
    },
    Snapshot {
        bids: Vec<(Price, Qty)>,
        asks: Vec<(Price, Qty)>,
        seq: u64,
    },
    Recenter {
        center: Price,
    },
    Clear,
}

fn side_strategy() -> impl Strategy<Value = Side> {
    prop_oneof![Just(Side::Bid), Just(Side::Ask)]
}

fn price_strategy() -> impl Strategy<Value = Price> {
    // Mix tight near-mid prices, boundary ticks, and far overflow ticks.
    prop_oneof![
        8 => (-30i64..=30i64).prop_map(|d| Price(100_000 + d)),
        2 => (-2_500i64..=2_500i64).prop_map(|d| Price(100_000 + d)),
        1 => (-100_000i64..=100_000i64).prop_map(|d| Price(100_000 + d)),
        1 => Just(Price(100_000 - 2048)),
        1 => Just(Price(100_000 - 2049)),
        1 => Just(Price(100_000 + 2047)),
        1 => Just(Price(100_000 + 2048)),
    ]
}

fn qty_strategy() -> impl Strategy<Value = Qty> {
    prop_oneof![
        3 => Just(Qty(0)),
        12 => (1i64..=500i64).prop_map(Qty),
        1 => (-5i64..=-1i64).prop_map(Qty),
    ]
}

fn level_vec_strategy(max_len: usize) -> impl Strategy<Value = Vec<(Price, Qty)>> {
    prop::collection::vec((price_strategy(), qty_strategy()), 0..=max_len)
}

fn action_strategy() -> impl Strategy<Value = Action> {
    prop_oneof![
        12 => (side_strategy(), price_strategy(), qty_strategy())
            .prop_map(|(side, price, qty)| Action::Delta { side, price, qty }),
        4 => (level_vec_strategy(8), level_vec_strategy(8))
            .prop_map(|(bids, asks)| Action::Batch { bids, asks }),
        1 => (level_vec_strategy(12), level_vec_strategy(12), 1u64..10_000u64)
            .prop_map(|(bids, asks, seq)| Action::Snapshot { bids, asks, seq }),
        1 => price_strategy().prop_map(|center| Action::Recenter { center }),
        1 => Just(Action::Clear),
    ]
}

/// Naive full-scan reference state to independently validate incremental top-K trackers
/// and fixed-point metric formulas.
struct NaiveRef {
    bids: BTreeMap<Price, Qty>,
    asks: BTreeMap<Price, Qty>,
    last_update_id: u64,
}

impl NaiveRef {
    fn new() -> Self {
        Self {
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            last_update_id: 0,
        }
    }

    fn apply_raw(&mut self, side: Side, price: Price, qty: Qty) {
        let map = match side {
            Side::Bid => &mut self.bids,
            Side::Ask => &mut self.asks,
        };
        if qty.is_zero() {
            map.remove(&price);
        } else {
            map.insert(price, qty);
        }
    }

    fn best_bid(&self) -> Option<BookLevel> {
        self.bids
            .iter()
            .next_back()
            .map(|(&price, &qty)| BookLevel { price, qty })
    }

    fn best_ask(&self) -> Option<BookLevel> {
        self.asks
            .iter()
            .next()
            .map(|(&price, &qty)| BookLevel { price, qty })
    }

    fn top_k_obi_ppm(&self) -> i32 {
        let bid_sum: i128 = self
            .bids
            .iter()
            .rev()
            .take(K)
            .map(|(_, q)| i128::from(q.0))
            .sum();
        let ask_sum: i128 = self
            .asks
            .iter()
            .take(K)
            .map(|(_, q)| i128::from(q.0))
            .sum();
        compute_obi_ppm(bid_sum, ask_sum)
    }

    fn assert_matches(&self, bt: &BTreeBook<K>, flat: &FlatBook<K>, step: usize) {
        let bb_ref = self.best_bid();
        let ba_ref = self.best_ask();
        if let (Some(b), Some(a)) = (bb_ref, ba_ref) {
            assert!(
                b.price.0 < a.price.0,
                "step {step}: crossed invariant violated: {b:?} vs {a:?}"
            );
        }
        assert!(self.bids.values().all(|q| q.is_positive()));
        assert!(self.asks.values().all(|q| q.is_positive()));

        assert_eq!(bt.best_bid(), bb_ref, "step {step}: bt best_bid mismatch");
        assert_eq!(
            flat.best_bid(),
            bb_ref,
            "step {step}: flat best_bid mismatch"
        );
        assert_eq!(bt.best_ask(), ba_ref, "step {step}: bt best_ask mismatch");
        assert_eq!(
            flat.best_ask(),
            ba_ref,
            "step {step}: flat best_ask mismatch"
        );

        assert_eq!(bt.bid_depth(), self.bids.len(), "step {step}: bt bid_depth");
        assert_eq!(
            flat.bid_depth(),
            self.bids.len(),
            "step {step}: flat bid_depth"
        );
        assert_eq!(bt.ask_depth(), self.asks.len(), "step {step}: bt ask_depth");
        assert_eq!(
            flat.ask_depth(),
            self.asks.len(),
            "step {step}: flat ask_depth"
        );
        assert_eq!(bt.last_update_id(), self.last_update_id);
        assert_eq!(flat.last_update_id(), self.last_update_id);

        let mid_ref = bb_ref.zip(ba_ref).and_then(|(b, a)| compute_mid_x2(b, a));
        let spread_ref = bb_ref
            .zip(ba_ref)
            .and_then(|(b, a)| compute_spread_ticks(b, a));
        let micro_ref = bb_ref
            .zip(ba_ref)
            .and_then(|(b, a)| compute_microprice_scaled(b, a));
        let obi_ref = self.top_k_obi_ppm();

        assert_eq!(bt.mid_price_x2(), mid_ref);
        assert_eq!(flat.mid_price_x2(), mid_ref);
        assert_eq!(bt.spread_ticks(), spread_ref);
        assert_eq!(flat.spread_ticks(), spread_ref);
        assert_eq!(bt.microprice_scaled(), micro_ref);
        assert_eq!(flat.microprice_scaled(), micro_ref);
        assert_eq!(
            bt.top_k_obi_ppm(),
            obi_ref,
            "step {step}: bt obi mismatch"
        );
        assert_eq!(
            flat.top_k_obi_ppm(),
            obi_ref,
            "step {step}: flat obi mismatch"
        );

        let ref_bids: Vec<BookLevel> = self
            .bids
            .iter()
            .rev()
            .take(K)
            .map(|(&price, &qty)| BookLevel { price, qty })
            .collect();
        let ref_asks: Vec<BookLevel> = self
            .asks
            .iter()
            .take(K)
            .map(|(&price, &qty)| BookLevel { price, qty })
            .collect();

        let mut bt_buf = [BookLevel::default(); K];
        let mut flat_buf = [BookLevel::default(); K];
        let n_bt = bt.top_k_levels(Side::Bid, &mut bt_buf);
        let n_flat = flat.top_k_levels(Side::Bid, &mut flat_buf);
        assert_eq!(&bt_buf[..n_bt], ref_bids.as_slice(), "step {step}: bt top bids");
        assert_eq!(
            &flat_buf[..n_flat],
            ref_bids.as_slice(),
            "step {step}: flat top bids"
        );

        let n_bt = bt.top_k_levels(Side::Ask, &mut bt_buf);
        let n_flat = flat.top_k_levels(Side::Ask, &mut flat_buf);
        assert_eq!(&bt_buf[..n_bt], ref_asks.as_slice(), "step {step}: bt top asks");
        assert_eq!(
            &flat_buf[..n_flat],
            ref_asks.as_slice(),
            "step {step}: flat top asks"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(320))]

    #[test]
    fn btree_flat_and_naive_ref_stay_bit_exact(
        actions in prop::collection::vec(action_strategy(), 1..=180)
    ) {
        let mut bt = BTreeBook::<K>::new();
        // Use the minimum window (4096 ticks) so fuzzing hits boundary & overflow paths frequently.
        let mut flat = FlatBook::<K>::with_window(4096);
        let mut reference = NaiveRef::new();

        for (step, action) in actions.into_iter().enumerate() {
            match action {
                Action::Delta { side, price, qty } => {
                    let r_bt = bt.apply_delta(side, price, qty);
                    let r_flat = flat.apply_delta(side, price, qty);
                    assert_eq!(r_bt, r_flat, "step {step}: delta error mismatch");
                    if r_bt.is_ok() {
                        reference.apply_raw(side, price, qty);
                    }
                }
                Action::Batch { bids, asks } => {
                    let r_bt = bt.apply_batch(&bids, &asks);
                    let r_flat = flat.apply_batch(&bids, &asks);
                    assert_eq!(r_bt.is_ok(), r_flat.is_ok(), "step {step}: batch result mismatch");
                    assert_eq!(r_bt, r_flat, "step {step}: batch error mismatch");
                    if r_bt.is_ok() {
                        for (p, q) in bids {
                            reference.apply_raw(Side::Bid, p, q);
                        }
                        for (p, q) in asks {
                            reference.apply_raw(Side::Ask, p, q);
                        }
                    }
                }
                Action::Snapshot { bids, asks, seq } => {
                    let r_bt = bt.apply_snapshot(&bids, &asks, seq);
                    let r_flat = flat.apply_snapshot(&bids, &asks, seq);
                    assert_eq!(r_bt, r_flat, "step {step}: snapshot error mismatch");
                    match r_bt {
                        Ok(()) => {
                            reference.bids.clear();
                            reference.asks.clear();
                            for (p, q) in bids {
                                reference.apply_raw(Side::Bid, p, q);
                            }
                            for (p, q) in asks {
                                reference.apply_raw(Side::Ask, p, q);
                            }
                            reference.last_update_id = seq;
                        }
                        Err(lob_engine::core::BookError::CrossedBook { .. }) => {
                            reference.bids.clear();
                            reference.asks.clear();
                            reference.last_update_id = 0;
                        }
                        Err(_) => {}
                    }
                }
                Action::Recenter { center } => {
                    flat.recenter(center);
                }
                Action::Clear => {
                    bt.clear();
                    flat.clear();
                    reference.bids.clear();
                    reference.asks.clear();
                    reference.last_update_id = 0;
                }
            }
            reference.assert_matches(&bt, &flat, step);
        }
    }
}

#[test]
fn strict_cross_rejection_and_batch_rollback() {
    let mut bt = BTreeBook::<K>::new();
    let mut flat = FlatBook::<K>::with_window(4096);

    let bids = vec![(Price(100), Qty(10)), (Price(99), Qty(20))];
    let asks = vec![(Price(101), Qty(15)), (Price(102), Qty(25))];
    bt.apply_snapshot(&bids, &asks, 10).unwrap();
    flat.apply_snapshot(&bids, &asks, 10).unwrap();

    // Single-delta cross rejected with state untouched.
    let err_bt = bt.apply_delta(Side::Bid, Price(101), Qty(5)).unwrap_err();
    let err_flat = flat.apply_delta(Side::Bid, Price(101), Qty(5)).unwrap_err();
    assert_eq!(err_bt, err_flat);
    assert_eq!(bt.qty_at(Side::Bid, Price(101)), Qty::ZERO);
    assert_eq!(flat.qty_at(Side::Bid, Price(101)), Qty::ZERO);

    // Batch that deletes old ask 101 and moves bid to 101 is valid!
    bt.apply_batch(&[(Price(101), Qty(8))], &[(Price(101), Qty(0))])
        .unwrap();
    flat.apply_batch(&[(Price(101), Qty(8))], &[(Price(101), Qty(0))])
        .unwrap();
    assert_eq!(bt.best_bid().unwrap().price, Price(101));
    assert_eq!(flat.best_bid().unwrap().price, Price(101));
    assert_eq!(bt.best_ask().unwrap().price, Price(102));
    assert_eq!(flat.best_ask().unwrap().price, Price(102));

    // Batch that still crosses rolls back ALL updates (including duplicate price changes).
    let bad_bids = vec![(Price(101), Qty(99)), (Price(102), Qty(50))];
    let bad_asks = vec![(Price(103), Qty(7))];
    assert!(bt.apply_batch(&bad_bids, &bad_asks).is_err());
    assert!(flat.apply_batch(&bad_bids, &bad_asks).is_err());
    assert_eq!(bt.qty_at(Side::Bid, Price(101)), Qty(8));
    assert_eq!(flat.qty_at(Side::Bid, Price(101)), Qty(8));
    assert_eq!(bt.qty_at(Side::Bid, Price(102)), Qty::ZERO);
    assert_eq!(flat.qty_at(Side::Bid, Price(102)), Qty::ZERO);
    assert_eq!(bt.qty_at(Side::Ask, Price(103)), Qty::ZERO);
    assert_eq!(flat.qty_at(Side::Ask, Price(103)), Qty::ZERO);
}
