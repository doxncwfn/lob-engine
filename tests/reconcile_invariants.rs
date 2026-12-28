use lob_engine::core::{Price, Qty, Side, SymbolId};
use lob_engine::oms::{
    ClOrdId, ExchangeFill, ExchangeOpenOrder, ExchangeSnapshot, ExecutionReconciler, KillSwitch,
    Oms, OrderRequest, ReconcileState, RiskConfig,
};
use proptest::prelude::*;

#[derive(Clone, Debug)]
enum VenueOutcome {
    StayOpen { acked: bool },
    PartialFill { fill_qty: i64 },
    FullFill,
    CanceledOnVenue,
}

fn outcome_strategy() -> impl Strategy<Value = VenueOutcome> {
    prop_oneof![
        3 => any::<bool>().prop_map(|acked| VenueOutcome::StayOpen { acked }),
        3 => (1i64..=15i64).prop_map(|fill_qty| VenueOutcome::PartialFill { fill_qty }),
        2 => Just(VenueOutcome::FullFill),
        2 => Just(VenueOutcome::CanceledOnVenue),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn reconciliation_converges_and_is_idempotent(
        specs in prop::collection::vec((any::<bool>(), 2i64..=40i64, outcome_strategy()), 1..=25)
    ) {
        let cfg = RiskConfig {
            max_order_qty: 100,
            max_position: 10_000,
            max_order_notional: i128::MAX / 4,
            max_position_notional: i128::MAX / 4,
            max_mid_deviation_bps: 500,
            rate_limit_per_sec: 1_000_000,
            rate_limit_burst: 1_000_000,
        };
        let mut oms = Oms::new(64, cfg);
        let ks = KillSwitch::new();
        let mut reconciler = ExecutionReconciler::new();

        let mut open_orders = Vec::new();
        let mut recent_fills = Vec::new();
        let mut expected_pos: i64 = 0;
        let mut exec_id = 1u64;

        for (i, (is_bid, qty, outcome)) in specs.into_iter().enumerate() {
            let cid = ClOrdId((i as u64) + 1);
            let side = if is_bid { Side::Bid } else { Side::Ask };
            // Non-crossing prices: bids @ 9_990, asks @ 10_010.
            let price = if is_bid { Price(9_990) } else { Price(10_010) };
            oms.submit_order(
                OrderRequest {
                    cl_ord_id: cid,
                    symbol_id: SymbolId(1),
                    side,
                    price,
                    qty: Qty(qty),
                },
                Some(20_000),
                &ks,
                (i as u64 + 1) * 1_000,
            )
            .unwrap();

            match outcome {
                VenueOutcome::StayOpen { acked } => {
                    if acked {
                        oms.on_ack(cid).unwrap();
                    }
                    open_orders.push(ExchangeOpenOrder {
                        cl_ord_id: cid,
                        side,
                        price,
                        qty: Qty(qty),
                        filled_qty: Qty::ZERO,
                    });
                }
                VenueOutcome::PartialFill { fill_qty } => {
                    let fq = fill_qty.min(qty - 1).max(1);
                    recent_fills.push(ExchangeFill {
                        exec_id,
                        cl_ord_id: cid,
                        price,
                        qty: Qty(fq),
                        ts_ns: exec_id * 1_000,
                        is_maker: true,
                    });
                    exec_id += 1;
                    open_orders.push(ExchangeOpenOrder {
                        cl_ord_id: cid,
                        side,
                        price,
                        qty: Qty(qty),
                        filled_qty: Qty(fq),
                    });
                    expected_pos += if is_bid { fq } else { -fq };
                }
                VenueOutcome::FullFill => {
                    recent_fills.push(ExchangeFill {
                        exec_id,
                        cl_ord_id: cid,
                        price,
                        qty: Qty(qty),
                        ts_ns: exec_id * 1_000,
                        is_maker: true,
                    });
                    exec_id += 1;
                    expected_pos += if is_bid { qty } else { -qty };
                }
                VenueOutcome::CanceledOnVenue => {
                    // Absent from open_orders & recent_fills -> zombie locally.
                }
            }
        }

        reconciler.on_disconnect();
        let snap = ExchangeSnapshot {
            open_orders: &open_orders,
            recent_fills: &recent_fills,
            exchange_net_position: Some(expected_pos),
        };
        let rep1 = reconciler.reconcile(&mut oms, &ks, &snap);
        assert_eq!(reconciler.state(), ReconcileState::Synced);
        assert_eq!(rep1.position_drift, 0);
        assert!(!rep1.kill_switch_tripped);
        assert!(!ks.is_tripped());
        assert_eq!(oms.net_position(), expected_pos);
        assert_eq!(oms.active_count(), open_orders.len());
        for eo in &open_orders {
            let local = oms.get_active(eo.cl_ord_id).unwrap();
            assert_eq!(local.filled_qty, eo.filled_qty);
        }

        // Second pass with same snapshot is strictly idempotent.
        let rep2 = reconciler.reconcile(&mut oms, &ks, &snap);
        assert_eq!(rep2.applied_fills, 0);
        assert_eq!(rep2.canceled_zombies, 0);
        assert_eq!(rep2.position_drift, 0);
        assert_eq!(oms.net_position(), expected_pos);
    }
}
