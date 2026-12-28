use lob_engine::book::{BookLevel, L3Book, L3Error, L3ExecResult, L3Order, OrderId};
use lob_engine::core::{Price, Qty, Side};
use proptest::prelude::*;
use std::collections::{BTreeMap, HashMap, VecDeque};

#[derive(Clone, Debug)]
enum Action {
    Add {
        id: u64,
        side: Side,
        price: Price,
        qty: Qty,
    },
    Cancel {
        pick: usize,
        id: u64,
    },
    ModifyReduce {
        pick: usize,
        delta: i64,
    },
    ModifyIncrease {
        pick: usize,
        delta: i64,
    },
    ModifyReprice {
        pick: usize,
        price: Price,
        qty: Qty,
    },
    ExecuteOrder {
        pick: usize,
        qty: Qty,
    },
    ExecuteHead {
        side: Side,
        price: Price,
        qty: Qty,
    },
    Clear,
}

fn side_strategy() -> impl Strategy<Value = Side> {
    prop_oneof![Just(Side::Bid), Just(Side::Ask)]
}

fn price_strategy() -> impl Strategy<Value = Price> {
    prop_oneof![
        8 => (-15i64..=15i64).prop_map(|d| Price(100_000 + d)),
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
        12 => (1i64..=200i64).prop_map(Qty),
        1 => Just(Qty(0)),
        1 => (-5i64..=-1i64).prop_map(Qty),
    ]
}

fn id_strategy() -> impl Strategy<Value = u64> {
    prop_oneof![
        12 => 1u64..10_000u64,
        1 => Just(0u64),
        1 => Just(u64::MAX),
    ]
}

fn action_strategy() -> impl Strategy<Value = Action> {
    prop_oneof![
        10 => (id_strategy(), side_strategy(), price_strategy(), qty_strategy())
            .prop_map(|(id, side, price, qty)| Action::Add { id, side, price, qty }),
        5 => (any::<usize>(), id_strategy()).prop_map(|(pick, id)| Action::Cancel { pick, id }),
        4 => (any::<usize>(), 0i64..=50i64)
            .prop_map(|(pick, delta)| Action::ModifyReduce { pick, delta }),
        4 => (any::<usize>(), 1i64..=50i64)
            .prop_map(|(pick, delta)| Action::ModifyIncrease { pick, delta }),
        4 => (any::<usize>(), price_strategy(), qty_strategy())
            .prop_map(|(pick, price, qty)| Action::ModifyReprice { pick, price, qty }),
        4 => (any::<usize>(), qty_strategy()).prop_map(|(pick, qty)| Action::ExecuteOrder { pick, qty }),
        3 => (side_strategy(), price_strategy(), qty_strategy())
            .prop_map(|(side, price, qty)| Action::ExecuteHead { side, price, qty }),
        1 => Just(Action::Clear),
    ]
}

/// Naive reference L3 book (`BTreeMap<Price, VecDeque<(OrderId, Qty)>>`).
struct RefL3Book {
    max_orders: usize,
    bids: BTreeMap<Price, VecDeque<(OrderId, Qty)>>,
    asks: BTreeMap<Price, VecDeque<(OrderId, Qty)>>,
    index: HashMap<OrderId, (Side, Price)>,
}

impl RefL3Book {
    fn new(max_orders: usize) -> Self {
        Self {
            max_orders,
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            index: HashMap::new(),
        }
    }

    fn best_bid_price(&self) -> Option<Price> {
        self.bids.keys().next_back().copied()
    }

    fn best_ask_price(&self) -> Option<Price> {
        self.asks.keys().next().copied()
    }

    fn best_bid(&self) -> Option<BookLevel> {
        self.bids.iter().next_back().map(|(&price, q)| BookLevel {
            price,
            qty: Qty(q.iter().map(|(_, qty)| qty.0).sum()),
        })
    }

    fn best_ask(&self) -> Option<BookLevel> {
        self.asks.iter().next().map(|(&price, q)| BookLevel {
            price,
            qty: Qty(q.iter().map(|(_, qty)| qty.0).sum()),
        })
    }

    fn map_mut(&mut self, side: Side) -> &mut BTreeMap<Price, VecDeque<(OrderId, Qty)>> {
        match side {
            Side::Bid => &mut self.bids,
            Side::Ask => &mut self.asks,
        }
    }

    fn check_cross(&self, side: Side, price: Price) -> Result<(), L3Error> {
        match side {
            Side::Bid => {
                if let Some(a) = self.best_ask_price()
                    && price.0 >= a.0
                {
                    return Err(L3Error::CrossedBook {
                        side,
                        price,
                        opposite_best: a,
                    });
                }
            }
            Side::Ask => {
                if let Some(b) = self.best_bid_price()
                    && price.0 <= b.0
                {
                    return Err(L3Error::CrossedBook {
                        side,
                        price,
                        opposite_best: b,
                    });
                }
            }
        }
        Ok(())
    }

    fn add_order(
        &mut self,
        order_id: OrderId,
        side: Side,
        price: Price,
        qty: Qty,
    ) -> Result<(), L3Error> {
        if !qty.is_positive() {
            return Err(L3Error::InvalidQty { qty: qty.0 });
        }
        if self.index.len() >= self.max_orders {
            return Err(L3Error::CapacityFull {
                max: self.max_orders,
            });
        }
        if self.index.contains_key(&order_id) {
            return Err(L3Error::DuplicateOrderId(order_id));
        }
        self.check_cross(side, price)?;
        self.map_mut(side)
            .entry(price)
            .or_default()
            .push_back((order_id, qty));
        self.index.insert(order_id, (side, price));
        Ok(())
    }

    fn cancel_order(&mut self, order_id: OrderId) -> Result<L3Order, L3Error> {
        let (side, price) = self
            .index
            .remove(&order_id)
            .ok_or(L3Error::UnknownOrder(order_id))?;
        let map = self.map_mut(side);
        let q = map.get_mut(&price).unwrap();
        let pos = q.iter().position(|(id, _)| *id == order_id).unwrap();
        let (_, qty) = q.remove(pos).unwrap();
        if q.is_empty() {
            map.remove(&price);
        }
        Ok(L3Order {
            order_id,
            side,
            price,
            qty,
        })
    }

    fn modify_order(
        &mut self,
        order_id: OrderId,
        new_price: Price,
        new_qty: Qty,
    ) -> Result<(), L3Error> {
        if !new_qty.is_positive() {
            return Err(L3Error::InvalidQty { qty: new_qty.0 });
        }
        let &(side, old_price) = self
            .index
            .get(&order_id)
            .ok_or(L3Error::UnknownOrder(order_id))?;
        if new_price == old_price {
            let q = self.map_mut(side).get_mut(&old_price).unwrap();
            let pos = q.iter().position(|(id, _)| *id == order_id).unwrap();
            let old_qty = q[pos].1;
            if new_qty.0 <= old_qty.0 {
                q[pos].1 = new_qty;
            } else {
                q.remove(pos);
                q.push_back((order_id, new_qty));
            }
            return Ok(());
        }
        self.check_cross(side, new_price)?;
        let map = self.map_mut(side);
        let old_q = map.get_mut(&old_price).unwrap();
        let pos = old_q.iter().position(|(id, _)| *id == order_id).unwrap();
        old_q.remove(pos);
        if old_q.is_empty() {
            map.remove(&old_price);
        }
        map.entry(new_price)
            .or_default()
            .push_back((order_id, new_qty));
        self.index.insert(order_id, (side, new_price));
        Ok(())
    }

    fn execute_order(&mut self, order_id: OrderId, exec_qty: Qty) -> Result<L3ExecResult, L3Error> {
        if !exec_qty.is_positive() {
            return Err(L3Error::InvalidQty { qty: exec_qty.0 });
        }
        let &(side, price) = self
            .index
            .get(&order_id)
            .ok_or(L3Error::UnknownOrder(order_id))?;
        let map = self.map_mut(side);
        let q = map.get_mut(&price).unwrap();
        let pos = q.iter().position(|(id, _)| *id == order_id).unwrap();
        let order_qty = q[pos].1;
        if exec_qty.0 > order_qty.0 {
            return Err(L3Error::OverExecute {
                exec_qty: exec_qty.0,
                order_qty: order_qty.0,
            });
        }
        let remaining = Qty(order_qty.0 - exec_qty.0);
        if remaining.is_zero() {
            q.remove(pos);
            if q.is_empty() {
                map.remove(&price);
            }
            self.index.remove(&order_id);
            Ok(L3ExecResult {
                order_id,
                side,
                price,
                executed_qty: exec_qty,
                remaining_qty: Qty::ZERO,
                fully_filled: true,
            })
        } else {
            q[pos].1 = remaining;
            Ok(L3ExecResult {
                order_id,
                side,
                price,
                executed_qty: exec_qty,
                remaining_qty: remaining,
                fully_filled: false,
            })
        }
    }

    fn execute_head(
        &mut self,
        side: Side,
        price: Price,
        exec_qty: Qty,
    ) -> Result<L3ExecResult, L3Error> {
        let head_id = self
            .map_mut(side)
            .get(&price)
            .and_then(|q| q.front())
            .map(|(id, _)| *id)
            .ok_or(L3Error::EmptyLevel { side, price })?;
        self.execute_order(head_id, exec_qty)
    }

    fn clear(&mut self) {
        self.bids.clear();
        self.asks.clear();
        self.index.clear();
    }

    fn assert_matches(&self, book: &L3Book, step: usize) {
        if let (Some(b), Some(a)) = (self.best_bid_price(), self.best_ask_price()) {
            assert!(b.0 < a.0, "step {step}: crossed ref {b:?} >= {a:?}");
        }
        assert_eq!(book.best_bid(), self.best_bid(), "step {step}: best_bid");
        assert_eq!(book.best_ask(), self.best_ask(), "step {step}: best_ask");
        assert_eq!(book.bid_depth(), self.bids.len(), "step {step}: bid_depth");
        assert_eq!(book.ask_depth(), self.asks.len(), "step {step}: ask_depth");
        assert_eq!(
            book.active_orders(),
            self.index.len(),
            "step {step}: active_orders"
        );

        let mut buf = Vec::new();
        for (side, map) in [(Side::Bid, &self.bids), (Side::Ask, &self.asks)] {
            for (&price, queue) in map {
                let ref_vec: Vec<(OrderId, Qty)> = queue.iter().copied().collect();
                let ref_total: i64 = ref_vec.iter().map(|(_, q)| q.0).sum();
                assert_eq!(
                    book.qty_at(side, price),
                    Qty(ref_total),
                    "step {step}: qty_at {side:?} {price:?}"
                );
                assert_eq!(
                    book.order_count_at(side, price),
                    ref_vec.len() as u32,
                    "step {step}: order_count_at {side:?} {price:?}"
                );

                buf.resize(ref_vec.len() + 2, (OrderId(0), Qty::ZERO));
                let n = book.level_orders(side, price, &mut buf);
                assert_eq!(
                    &buf[..n],
                    ref_vec.as_slice(),
                    "step {step}: FIFO mismatch {side:?} {price:?}"
                );

                let mut ahead = 0i64;
                for &(oid, qty) in &ref_vec {
                    assert_eq!(
                        book.qty_ahead(oid),
                        Some(Qty(ahead)),
                        "step {step}: qty_ahead {oid:?}"
                    );
                    assert_eq!(
                        book.get_order(oid),
                        Some(L3Order {
                            order_id: oid,
                            side,
                            price,
                            qty
                        }),
                        "step {step}: get_order {oid:?}"
                    );
                    ahead += qty.0;
                }
            }
        }
    }
}

fn pick_existing(ids: &[OrderId], pick: usize) -> Option<OrderId> {
    if ids.is_empty() {
        None
    } else {
        Some(ids[pick % ids.len()])
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(320))]

    #[test]
    fn l3_book_matches_naive_ref_bit_exact(
        actions in prop::collection::vec(action_strategy(), 1..=200)
    ) {
        let mut book = L3Book::with_capacity_and_window(256, 4096);
        let mut reference = RefL3Book::new(256);
        let mut live_ids: Vec<OrderId> = Vec::new();

        for (step, action) in actions.into_iter().enumerate() {
            match action {
                Action::Add { id, side, price, qty } => {
                    let oid = OrderId(id);
                    let rb = book.add_order(oid, side, price, qty);
                    let rr = reference.add_order(oid, side, price, qty);
                    assert_eq!(rb, rr, "step {step}: add error mismatch");
                    if rb.is_ok() {
                        live_ids.push(oid);
                    }
                }
                Action::Cancel { pick, id } => {
                    let oid = pick_existing(&live_ids, pick).unwrap_or(OrderId(id));
                    let rb = book.cancel_order(oid);
                    let rr = reference.cancel_order(oid);
                    assert_eq!(rb, rr, "step {step}: cancel mismatch");
                    if rb.is_ok() {
                        live_ids.retain(|x| *x != oid);
                    }
                }
                Action::ModifyReduce { pick, delta } => {
                    if let Some(oid) = pick_existing(&live_ids, pick) {
                        let cur = book.get_order(oid).unwrap();
                        let new_qty = Qty(cur.qty.0 - delta);
                        let rb = book.modify_order(oid, cur.price, new_qty);
                        let rr = reference.modify_order(oid, cur.price, new_qty);
                        assert_eq!(rb, rr, "step {step}: modify_reduce mismatch");
                    }
                }
                Action::ModifyIncrease { pick, delta } => {
                    if let Some(oid) = pick_existing(&live_ids, pick) {
                        let cur = book.get_order(oid).unwrap();
                        let new_qty = Qty(cur.qty.0 + delta);
                        let rb = book.modify_order(oid, cur.price, new_qty);
                        let rr = reference.modify_order(oid, cur.price, new_qty);
                        assert_eq!(rb, rr, "step {step}: modify_increase mismatch");
                    }
                }
                Action::ModifyReprice { pick, price, qty } => {
                    if let Some(oid) = pick_existing(&live_ids, pick) {
                        let rb = book.modify_order(oid, price, qty);
                        let rr = reference.modify_order(oid, price, qty);
                        assert_eq!(rb, rr, "step {step}: modify_reprice mismatch");
                    }
                }
                Action::ExecuteOrder { pick, qty } => {
                    if let Some(oid) = pick_existing(&live_ids, pick) {
                        let rb = book.execute_order(oid, qty);
                        let rr = reference.execute_order(oid, qty);
                        assert_eq!(rb, rr, "step {step}: execute_order mismatch");
                        if let Ok(res) = rb
                            && res.fully_filled
                        {
                            live_ids.retain(|x| *x != oid);
                        }
                    }
                }
                Action::ExecuteHead { side, price, qty } => {
                    let rb = book.execute_head(side, price, qty);
                    let rr = reference.execute_head(side, price, qty);
                    assert_eq!(rb, rr, "step {step}: execute_head mismatch");
                    if let Ok(res) = rb
                        && res.fully_filled
                    {
                        live_ids.retain(|x| *x != res.order_id);
                    }
                }
                Action::Clear => {
                    book.clear();
                    reference.clear();
                    live_ids.clear();
                }
            }
            reference.assert_matches(&book, step);
        }
    }
}
