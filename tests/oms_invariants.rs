use lob_engine::core::{Price, Qty, Side, SymbolId};
use lob_engine::oms::{ClOrdId, KillSwitch, Oms, OrderRequest, RiskConfig};
use proptest::prelude::*;
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
enum Action {
    Submit { side: Side, price_off: i64, qty: i64 },
    Ack { idx: usize },
    Fill { idx: usize, qty: i64 },
    Cancel { idx: usize },
    Reject { idx: usize },
    ToggleKill { trip: bool },
}

fn action_strategy() -> impl Strategy<Value = Action> {
    prop_oneof![
        8 => (
            prop_oneof![Just(Side::Bid), Just(Side::Ask)],
            -300i64..=300i64,
            0i64..=60i64,
        )
            .prop_map(|(side, price_off, qty)| Action::Submit { side, price_off, qty }),
        4 => (0usize..32).prop_map(|idx| Action::Ack { idx }),
        5 => (0usize..32, 1i64..=40i64).prop_map(|(idx, qty)| Action::Fill { idx, qty }),
        3 => (0usize..32).prop_map(|idx| Action::Cancel { idx }),
        2 => (0usize..32).prop_map(|idx| Action::Reject { idx }),
        1 => any::<bool>().prop_map(|trip| Action::ToggleKill { trip }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn oms_preserves_position_and_open_qty_invariants(
        actions in prop::collection::vec(action_strategy(), 1..=200)
    ) {
        let mid: i64 = 100_000;
        let cfg = RiskConfig {
            max_order_qty: 50,
            max_position: 200,
            max_order_notional: 6_000_000,
            max_position_notional: 25_000_000,
            max_mid_deviation_bps: 200, // 2%
            rate_limit_per_sec: 1_000_000,
            rate_limit_burst: 1_000,
        };
        let mut oms = Oms::new(64, cfg);
        let ks = KillSwitch::new();
        let mut ref_active: BTreeMap<u64, (Side, i64)> = BTreeMap::new();
        let mut live_ids: Vec<u64> = Vec::new();
        let mut next_id = 1u64;
        let mut ref_bought = 0i64;
        let mut ref_sold = 0i64;

        for (step, action) in actions.into_iter().enumerate() {
            let now_ns = (step as u64) * 10_000;
            match action {
                Action::Submit { side, price_off, qty } => {
                    let id = next_id;
                    next_id += 1;
                    let req = OrderRequest {
                        cl_ord_id: ClOrdId(id),
                        symbol_id: SymbolId(1),
                        side,
                        price: Price(mid + price_off),
                        qty: Qty(qty),
                    };
                    let res = oms.submit_order(req, Some(mid * 2), &ks, now_ns);
                    if ks.is_tripped() {
                        prop_assert!(res.is_err());
                    }
                    if res.is_ok() {
                        ref_active.insert(id, (side, qty));
                        live_ids.push(id);
                    }
                }
                Action::Ack { idx } => {
                    if !live_ids.is_empty() {
                        let id = live_ids[idx % live_ids.len()];
                        let _ = oms.on_ack(ClOrdId(id));
                    }
                }
                Action::Fill { idx, qty } => {
                    if !live_ids.is_empty() {
                        let id = live_ids[idx % live_ids.len()];
                        if let Ok(fill) = oms.on_fill(ClOrdId(id), Price(mid), Qty(qty), now_ns, true) {
                            match fill.side {
                                Side::Bid => ref_bought += fill.qty.0,
                                Side::Ask => ref_sold += fill.qty.0,
                            }
                            let entry = ref_active.get_mut(&id).unwrap();
                            entry.1 -= fill.qty.0;
                            if entry.1 == 0 {
                                ref_active.remove(&id);
                                live_ids.retain(|&x| x != id);
                            }
                        }
                    }
                }
                Action::Cancel { idx } => {
                    if !live_ids.is_empty() {
                        let id = live_ids[idx % live_ids.len()];
                        if oms.on_cancel(ClOrdId(id)).is_ok() {
                            ref_active.remove(&id);
                            live_ids.retain(|&x| x != id);
                        }
                    }
                }
                Action::Reject { idx } => {
                    if !live_ids.is_empty() {
                        let id = live_ids[idx % live_ids.len()];
                        if oms.on_reject(ClOrdId(id)).is_ok() {
                            ref_active.remove(&id);
                            live_ids.retain(|&x| x != id);
                        }
                    }
                }
                Action::ToggleKill { trip } => {
                    if trip { ks.trip(); } else { ks.reset(); }
                }
            }

            // Conservation invariants after every step.
            let ref_open_bid: i64 = ref_active.values().filter(|(s, _)| *s == Side::Bid).map(|(_, q)| *q).sum();
            let ref_open_ask: i64 = ref_active.values().filter(|(s, _)| *s == Side::Ask).map(|(_, q)| *q).sum();
            prop_assert_eq!(oms.total_bought_qty(), ref_bought);
            prop_assert_eq!(oms.total_sold_qty(), ref_sold);
            prop_assert_eq!(oms.net_position(), ref_bought - ref_sold);
            prop_assert_eq!(oms.open_bid_qty(), ref_open_bid);
            prop_assert_eq!(oms.open_ask_qty(), ref_open_ask);
            prop_assert_eq!(oms.active_count(), ref_active.len());
            prop_assert!(oms.net_position().abs() <= cfg.max_position);
        }
    }
}
