use criterion::{Criterion, black_box, criterion_group, criterion_main};
use lob_engine::book::{L3Book, OrderId};
use lob_engine::core::{Price, Qty, Side};

const MID: i64 = 100_000;
const LEVELS: i64 = 500;
const ORDERS_PER_LEVEL: usize = 4;

fn seed_l3() -> (L3Book, Vec<OrderId>, u64) {
    let mut book = L3Book::with_capacity_and_window(16_384, 32_768);
    let mut ids = Vec::with_capacity((LEVELS as usize) * 2 * ORDERS_PER_LEVEL);
    let mut next_id = 1u64;
    for i in 1..=LEVELS {
        for _ in 0..ORDERS_PER_LEVEL {
            let oid = OrderId(next_id);
            next_id += 1;
            book.add_order(oid, Side::Bid, Price(MID - i), Qty(100))
                .unwrap();
            ids.push(oid);
        }
        for _ in 0..ORDERS_PER_LEVEL {
            let oid = OrderId(next_id);
            next_id += 1;
            book.add_order(oid, Side::Ask, Price(MID + i), Qty(100))
                .unwrap();
            ids.push(oid);
        }
    }
    (book, ids, next_id)
}

fn bench_l3_add_cancel(c: &mut Criterion) {
    let (mut book, _ids, mut next_id) = seed_l3();
    let mut i = 0u64;
    c.bench_function("l3_add_cancel", |b| {
        b.iter(|| {
            let oid = OrderId(next_id);
            next_id += 1;
            let off = 1 + (i % 25) as i64;
            i += 1;
            let price = Price(MID - off);
            black_box(book.add_order(oid, Side::Bid, price, Qty(50))).unwrap();
            black_box(book.cancel_order(oid)).unwrap();
        });
    });
}

fn bench_l3_modify_reduce(c: &mut Criterion) {
    let (mut book, ids, _next_id) = seed_l3();
    let target = ids[0];
    let mut qty = 1_000_000_000i64;
    book.modify_order(target, Price(MID - 1), Qty(qty)).unwrap();
    c.bench_function("l3_modify_reduce", |b| {
        b.iter(|| {
            qty -= 1;
            if qty <= 1 {
                qty = 1_000_000_000;
                book.modify_order(target, Price(MID - 1), Qty(qty)).unwrap();
                qty -= 1;
            }
            black_box(book.modify_order(target, Price(MID - 1), Qty(qty))).unwrap();
        });
    });
}

fn bench_l3_modify_increase(c: &mut Criterion) {
    let (mut book, ids, _next_id) = seed_l3();
    // Rotate through the 4 orders on MID-1 so each call unlinks a non-tail order and moves it to tail.
    let mut i = 0usize;
    let mut qty = 100i64;
    c.bench_function("l3_modify_increase", |b| {
        b.iter(|| {
            let target = ids[i & (ORDERS_PER_LEVEL - 1)];
            i += 1;
            qty += 1;
            if qty > 1_000_000_000 {
                qty = 100;
            }
            black_box(book.modify_order(target, Price(MID - 1), Qty(qty))).unwrap();
        });
    });
}

fn bench_l3_modify_reprice(c: &mut Criterion) {
    let (mut book, ids, _next_id) = seed_l3();
    let target = ids[0];
    let mut toggle = false;
    c.bench_function("l3_modify_reprice", |b| {
        b.iter(|| {
            toggle = !toggle;
            let px = if toggle {
                Price(MID - 2)
            } else {
                Price(MID - 1)
            };
            black_box(book.modify_order(target, px, Qty(100))).unwrap();
        });
    });
}

fn bench_l3_execute_partial_and_full(c: &mut Criterion) {
    let (mut book, _ids, mut next_id) = seed_l3();
    c.bench_function("l3_execute_partial_and_full", |b| {
        b.iter(|| {
            let oid = OrderId(next_id);
            next_id += 1;
            book.add_order(oid, Side::Bid, Price(MID - 1), Qty(100))
                .unwrap();
            black_box(book.execute_order(oid, Qty(40))).unwrap();
            black_box(book.execute_order(oid, Qty(60))).unwrap();
        });
    });
}

fn bench_l3_qty_ahead(c: &mut Criterion) {
    let (book, ids, _next_id) = seed_l3();
    // Tail order of level MID-1 (3 orders ahead of it).
    let tail = ids[ORDERS_PER_LEVEL - 1];
    c.bench_function("l3_qty_ahead", |b| {
        b.iter(|| {
            black_box(book.qty_ahead(tail)).unwrap();
        });
    });
}

criterion_group!(
    benches,
    bench_l3_add_cancel,
    bench_l3_modify_reduce,
    bench_l3_modify_increase,
    bench_l3_modify_reprice,
    bench_l3_execute_partial_and_full,
    bench_l3_qty_ahead
);
criterion_main!(benches);
