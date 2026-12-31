use criterion::{Criterion, black_box, criterion_group, criterion_main};
use lob_oms::{Oms, RiskConfig};
use lob_strategy::{
    AvellanedaStoikovStrategy, Black76GammaScalpStrategy, BottleneckProbe, IchimokuRegimeStrategy,
    KalmanOuStrategy, LiveStrategy, MarketSnapshot, OfiMicroStrategy, run_bottleneck_probe,
};

fn sample_snap(i: u64) -> MarketSnapshot {
    let wave = ((i % 40) as i64 - 20) * 10;
    let mid_ticks = 9_500_000 + wave;
    MarketSnapshot {
        ts_ns: i * 100_000_000,
        best_bid: mid_ticks - 10,
        best_ask: mid_ticks + 10,
        best_bid_qty: 1_200 + (i as i64 % 5) * 150,
        best_ask_qty: 1_100 + (i as i64 % 7) * 120,
        top_bids: [
            (mid_ticks - 10, 1_200),
            (mid_ticks - 20, 1_500),
            (mid_ticks - 30, 1_800),
            (mid_ticks - 40, 2_000),
            (mid_ticks - 50, 2_200),
        ],
        top_asks: [
            (mid_ticks + 10, 1_100),
            (mid_ticks + 20, 1_400),
            (mid_ticks + 30, 1_700),
            (mid_ticks + 40, 1_900),
            (mid_ticks + 50, 2_100),
        ],
        mid_usd: mid_ticks as f64 / 100.0,
        micro_usd: (mid_ticks as f64 + 2.0) / 100.0,
        obi_ppm: ((i as i32 % 11) - 5) * 80_000,
        last_trade_px: Some(mid_ticks + 10),
        last_trade_qty: 250,
        last_trade_is_buy: i.is_multiple_of(2),
        atm_iv: 0.58,
        gex_long_gamma: i.is_multiple_of(2),
        pdec: 2,
        qdec: 3,
    }
}

fn make_oms() -> Oms {
    Oms::new(
        64,
        RiskConfig {
            max_order_qty: 5_000,
            max_position: 10_000,
            max_order_notional: i128::MAX / 4,
            max_position_notional: i128::MAX / 4,
            max_mid_deviation_bps: 500,
            rate_limit_per_sec: 10_000,
            rate_limit_burst: 5_000,
        },
    )
}

fn bench_strategies(c: &mut Criterion) {
    let oms = make_oms();
    let mut actions = Vec::with_capacity(8);

    let mut group = c.benchmark_group("strategy_on_tick");
    let mut s1 = OfiMicroStrategy::new();
    let mut i1 = 0u64;
    group.bench_function("ofi_micro", |b| {
        b.iter(|| {
            i1 += 1;
            actions.clear();
            let sig = s1.on_tick(black_box(&sample_snap(i1)), &oms, &mut actions);
            black_box(sig)
        });
    });

    let mut s2 = AvellanedaStoikovStrategy::new();
    let mut i2 = 0u64;
    group.bench_function("avellaneda_stoikov", |b| {
        b.iter(|| {
            i2 += 1;
            actions.clear();
            let sig = s2.on_tick(black_box(&sample_snap(i2)), &oms, &mut actions);
            black_box(sig)
        });
    });

    let mut s3 = IchimokuRegimeStrategy::new();
    let mut i3 = 0u64;
    group.bench_function("ichimoku_gex", |b| {
        b.iter(|| {
            i3 += 1;
            actions.clear();
            let sig = s3.on_tick(black_box(&sample_snap(i3)), &oms, &mut actions);
            black_box(sig)
        });
    });

    let mut s4 = Black76GammaScalpStrategy::new();
    let mut i4 = 0u64;
    group.bench_function("black76_gamma_scalp", |b| {
        b.iter(|| {
            i4 += 1;
            actions.clear();
            let sig = s4.on_tick(black_box(&sample_snap(i4)), &oms, &mut actions);
            black_box(sig)
        });
    });

    let mut s5 = KalmanOuStrategy::new();
    let mut i5 = 0u64;
    group.bench_function("kalman_ou", |b| {
        b.iter(|| {
            i5 += 1;
            actions.clear();
            let sig = s5.on_tick(black_box(&sample_snap(i5)), &oms, &mut actions);
            black_box(sig)
        });
    });
    group.finish();

    let mut probes = c.benchmark_group("bottleneck_probes");
    probes.bench_function("inline_svi_refit", |b| {
        b.iter(|| black_box(run_bottleneck_probe(BottleneckProbe::InlineSviRefit, 95_000.0, 0.58, 7)));
    });
    probes.bench_function("monte_carlo_2000", |b| {
        b.iter(|| black_box(run_bottleneck_probe(BottleneckProbe::MonteCarlo(2_000), 95_000.0, 0.58, 7)));
    });
    probes.finish();
}

criterion_group!(benches, bench_strategies);
criterion_main!(benches);
