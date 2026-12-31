use lob_book::L2Book;
use lob_core::{Price, Qty, Side};
use lob_oms::{ClOrdId, FillEvent, OrderRequest};

#[derive(Copy, Clone, Debug)]
struct RestingOrder {
    cl_ord_id: ClOrdId,
    side: Side,
    price: Price,
    leaves_qty: i64,
    qty_ahead: i64,
}

/// Conservative FIFO queue-position fill simulator for passive limit orders.
///
/// Assumptions (intentionally conservative — never optimistic):
/// - New passive limit orders join the **back** of the displayed queue (`qty_ahead = level_qty`).
/// - Book-delta reductions clamp `qty_ahead = min(qty_ahead, new_level_qty)` (cancels are
///   assumed to come from behind us unless total level size shrinks below `qty_ahead`).
/// - Trades at our resting price consume `qty_ahead` before filling our order.
/// - Trades strictly through our price fill our resting quantity immediately.
#[derive(Default)]
pub struct QueueFillSim {
    resting: Vec<RestingOrder>,
}

impl QueueFillSim {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            resting: Vec::with_capacity(cap),
        }
    }

    #[inline]
    pub fn resting_len(&self) -> usize {
        self.resting.len()
    }

    /// Processes a newly arrived order at the matching engine after `Δ_ord`.
    pub fn on_order_arrived(
        &mut self,
        req: &OrderRequest,
        book: &dyn L2Book,
        ts_ns: u64,
        fills: &mut Vec<FillEvent>,
    ) {
        let mut remaining = req.qty.0;

        // Check if marketable against displayed top-of-book (taker fill at opposite best).
        match req.side {
            Side::Bid => {
                if let Some(best_ask) = book.best_ask()
                    && req.price.0 >= best_ask.price.0
                {
                    let fill_qty = remaining.min(best_ask.qty.0);
                    if fill_qty > 0 {
                        fills.push(FillEvent {
                            cl_ord_id: req.cl_ord_id,
                            ts_ns,
                            side: Side::Bid,
                            price: best_ask.price,
                            qty: Qty(fill_qty),
                            is_maker: false,
                        });
                        remaining -= fill_qty;
                    }
                }
            }
            Side::Ask => {
                if let Some(best_bid) = book.best_bid()
                    && req.price.0 <= best_bid.price.0
                {
                    let fill_qty = remaining.min(best_bid.qty.0);
                    if fill_qty > 0 {
                        fills.push(FillEvent {
                            cl_ord_id: req.cl_ord_id,
                            ts_ns,
                            side: Side::Ask,
                            price: best_bid.price,
                            qty: Qty(fill_qty),
                            is_maker: false,
                        });
                        remaining -= fill_qty;
                    }
                }
            }
        }

        if remaining > 0 {
            let qty_ahead = book.qty_at(req.side, req.price).0.max(0);
            self.resting.push(RestingOrder {
                cl_ord_id: req.cl_ord_id,
                side: req.side,
                price: req.price,
                leaves_qty: remaining,
                qty_ahead,
            });
        }
    }

    /// Updates conservative `qty_ahead` bounds after a book level quantity update.
    #[inline]
    pub fn on_book_delta(&mut self, side: Side, price: Price, new_qty: Qty) {
        let cap = new_qty.0.max(0);
        for order in &mut self.resting {
            if order.side == side && order.price == price && order.qty_ahead > cap {
                order.qty_ahead = cap;
            }
        }
    }

    /// Clamps conservative `qty_ahead` bounds against a full book snapshot replacement
    /// (used by snapshot-only venues such as Hyperliquid `l2Book`).
    #[inline]
    pub fn on_book_snapshot(&mut self, book: &dyn L2Book) {
        for order in &mut self.resting {
            let cap = book.qty_at(order.side, order.price).0.max(0);
            if order.qty_ahead > cap {
                order.qty_ahead = cap;
            }
        }
    }

    /// Advances resting queue positions and generates conservative maker fills from a trade print.
    pub fn on_trade(&mut self, trade_price: Price, trade_qty: Qty, ts_ns: u64, fills: &mut Vec<FillEvent>) {
        if trade_qty.0 <= 0 || self.resting.is_empty() {
            return;
        }
        let mut idx = 0;
        while idx < self.resting.len() {
            let mut order = self.resting[idx];
            let filled = match order.side {
                Side::Bid => {
                    if trade_price.0 < order.price.0 {
                        order.leaves_qty.min(trade_qty.0)
                    } else if trade_price.0 == order.price.0 {
                        let rem = (trade_qty.0 - order.qty_ahead).max(0);
                        order.qty_ahead = (order.qty_ahead - trade_qty.0).max(0);
                        order.leaves_qty.min(rem)
                    } else {
                        0
                    }
                }
                Side::Ask => {
                    if trade_price.0 > order.price.0 {
                        order.leaves_qty.min(trade_qty.0)
                    } else if trade_price.0 == order.price.0 {
                        let rem = (trade_qty.0 - order.qty_ahead).max(0);
                        order.qty_ahead = (order.qty_ahead - trade_qty.0).max(0);
                        order.leaves_qty.min(rem)
                    } else {
                        0
                    }
                }
            };

            if filled > 0 {
                order.leaves_qty -= filled;
                fills.push(FillEvent {
                    cl_ord_id: order.cl_ord_id,
                    ts_ns,
                    side: order.side,
                    price: order.price,
                    qty: Qty(filled),
                    is_maker: true,
                });
            }

            if order.leaves_qty == 0 {
                self.resting.remove(idx);
            } else {
                self.resting[idx] = order;
                idx += 1;
            }
        }
    }

    pub fn cancel_order(&mut self, cl_ord_id: ClOrdId) -> bool {
        if let Some(pos) = self.resting.iter().position(|o| o.cl_ord_id == cl_ord_id) {
            self.resting.remove(pos);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lob_book::FlatBook;
    use lob_core::SymbolId;

    #[test]
    fn conservative_queue_tracks_qty_ahead() {
        let mut book = FlatBook::<5>::with_window(4096);
        book.apply_snapshot(
            &[(Price(100), Qty(10))],
            &[(Price(102), Qty(10))],
            1,
        )
        .unwrap();

        let mut sim = QueueFillSim::with_capacity(8);
        let mut fills = Vec::new();
        let req = OrderRequest {
            cl_ord_id: ClOrdId(1),
            symbol_id: SymbolId(1),
            side: Side::Bid,
            price: Price(100),
            qty: Qty(5),
        };
        sim.on_order_arrived(&req, &book, 10, &mut fills);
        assert!(fills.is_empty());

        // Trade of 7 lots at 100 leaves 3 ahead -> zero fill yet.
        sim.on_trade(Price(100), Qty(7), 20, &mut fills);
        assert!(fills.is_empty());

        // Trade of 5 lots at 100 clears 3 ahead and fills 2 lots.
        sim.on_trade(Price(100), Qty(5), 30, &mut fills);
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].qty, Qty(2));
        assert!(fills[0].is_maker);

        // Trade strictly through (price 99) fills remaining 3 lots at resting price 100.
        sim.on_trade(Price(99), Qty(10), 40, &mut fills);
        assert_eq!(fills.len(), 2);
        assert_eq!(fills[1].qty, Qty(3));
        assert_eq!(fills[1].price, Price(100));
        assert_eq!(sim.resting_len(), 0);
    }

    #[test]
    fn on_book_snapshot_clamps_qty_ahead() {
        let mut book = FlatBook::<5>::with_window(4096);
        book.apply_snapshot(&[(Price(100), Qty(20))], &[(Price(102), Qty(20))], 1)
            .unwrap();
        let mut sim = QueueFillSim::with_capacity(4);
        let mut fills = Vec::new();
        let req = OrderRequest {
            cl_ord_id: ClOrdId(7),
            symbol_id: SymbolId(1),
            side: Side::Bid,
            price: Price(100),
            qty: Qty(5),
        };
        sim.on_order_arrived(&req, &book, 10, &mut fills);
        assert!(fills.is_empty());

        // Snapshot shrinks displayed queue at 100 from 20 -> 4.
        book.apply_snapshot(&[(Price(100), Qty(4))], &[(Price(102), Qty(20))], 2)
            .unwrap();
        sim.on_book_snapshot(&book);

        // Trade of 6 now clears 4 ahead and fills 2 lots.
        sim.on_trade(Price(100), Qty(6), 20, &mut fills);
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].qty, Qty(2));
    }
}
