use lob_book::{L3Book, L3Error, OrderId};
use lob_core::{Price, Qty, Side};
use thiserror::Error;

/// Zero-copy, `Copy`-only L3 event decoded directly from NASDAQ ITCH 5.0 bytes.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum L3Event {
    AddOrder {
        stock_locate: u16,
        ts_ns: u64,
        order_id: OrderId,
        side: Side,
        qty: Qty,
        price: Price,
        stock: [u8; 8],
    },
    OrderExecuted {
        stock_locate: u16,
        ts_ns: u64,
        order_id: OrderId,
        executed_qty: Qty,
        match_number: u64,
        exec_price: Option<Price>,
    },
    OrderCancel {
        stock_locate: u16,
        ts_ns: u64,
        order_id: OrderId,
        canceled_qty: Qty,
    },
    OrderDelete {
        stock_locate: u16,
        ts_ns: u64,
        order_id: OrderId,
    },
    OrderReplace {
        stock_locate: u16,
        ts_ns: u64,
        orig_order_id: OrderId,
        new_order_id: OrderId,
        new_qty: Qty,
        new_price: Price,
    },
}

/// Zero-allocation error type for ITCH 5.0 decoding.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Error)]
pub enum ItchError {
    #[error("empty ITCH buffer")]
    Empty,

    #[error("truncated ITCH message: need {needed} bytes, got {got}")]
    Truncated { needed: usize, got: usize },

    #[error("unsupported ITCH message type: 0x{msg_type:02x}")]
    UnsupportedType { msg_type: u8 },

    #[error("invalid ITCH buy/sell indicator: 0x{byte:02x}")]
    InvalidSide { byte: u8 },
}

#[inline]
fn read_u16_be(buf: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn read_u32_be(buf: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn read_u48_be(buf: &[u8], off: usize) -> u64 {
    u64::from_be_bytes([
        0,
        0,
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
    ])
}

#[inline]
fn read_u64_be(buf: &[u8], off: usize) -> u64 {
    u64::from_be_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

#[inline]
fn read_stock8(buf: &[u8], off: usize) -> [u8; 8] {
    [
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ]
}

#[inline]
fn decode_side(b: u8) -> Result<Side, ItchError> {
    match b {
        b'B' => Ok(Side::Bid),
        b'S' => Ok(Side::Ask),
        byte => Err(ItchError::InvalidSide { byte }),
    }
}

/// Parses a single unframed NASDAQ ITCH 5.0 message directly from `&[u8]` with zero heap
/// allocations, returning `(L3Event, bytes_consumed)`.
///
/// Supported message types: `'A'` (AddOrder, 36B), `'F'` (AddOrderWithMpid, 40B),
/// `'E'` (OrderExecuted, 31B), `'C'` (OrderExecutedWithPrice, 36B),
/// `'X'` (OrderCancel, 23B), `'D'` (OrderDelete, 19B), `'U'` (OrderReplace, 35B).
#[inline]
pub fn parse_itch_message(buf: &[u8]) -> Result<(L3Event, usize), ItchError> {
    let Some(&msg_type) = buf.first() else {
        return Err(ItchError::Empty);
    };
    match msg_type {
        b'A' | b'F' => {
            let needed = if msg_type == b'A' { 36 } else { 40 };
            if buf.len() < needed {
                return Err(ItchError::Truncated {
                    needed,
                    got: buf.len(),
                });
            }
            let ev = L3Event::AddOrder {
                stock_locate: read_u16_be(buf, 1),
                ts_ns: read_u48_be(buf, 5),
                order_id: OrderId(read_u64_be(buf, 11)),
                side: decode_side(buf[19])?,
                qty: Qty(i64::from(read_u32_be(buf, 20))),
                stock: read_stock8(buf, 24),
                price: Price(i64::from(read_u32_be(buf, 32))),
            };
            Ok((ev, needed))
        }
        b'E' => {
            const NEEDED: usize = 31;
            if buf.len() < NEEDED {
                return Err(ItchError::Truncated {
                    needed: NEEDED,
                    got: buf.len(),
                });
            }
            let ev = L3Event::OrderExecuted {
                stock_locate: read_u16_be(buf, 1),
                ts_ns: read_u48_be(buf, 5),
                order_id: OrderId(read_u64_be(buf, 11)),
                executed_qty: Qty(i64::from(read_u32_be(buf, 19))),
                match_number: read_u64_be(buf, 23),
                exec_price: None,
            };
            Ok((ev, NEEDED))
        }
        b'C' => {
            const NEEDED: usize = 36;
            if buf.len() < NEEDED {
                return Err(ItchError::Truncated {
                    needed: NEEDED,
                    got: buf.len(),
                });
            }
            let ev = L3Event::OrderExecuted {
                stock_locate: read_u16_be(buf, 1),
                ts_ns: read_u48_be(buf, 5),
                order_id: OrderId(read_u64_be(buf, 11)),
                executed_qty: Qty(i64::from(read_u32_be(buf, 19))),
                match_number: read_u64_be(buf, 23),
                exec_price: Some(Price(i64::from(read_u32_be(buf, 32)))),
            };
            Ok((ev, NEEDED))
        }
        b'X' => {
            const NEEDED: usize = 23;
            if buf.len() < NEEDED {
                return Err(ItchError::Truncated {
                    needed: NEEDED,
                    got: buf.len(),
                });
            }
            let ev = L3Event::OrderCancel {
                stock_locate: read_u16_be(buf, 1),
                ts_ns: read_u48_be(buf, 5),
                order_id: OrderId(read_u64_be(buf, 11)),
                canceled_qty: Qty(i64::from(read_u32_be(buf, 19))),
            };
            Ok((ev, NEEDED))
        }
        b'D' => {
            const NEEDED: usize = 19;
            if buf.len() < NEEDED {
                return Err(ItchError::Truncated {
                    needed: NEEDED,
                    got: buf.len(),
                });
            }
            let ev = L3Event::OrderDelete {
                stock_locate: read_u16_be(buf, 1),
                ts_ns: read_u48_be(buf, 5),
                order_id: OrderId(read_u64_be(buf, 11)),
            };
            Ok((ev, NEEDED))
        }
        b'U' => {
            const NEEDED: usize = 35;
            if buf.len() < NEEDED {
                return Err(ItchError::Truncated {
                    needed: NEEDED,
                    got: buf.len(),
                });
            }
            let ev = L3Event::OrderReplace {
                stock_locate: read_u16_be(buf, 1),
                ts_ns: read_u48_be(buf, 5),
                orig_order_id: OrderId(read_u64_be(buf, 11)),
                new_order_id: OrderId(read_u64_be(buf, 19)),
                new_qty: Qty(i64::from(read_u32_be(buf, 27))),
                new_price: Price(i64::from(read_u32_be(buf, 31))),
            };
            Ok((ev, NEEDED))
        }
        other => Err(ItchError::UnsupportedType { msg_type: other }),
    }
}

/// Parses a 2-byte big-endian length-prefixed ITCH 5.0 frame (MoldUDP64 / SoupBinTCP format),
/// returning `(L3Event, total_bytes_consumed_including_prefix)`.
#[inline]
pub fn parse_itch_framed(buf: &[u8]) -> Result<(L3Event, usize), ItchError> {
    if buf.len() < 2 {
        return Err(ItchError::Truncated {
            needed: 2,
            got: buf.len(),
        });
    }
    let msg_len = usize::from(read_u16_be(buf, 0));
    let total = 2 + msg_len;
    if buf.len() < total {
        return Err(ItchError::Truncated {
            needed: total,
            got: buf.len(),
        });
    }
    let (ev, _) = parse_itch_message(&buf[2..total])?;
    Ok((ev, total))
}

/// Applies a decoded ITCH 5.0 `L3Event` directly to an `L3Book` with zero heap allocations.
#[inline]
pub fn apply_itch_event(book: &mut L3Book, ev: L3Event) -> Result<(), L3Error> {
    match ev {
        L3Event::AddOrder {
            order_id,
            side,
            price,
            qty,
            ..
        } => book.add_order(order_id, side, price, qty),
        L3Event::OrderExecuted {
            order_id,
            executed_qty,
            ..
        } => {
            book.execute_order(order_id, executed_qty)?;
            Ok(())
        }
        L3Event::OrderCancel {
            order_id,
            canceled_qty,
            ..
        } => {
            let cur = book
                .get_order(order_id)
                .ok_or(L3Error::UnknownOrder(order_id))?;
            let rem = cur.qty.0 - canceled_qty.0;
            if rem <= 0 {
                book.cancel_order(order_id)?;
                Ok(())
            } else {
                book.modify_order(order_id, cur.price, Qty(rem))
            }
        }
        L3Event::OrderDelete { order_id, .. } => {
            book.cancel_order(order_id)?;
            Ok(())
        }
        L3Event::OrderReplace {
            orig_order_id,
            new_order_id,
            new_qty,
            new_price,
            ..
        } => {
            let old = book.cancel_order(orig_order_id)?;
            book.add_order(new_order_id, old.side, new_price, new_qty)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lob_book::BookLevel;

    fn write_u48_be(out: &mut [u8], ts: u64) {
        let b = ts.to_be_bytes();
        out[..6].copy_from_slice(&b[2..8]);
    }

    fn encode_add(order_id: u64, side: u8, shares: u32, price: u32) -> [u8; 36] {
        let mut b = [0u8; 36];
        b[0] = b'A';
        b[1..3].copy_from_slice(&7u16.to_be_bytes());
        write_u48_be(&mut b[5..11], 123_456_789);
        b[11..19].copy_from_slice(&order_id.to_be_bytes());
        b[19] = side;
        b[20..24].copy_from_slice(&shares.to_be_bytes());
        b[24..32].copy_from_slice(b"AAPL    ");
        b[32..36].copy_from_slice(&price.to_be_bytes());
        b
    }

    fn encode_exec(order_id: u64, shares: u32, match_no: u64) -> [u8; 31] {
        let mut b = [0u8; 31];
        b[0] = b'E';
        b[1..3].copy_from_slice(&7u16.to_be_bytes());
        write_u48_be(&mut b[5..11], 123_456_800);
        b[11..19].copy_from_slice(&order_id.to_be_bytes());
        b[19..23].copy_from_slice(&shares.to_be_bytes());
        b[23..31].copy_from_slice(&match_no.to_be_bytes());
        b
    }

    fn encode_cancel(order_id: u64, shares: u32) -> [u8; 23] {
        let mut b = [0u8; 23];
        b[0] = b'X';
        b[1..3].copy_from_slice(&7u16.to_be_bytes());
        write_u48_be(&mut b[5..11], 123_456_900);
        b[11..19].copy_from_slice(&order_id.to_be_bytes());
        b[19..23].copy_from_slice(&shares.to_be_bytes());
        b
    }

    fn encode_delete(order_id: u64) -> [u8; 19] {
        let mut b = [0u8; 19];
        b[0] = b'D';
        b[1..3].copy_from_slice(&7u16.to_be_bytes());
        write_u48_be(&mut b[5..11], 123_457_000);
        b[11..19].copy_from_slice(&order_id.to_be_bytes());
        b
    }

    fn encode_replace(orig: u64, new_id: u64, shares: u32, price: u32) -> [u8; 35] {
        let mut b = [0u8; 35];
        b[0] = b'U';
        b[1..3].copy_from_slice(&7u16.to_be_bytes());
        write_u48_be(&mut b[5..11], 123_457_100);
        b[11..19].copy_from_slice(&orig.to_be_bytes());
        b[19..27].copy_from_slice(&new_id.to_be_bytes());
        b[27..31].copy_from_slice(&shares.to_be_bytes());
        b[31..35].copy_from_slice(&price.to_be_bytes());
        b
    }

    #[test]
    fn parses_all_itch_subset_messages_and_drives_l3_book() {
        let mut book = L3Book::with_capacity_and_window(64, 4096);

        let add1 = encode_add(101, b'B', 100, 1_500_000);
        let (ev, n) = parse_itch_message(&add1).unwrap();
        assert_eq!(n, 36);
        apply_itch_event(&mut book, ev).unwrap();
        assert_eq!(
            book.best_bid(),
            Some(BookLevel {
                price: Price(1_500_000),
                qty: Qty(100)
            })
        );

        let exec = encode_exec(101, 40, 999);
        let (ev, n) = parse_itch_message(&exec).unwrap();
        assert_eq!(n, 31);
        apply_itch_event(&mut book, ev).unwrap();
        assert_eq!(book.qty_at(Side::Bid, Price(1_500_000)), Qty(60));

        let cancel = encode_cancel(101, 10);
        let (ev, n) = parse_itch_message(&cancel).unwrap();
        assert_eq!(n, 23);
        apply_itch_event(&mut book, ev).unwrap();
        assert_eq!(book.qty_at(Side::Bid, Price(1_500_000)), Qty(50));

        let rep = encode_replace(101, 102, 75, 1_500_100);
        let (ev, n) = parse_itch_message(&rep).unwrap();
        assert_eq!(n, 35);
        apply_itch_event(&mut book, ev).unwrap();
        assert_eq!(book.get_order(OrderId(101)), None);
        assert_eq!(
            book.best_bid(),
            Some(BookLevel {
                price: Price(1_500_100),
                qty: Qty(75)
            })
        );

        let del = encode_delete(102);
        let (ev, n) = parse_itch_message(&del).unwrap();
        assert_eq!(n, 19);
        apply_itch_event(&mut book, ev).unwrap();
        assert_eq!(book.best_bid(), None);
        assert_eq!(book.active_orders(), 0);

        // Framed round-trip.
        let mut framed = Vec::new();
        framed.extend_from_slice(&(add1.len() as u16).to_be_bytes());
        framed.extend_from_slice(&add1);
        let (fev, fn_bytes) = parse_itch_framed(&framed).unwrap();
        assert_eq!(fn_bytes, 38);
        assert!(matches!(fev, L3Event::AddOrder { order_id: OrderId(101), .. }));
    }
}
