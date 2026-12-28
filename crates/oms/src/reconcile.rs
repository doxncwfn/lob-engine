use crate::oms::Oms;
use crate::order::{ClOrdId, OrderState};
use crate::risk::KillSwitch;
use lob_core::{Price, Qty, Side};
use std::collections::HashSet;

/// Deterministic execution reconciliation state machine.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ReconcileState {
    Synced,
    Disconnected,
    Reconciling,
    DriftHalted,
}

/// Venue open-order snapshot entry returned after reconnect.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct ExchangeOpenOrder {
    pub cl_ord_id: ClOrdId,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
    pub filled_qty: Qty,
}

/// Venue execution fill entry returned after reconnect.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct ExchangeFill {
    pub exec_id: u64,
    pub cl_ord_id: ClOrdId,
    pub price: Price,
    pub qty: Qty,
    pub ts_ns: u64,
    pub is_maker: bool,
}

/// Venue state snapshot used to reconcile local `Oms` after disconnect.
#[derive(Copy, Clone, Debug)]
pub struct ExchangeSnapshot<'a> {
    pub open_orders: &'a [ExchangeOpenOrder],
    pub recent_fills: &'a [ExchangeFill],
    pub exchange_net_position: Option<i64>,
}

/// Summary of actions taken during a single reconciliation pass.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct ReconcileReport {
    pub applied_fills: usize,
    pub duplicate_fills_ignored: usize,
    pub acked_orders: usize,
    pub duplicate_acks_ignored: usize,
    pub canceled_zombies: usize,
    pub unknown_exchange_orders: usize,
    pub position_drift: i64,
    pub kill_switch_tripped: bool,
}

/// Deterministic reconnect reconciliation FSM for `Oms`.
///
/// Cold-path (disconnect/reconnect recovery): reconciles missed fills, duplicate fills/acks,
/// zombie/expired local orders, untracked venue orders, and position drift.
pub struct ExecutionReconciler {
    state: ReconcileState,
    seen_exec_ids: HashSet<u64>,
}

impl Default for ExecutionReconciler {
    fn default() -> Self {
        Self::new()
    }
}

impl ExecutionReconciler {
    pub fn new() -> Self {
        Self {
            state: ReconcileState::Synced,
            seen_exec_ids: HashSet::new(),
        }
    }

    #[inline]
    pub fn state(&self) -> ReconcileState {
        self.state
    }

    /// Marks the session as disconnected (awaiting exchange snapshot on reconnect).
    #[inline]
    pub fn on_disconnect(&mut self) {
        if self.state != ReconcileState::DriftHalted {
            self.state = ReconcileState::Disconnected;
        }
    }

    /// Records an execution ID already processed on the live stream so reconnect
    /// snapshots do not double-apply it.
    #[inline]
    pub fn record_seen_exec(&mut self, exec_id: u64) -> bool {
        self.seen_exec_ids.insert(exec_id)
    }

    /// Reconciles local `oms` against an authoritative `ExchangeSnapshot`.
    /// Trips `kill_switch` and enters `ReconcileState::DriftHalted` if position drift
    /// or untracked venue orders remain after reconciliation.
    pub fn reconcile(
        &mut self,
        oms: &mut Oms,
        kill_switch: &KillSwitch,
        snap: &ExchangeSnapshot<'_>,
    ) -> ReconcileReport {
        self.state = ReconcileState::Reconciling;
        let mut report = ReconcileReport::default();

        // 1. Apply missed fills from `recent_fills` (deduplicated by `exec_id`).
        for f in snap.recent_fills {
            if !self.seen_exec_ids.insert(f.exec_id) {
                report.duplicate_fills_ignored += 1;
                continue;
            }
            if let Some(local) = oms.get_active(f.cl_ord_id) {
                let apply_qty = f.qty.0.min(local.leaves_qty().0);
                if apply_qty > 0
                    && oms
                        .on_fill(f.cl_ord_id, f.price, Qty(apply_qty), f.ts_ns, f.is_maker)
                        .is_ok()
                {
                    report.applied_fills += 1;
                }
            }
        }

        // 2. Reconcile open orders: ack PendingNew, ignore duplicate acks, catch up
        //    any cumulative filled_qty gap, and flag unknown exchange orders.
        let mut open_ids: HashSet<ClOrdId> = HashSet::with_capacity(snap.open_orders.len());
        for eo in snap.open_orders {
            open_ids.insert(eo.cl_ord_id);
            let Some(local) = oms.get_active(eo.cl_ord_id).copied() else {
                report.unknown_exchange_orders += 1;
                continue;
            };
            match local.state {
                OrderState::PendingNew => {
                    if oms.on_ack(eo.cl_ord_id).is_ok() {
                        report.acked_orders += 1;
                    }
                }
                OrderState::Open | OrderState::PartialFill => {
                    report.duplicate_acks_ignored += 1;
                }
                _ => {}
            }
            if eo.filled_qty.0 > local.filled_qty.0 {
                let delta = (eo.filled_qty.0 - local.filled_qty.0).min(local.leaves_qty().0);
                if delta > 0
                    && oms
                        .on_fill(eo.cl_ord_id, eo.price, Qty(delta), 0, true)
                        .is_ok()
                {
                    report.applied_fills += 1;
                }
            }
        }

        // 3. Cancel local zombie/expired orders absent from exchange open orders.
        let zombies: Vec<ClOrdId> = oms
            .iter_active()
            .filter(|o| !open_ids.contains(&o.cl_ord_id))
            .map(|o| o.cl_ord_id)
            .collect();
        for cid in zombies {
            if oms.on_cancel(cid).is_ok() {
                report.canceled_zombies += 1;
            }
        }

        // 4. Verify net position parity; halt via KillSwitch on drift or unknown orders.
        if let Some(ex_pos) = snap.exchange_net_position {
            report.position_drift = oms.net_position() - ex_pos;
        }
        if report.position_drift != 0 || report.unknown_exchange_orders > 0 {
            kill_switch.trip();
            report.kill_switch_tripped = true;
            self.state = ReconcileState::DriftHalted;
        } else {
            self.state = ReconcileState::Synced;
        }

        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::order::OrderRequest;
    use crate::risk::RiskConfig;
    use lob_core::SymbolId;

    fn req(id: u64, side: Side, price: i64, qty: i64) -> OrderRequest {
        OrderRequest {
            cl_ord_id: ClOrdId(id),
            symbol_id: SymbolId(1),
            side,
            price: Price(price),
            qty: Qty(qty),
        }
    }

    #[test]
    fn reconciles_missed_fills_zombies_duplicate_acks_and_drift() {
        let mut oms = Oms::new(32, RiskConfig::default());
        let ks = KillSwitch::new();
        let mut rec = ExecutionReconciler::new();

        // Order 1: PendingNew locally, Open + partially filled on exchange.
        oms.submit_order(req(1, Side::Bid, 10_000, 50), Some(20_000), &ks, 1_000)
            .unwrap();
        // Order 2: Open locally, canceled on exchange during disconnect (zombie).
        oms.submit_order(req(2, Side::Ask, 10_050, 20), Some(20_000), &ks, 2_000)
            .unwrap();
        oms.on_ack(ClOrdId(2)).unwrap();
        // Order 3: Open locally, fully filled during disconnect.
        oms.submit_order(req(3, Side::Bid, 10_000, 10), Some(20_000), &ks, 3_000)
            .unwrap();
        oms.on_ack(ClOrdId(3)).unwrap();

        rec.on_disconnect();
        assert_eq!(rec.state(), ReconcileState::Disconnected);

        let open_orders = [ExchangeOpenOrder {
            cl_ord_id: ClOrdId(1),
            side: Side::Bid,
            price: Price(10_000),
            qty: Qty(50),
            filled_qty: Qty(15),
        }];
        let recent_fills = [
            ExchangeFill {
                exec_id: 100,
                cl_ord_id: ClOrdId(1),
                price: Price(10_000),
                qty: Qty(15),
                ts_ns: 4_000,
                is_maker: true,
            },
            ExchangeFill {
                exec_id: 101,
                cl_ord_id: ClOrdId(3),
                price: Price(10_000),
                qty: Qty(10),
                ts_ns: 5_000,
                is_maker: true,
            },
        ];
        let snap = ExchangeSnapshot {
            open_orders: &open_orders,
            recent_fills: &recent_fills,
            exchange_net_position: Some(25),
        };

        let rep = rec.reconcile(&mut oms, &ks, &snap);
        assert_eq!(rec.state(), ReconcileState::Synced);
        assert_eq!(rep.applied_fills, 2);
        assert_eq!(rep.canceled_zombies, 1);
        assert_eq!(rep.position_drift, 0);
        assert!(!rep.kill_switch_tripped);
        assert_eq!(oms.net_position(), 25);
        assert_eq!(oms.active_count(), 1);
        assert_eq!(oms.get_active(ClOrdId(1)).unwrap().filled_qty, Qty(15));

        // Second pass with identical snapshot is idempotent.
        let rep2 = rec.reconcile(&mut oms, &ks, &snap);
        assert_eq!(rep2.applied_fills, 0);
        assert_eq!(rep2.duplicate_fills_ignored, 2);
        assert_eq!(rep2.duplicate_acks_ignored, 1);
        assert_eq!(rep2.canceled_zombies, 0);
        assert_eq!(rep2.position_drift, 0);

        // Position drift trips KillSwitch and halts.
        let drift_snap = ExchangeSnapshot {
            open_orders: &open_orders,
            recent_fills: &[],
            exchange_net_position: Some(99),
        };
        let rep3 = rec.reconcile(&mut oms, &ks, &drift_snap);
        assert_eq!(rec.state(), ReconcileState::DriftHalted);
        assert_eq!(rep3.position_drift, 25 - 99);
        assert!(rep3.kill_switch_tripped);
        assert!(ks.is_tripped());
    }
}
