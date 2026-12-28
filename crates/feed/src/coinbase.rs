use crate::decimal::parse_scaled_i64;
use crate::error::FeedError;
use crate::itch::{L3Event, apply_itch_event};
use lob_book::{L3Book, L3Error, OrderId};
use lob_core::{Price, Qty, Side};
use serde::Deserialize;
use std::borrow::Cow;

pub const COINBASE_WS_URL: &str = "wss://ws-feed.exchange.coinbase.com";

/// Builds the Coinbase Exchange `full` L3 channel subscribe payload.
pub fn coinbase_full_subscribe(product_id: &str) -> String {
    format!(r#"{{"type":"subscribe","product_ids":["{product_id}"],"channels":["full"]}}"#)
}

/// Deterministic zero-alloc FNV-1a 64-bit hash mapping Coinbase UUID strings to `OrderId`.
#[inline]
pub fn hash_coinbase_order_id(uuid: &str) -> OrderId {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in uuid.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    OrderId(h)
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum CoinbaseMsg<'a> {
    #[serde(rename = "open")]
    Open {
        #[serde(borrow)]
        order_id: Cow<'a, str>,
        #[serde(borrow)]
        side: Cow<'a, str>,
        #[serde(borrow)]
        price: Cow<'a, str>,
        #[serde(borrow)]
        remaining_size: Cow<'a, str>,
    },
    #[serde(rename = "done")]
    Done {
        #[serde(borrow)]
        order_id: Cow<'a, str>,
        #[serde(default, borrow)]
        reason: Option<Cow<'a, str>>,
    },
    #[serde(rename = "match")]
    Match {
        #[serde(borrow)]
        maker_order_id: Cow<'a, str>,
        #[serde(borrow)]
        size: Cow<'a, str>,
        #[serde(borrow)]
        price: Cow<'a, str>,
        #[serde(default)]
        trade_id: u64,
    },
    #[serde(rename = "change")]
    Change {
        #[serde(borrow)]
        order_id: Cow<'a, str>,
        #[serde(default, borrow)]
        price: Option<Cow<'a, str>>,
        #[serde(default, borrow)]
        new_size: Option<Cow<'a, str>>,
        #[serde(default, borrow)]
        old_size: Option<Cow<'a, str>>,
    },
    #[serde(other)]
    Other,
}

#[inline]
fn parse_cb_side(s: &str) -> Result<Side, FeedError> {
    match s {
        "buy" => Ok(Side::Bid),
        "sell" => Ok(Side::Ask),
        other => Err(FeedError::JsonParse(format!("invalid Coinbase side: {other}"))),
    }
}

/// Parses a Coinbase Exchange `full` channel JSON frame into a `Copy` `L3Event`
/// (pure fixed-point integer math, zero `f64`, WASM-compatible).
pub fn parse_coinbase_full(
    raw: &str,
    price_decimals: u8,
    qty_decimals: u8,
) -> Result<Option<L3Event>, FeedError> {
    let msg: CoinbaseMsg<'_> = crate::json::from_str(raw).map_err(FeedError::JsonParse)?;
    match msg {
        CoinbaseMsg::Open {
            order_id,
            side,
            price,
            remaining_size,
        } => {
            let qty = Qty(parse_scaled_i64(&remaining_size, qty_decimals)?);
            if !qty.is_positive() {
                return Ok(None);
            }
            let px = Price(parse_scaled_i64(&price, price_decimals)?);
            Ok(Some(L3Event::AddOrder {
                stock_locate: 0,
                ts_ns: 0,
                order_id: hash_coinbase_order_id(&order_id),
                side: parse_cb_side(&side)?,
                qty,
                price: px,
                stock: *b"BTC-USD ",
            }))
        }
        CoinbaseMsg::Done { order_id, reason } => {
            let _ = reason;
            Ok(Some(L3Event::OrderDelete {
                stock_locate: 0,
                ts_ns: 0,
                order_id: hash_coinbase_order_id(&order_id),
            }))
        }
        CoinbaseMsg::Match {
            maker_order_id,
            size,
            price,
            trade_id,
        } => {
            let qty = Qty(parse_scaled_i64(&size, qty_decimals)?);
            if !qty.is_positive() {
                return Ok(None);
            }
            let px = Price(parse_scaled_i64(&price, price_decimals)?);
            Ok(Some(L3Event::OrderExecuted {
                stock_locate: 0,
                ts_ns: 0,
                order_id: hash_coinbase_order_id(&maker_order_id),
                executed_qty: qty,
                match_number: trade_id,
                exec_price: Some(px),
            }))
        }
        CoinbaseMsg::Change {
            order_id,
            price,
            new_size,
            old_size,
        } => {
            let (Some(px_s), Some(ns_s)) = (price, new_size) else {
                return Ok(None);
            };
            let new_q = Qty(parse_scaled_i64(&ns_s, qty_decimals)?);
            let oid = hash_coinbase_order_id(&order_id);
            if !new_q.is_positive() {
                return Ok(Some(L3Event::OrderDelete {
                    stock_locate: 0,
                    ts_ns: 0,
                    order_id: oid,
                }));
            }
            if let Some(os_s) = old_size {
                let old_q = Qty(parse_scaled_i64(&os_s, qty_decimals)?);
                if new_q.0 < old_q.0 {
                    return Ok(Some(L3Event::OrderCancel {
                        stock_locate: 0,
                        ts_ns: 0,
                        order_id: oid,
                        canceled_qty: Qty(old_q.0 - new_q.0),
                    }));
                }
            }
            let px = Price(parse_scaled_i64(&px_s, price_decimals)?);
            Ok(Some(L3Event::OrderReplace {
                stock_locate: 0,
                ts_ns: 0,
                orig_order_id: oid,
                new_order_id: oid,
                new_qty: new_q,
                new_price: px,
            }))
        }
        CoinbaseMsg::Other => Ok(None),
    }
}

/// Applies a live mid-stream `L3Event` (e.g. Coinbase `full` without an initial L3 snapshot)
/// into `L3Book`. Returns `true` if state mutated, safely ignoring unknown pre-connect orders
/// and evicting stale crossed opposite-side orders when the live mid moves.
pub fn apply_live_l3_event(book: &mut L3Book, ev: L3Event) -> bool {
    match apply_itch_event(book, ev) {
        Ok(()) => true,
        Err(L3Error::CrossedBook { side, price, .. }) => {
            let opp = side.opposite();
            let mut stale = [(OrderId(0), Qty::ZERO); 16];
            loop {
                let opp_best = match opp {
                    Side::Bid => book.best_bid().map(|l| l.price),
                    Side::Ask => book.best_ask().map(|l| l.price),
                };
                let Some(opx) = opp_best else { break };
                let crosses = match side {
                    Side::Bid => price.0 >= opx.0,
                    Side::Ask => price.0 <= opx.0,
                };
                if !crosses {
                    break;
                }
                let n = book.level_orders(opp, opx, &mut stale);
                if n == 0 {
                    break;
                }
                for &(oid, _) in &stale[..n] {
                    let _ = book.cancel_order(oid);
                }
            }
            apply_itch_event(book, ev).is_ok()
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lob_book::BookLevel;

    #[test]
    fn parses_coinbase_full_open_match_change_done_and_drives_l3() {
        let mut book = L3Book::with_capacity_and_window(128, 4096);

        let sub = coinbase_full_subscribe("BTC-USD");
        assert!(sub.contains(r#""channels":["full"]"#));

        let open_bid = r#"{"type":"open","side":"buy","price":"95000.50","order_id":"d50ec984-77a8-460a-b958-66f114b0de9b","remaining_size":"1.25000000","product_id":"BTC-USD","sequence":10,"time":"2026-12-28T00:00:00Z"}"#;
        let ev1 = parse_coinbase_full(open_bid, 2, 8).unwrap().unwrap();
        assert!(apply_live_l3_event(&mut book, ev1));
        assert_eq!(
            book.best_bid(),
            Some(BookLevel {
                price: Price(9_500_050),
                qty: Qty(125_000_000),
            })
        );

        let match_msg = r#"{"type":"match","trade_id":42,"maker_order_id":"d50ec984-77a8-460a-b958-66f114b0de9b","taker_order_id":"aaa","side":"buy","size":"0.25000000","price":"95000.50","product_id":"BTC-USD","sequence":11}"#;
        let ev2 = parse_coinbase_full(match_msg, 2, 8).unwrap().unwrap();
        assert!(apply_live_l3_event(&mut book, ev2));
        assert_eq!(book.qty_at(Side::Bid, Price(9_500_050)), Qty(100_000_000));

        let change_msg = r#"{"type":"change","order_id":"d50ec984-77a8-460a-b958-66f114b0de9b","new_size":"0.60000000","old_size":"1.00000000","price":"95000.50","side":"buy","product_id":"BTC-USD"}"#;
        let ev3 = parse_coinbase_full(change_msg, 2, 8).unwrap().unwrap();
        assert!(apply_live_l3_event(&mut book, ev3));
        assert_eq!(book.qty_at(Side::Bid, Price(9_500_050)), Qty(60_000_000));

        let done_msg = r#"{"type":"done","side":"buy","order_id":"d50ec984-77a8-460a-b958-66f114b0de9b","reason":"canceled","price":"95000.50","remaining_size":"0.60000000","product_id":"BTC-USD"}"#;
        let ev4 = parse_coinbase_full(done_msg, 2, 8).unwrap().unwrap();
        assert!(apply_live_l3_event(&mut book, ev4));
        assert_eq!(book.best_bid(), None);
        assert_eq!(book.active_orders(), 0);

        let received_msg = r#"{"type":"received","order_id":"xyz","order_type":"limit","size":"0.1","price":"95000.00","side":"buy","product_id":"BTC-USD"}"#;
        assert_eq!(parse_coinbase_full(received_msg, 2, 8).unwrap(), None);
    }
}
