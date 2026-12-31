# lob-engine

[![CI](https://github.com/doxncwfn/lob-engine/actions/workflows/ci.yml/badge.svg)](https://github.com/doxncwfn/lob-engine/actions/workflows/ci.yml)

Deterministic Rust L2/L3 order book, exchange sync state machine, inline pre-trade risk & OMS, `rkyv + zstd` tick replay engine, and pure-WASM GPUI Web playground.

Built as a **$0 systems engineering portfolio project** focused on **correctness, zero-allocation hot paths, lock-free single-writer concurrency, and bit-exact determinism** (zero alpha/PnL claims).

> **Latency Boundary Disclaimer:** Never treat internal engine timings as wire-to-wire HFT latency.
> - **External WS / TLS / JSON parse (`Tokio + sonic-rs`)**: `µs–ms` (network-dominated).
> - **Internal native engine tick-to-trade (`FlatBook + metrics + RiskGate + OMS`)**: `ns–µs` (measured below on Apple M1 Max `arm64`).
> - **Browser WASM playground (`crates/ui-gpui`)**: single-threaded interactive visualizer reusing the real Rust crates (no JS re-implementation), not a latency benchmark target.

---

## Architecture

```text
Native Pipeline
  Exchange WS + REST (Binance USD-M / Hyperliquid)
        │  Tokio + tokio-tungstenite + sonic-rs (µs–ms)
        ▼
  BinanceSyncFsm (U/u/pu continuity + gap resync)
        │  64B #[repr(C, align(64))] NormalizedEvent
        ▼
  rtrb SPSC Ring Buffer (lock-free, single-producer/single-consumer)
        │
        ▼
  Dedicated Engine Thread (single-writer, zero Mutex/RwLock/Arc on hot loop)
    FlatBook<5> (32,768-tick window + 2-level bitset + BTreeMap overflow)
      → TopKTracker<5> (incremental OBI, mid×2, microprice)
      → RiskGate (max qty/pos/notional, bps collar, STP, integer ns token bucket, atomic KillSwitch)
      → Oms (open-addressing table, backward-shift delete, TerminalIdRing idempotency)

Browser WASM Playground (crates/ui-gpui, GPUI 0.3.0 WebGPU/WebGL2)
  Reuses lob-core, lob-book, lob-oms, lob-feed (wasm-parse / serde_json),
  and lob-replay (wasm-codec / pure-Rust ruzstd) compiled to wasm32-unknown-unknown.
```

### Workspace Layout

| Crate / Path | Role |
| --- | --- |
| `crates/core` | Fixed-point `Price(i64)`, `Qty(i64)`, `SymbolId`, `Side`, `Venue` (`BinanceUsdm`, `Hyperliquid`, `Replay`, `Alpaca`), 64B `NormalizedEvent`, `BookError` (zero `f64`) |
| `crates/book` | `L2Book` trait, `BTreeBook<K>`, `FlatBook<K>`, **`L3Book`** (intrusive FIFO slab + tombstone-free `OrderIdMap`), shared `TwoLevelBitset`, `TopKTracker<K>`, `rtrb` SPSC |
| `crates/feed` | `BinanceUsdmAdapter`, `BinanceSyncFsm` (`U/u/pu`), `HyperliquidAdapter`, **`AlpacaAdapter`** (v2 US equities `iex`/`sip`/`test`, RFC-3339 ns, round-lot ×100, atomic BBO emitter), **`coinbase`** (`full` L3 WS), **`itch`** (zero-copy ITCH 5.0 subset), **`fast_scan`** (zero-alloc Binance byte-slice scanner) |
| `crates/oms` | `OrderState` FSM, fixed-capacity `Oms` (cached `O(1)` own BBO), inline `RiskGate`, **`ExecutionReconciler`** (reconnect FSM), atomic `KillSwitch` |
| `crates/replay` | `LOBE0001` chunked `rkyv 0.8 + zstd` (`ruzstd` in WASM), conservative FIFO `QueueFillSim`, `ReplayEngine`, SHA-256 hashes |
| `crates/bin-runner` | `lob-runner` CLI: `record \| replay \| live-paper \| eval-strat \| markout \| latency-decay \| fee-sweep \| signal-ic \| sweep \| bench` (with optional `--pin-core`) |
| `crates/vol` | `lob-vol`: Black-76 pricing/Greeks/IV solver, Deribit options chain parser, GEX Flip/Wall aggregator, SVI smile fit + butterfly/calendar no-arb checks |
| `crates/strategy` | `lob-strategy`: 6 research strategies (5 live UI lanes + `OFI Defensive MM`), `MultiLevelOfi` (`L1..L5`), `StatsEngine`, `markout`, dual-book `latency-decay`, `fee-sweep`, purged/embargoed `CSCV PBO`, multi-regime `LORO`, & multi-trial `DSR(K)` (`rayon` behind optional `parallel` feature) |
| `crates/ui-gpui` | Pure-WASM GPUI Web 6-tab playground (`Live L2 & Paper OMS`, `Deterministic Replay`, `L3 & Reconcile`, `Benchmarks & Arch`, `Vol & GEX`, `Strategy Lab`) + Cloudflare Pages `_headers` |
| `benches/` | `book_bench`, `l3_bench`, `parser_bench`, `strategy_bench` (Criterion); `latency_hist`, `tick_to_trade`, `rdtsc_bench` (HdrHistogram / `x86_64` `lfence+rdtsc`) |
| `tests/` | `proptest` invariants (`book`, `l3`, `oms`, `reconcile`), `feed_sync_e2e`, `replay_determinism`, 3× `dhat` `zero_alloc*` gates |

---

## Verified Benchmarks (Apple M1 Max, `arm64`, `lto = "fat"`, `codegen-units = 1`)

### Criterion: `BTreeBook<5>` vs `FlatBook<5>` (500-level seeded book)

| Benchmark | `BTreeBook` | `FlatBook` | Speedup |
| --- | ---: | ---: | ---: |
| `apply_delta_hot` (near-mid updates) | `30.394 ns` | **`11.094 ns`** | **2.74×** |
| `apply_delta_churn` (~33% deletes + top-K refill) | `47.325 ns` | **`17.924 ns`** | **2.64×** |
| `apply_batch_20` (10 bid + 10 ask atomic batch) | `806.13 ns` | **`179.18 ns`** | **4.50×** |
| `metrics_read` (BBO + microprice + top-5 OBI) | `7.667 ns` | `7.688 ns` | 1.00× |

### HdrHistogram: Internal Engine Latency (`ns/op`)

> macOS `arm64` `Instant` uses 24 MHz `cntvct_el0` (`41.67 ns` tick quantization); `64-op` rows amortize timer overhead across 64 consecutive ops.

| Pipeline (`tick_to_trade`, 64-op batched) | p50 | p99 | p99.9 | max |
| --- | ---: | ---: | ---: | ---: |
| `risk_gate + oms submit/ack/cancel` | `35 ns` | `41 ns` | `58 ns` | `186 ns` |
| `t2t BTreeBook + metrics + risk + oms` | `89 ns` | `103 ns` | `180 ns` | `356 ns` |
| `t2t FlatBook + metrics + risk + oms` | **`59 ns`** | **`68 ns`** | `251 ns` | `302 ns` |

| Book Workload (`latency_hist`) | p50 | p99 | p99.9 | max |
| --- | ---: | ---: | ---: | ---: |
| `delta_churn` 64-op `BTreeBook` | `48 ns` | `59 ns` | `176 ns` | `505 ns` |
| `delta_churn` 64-op `FlatBook` | **`16 ns`** | **`22 ns`** | `93 ns` | `750 ns` |
| `apply_batch_20` `BTreeBook` | `792 ns` | `1083 ns` | `1375 ns` | `47231 ns` |
| `apply_batch_20` `FlatBook` | **`167 ns`** | **`292 ns`** | `334 ns` | `15047 ns` |

### Criterion: `L3Book` Order-by-Order (500L × 4 orders/level)

| Benchmark | Mean | Range |
| --- | ---: | ---: |
| `l3_add_cancel` (pair) | **`19.348 ns`** | `19.279..19.420 ns` |
| `l3_modify_reduce` (keep priority) | **`4.431 ns`** | `4.384..4.478 ns` |
| `l3_modify_increase` (tail move) | **`7.041 ns`** | `7.024..7.058 ns` |
| `l3_modify_reprice` (cross-level) | **`9.064 ns`** | `9.031..9.106 ns` |
| `l3_execute_partial_and_full` (add+2 execs) | **`25.941 ns`** | `25.803..26.095 ns` |
| `l3_qty_ahead` (3 orders ahead) | **`2.253 ns`** | `2.248..2.259 ns` |

### Criterion: Zero-Alloc Wire Parsers (`parser_bench`)

| Benchmark | `sonic_rs` | `fast_scan_zero_alloc` | Speedup |
| --- | ---: | ---: | ---: |
| `binance_depth_20` (10B+10A) | `3.201 µs` (`168.4 MiB/s`) | **`682.8 ns`** (`789.2 MiB/s`) | **4.69×** |
| `binance_agg_trade` (live frame) | `572.8 ns` (`339.6 MiB/s`) | **`218.4 ns`** (`890.8 MiB/s`) | **2.62×** |
| `itch_5_0 / parse_add_order_36B` | — | **`4.223 ns`** (**`7.94 GiB/s`**) | zero-copy |

### Zero-Allocation Proofs (`dhat`, release)

- `tests/zero_alloc.rs` (`100k` L2 + SPSC + RiskGate + OMS ops): **`0 blocks / 0 bytes`**
- `tests/zero_alloc_l3.rs` (`100k` mixed L3 add/modify/execute/cancel/`qty_ahead` ops): **`0 blocks / 0 bytes`**
- `tests/zero_alloc_parsers.rs` (`50k` ITCH add+delete + `50k` Binance depth + `50k` aggTrade): **`0 blocks / 0 bytes`**

### Criterion: Strategy Hot-Path vs Bottleneck Probes (`strategy_bench`)

| Benchmark | Median Time | Category |
| --- | ---: | --- |
| `avellaneda_stoikov` (Itô/HJB MM) | **`23.6 ns/tick`** | Hot path |
| `ofi_micro` (Cont–Kukanov–Stoikov) | **`24.3 ns/tick`** | Hot path |
| `kalman_ou` (2-state Kalman/OU MR) | **`25.3 ns/tick`** | Hot path |
| `black76_gamma_scalp` (price + Greeks + Itô) | **`48.4 ns/tick`** | Hot path |
| `ichimoku_gex` (rolling Kumo + GEX gate) | **`90.2 ns/tick`** | Hot path |
| `inline_svi_refit` (full-chain SVI build) | `310.2 µs/tick` | Slow path (~13,000× slower) |
| `monte_carlo_2000` (Euler–Maruyama GBM) | `317.7 µs/tick` | Stress probe (~13,400× slower) |

### Single-Op Harness (`rdtsc_bench`)

- Uses serialized `lfence + _rdtsc()` on `x86_64` (calibrated against `Instant`).
- On macOS `arm64` (`24 MHz cntvct_el0`, `41.67 ns` quantization) falls back to `Instant`: `FlatBook::apply_delta` `42 ns p50 / 84 ns p99`, `L3Book add+cancel` `42 ns p50 / 42 ns p99`, `RiskGate+OMS` `42 ns p50 / 125 ns p99`. Run on bare-metal Linux `x86_64` with `isolcpus` for sub-10 ns histograms.

---

## Correctness & CI Gates

- **Book invariants (`proptest`, `book_invariants`)**: randomized delta/batch/resync fuzzing keeps `BTreeBook`, `FlatBook`, and a naive reference bit-exact (`best_bid < best_ask`, positive quantities, rollback atomicity).
- **L3 invariants (`proptest`, `l3_invariants`, 320 cases)**: randomized add/cancel/modify/execute fuzzing keeps `L3Book` bit-exact against `BTreeMap<Price, VecDeque>` on BBO, depth, `qty_at`, exact FIFO order, and `qty_ahead`.
- **OMS & reconciliation invariants (`proptest`, `oms_invariants`, `reconcile_invariants`, 200 cases)**: preserves `net_position == total_bought - total_sold`, `ClOrdId` idempotency, and idempotent disconnect/reconnect convergence.
- **Binance USD-M Sync FSM**: buffers WS deltas, fetches REST snapshot, discards `u < lastUpdateId`, requires `U <= lastUpdateId <= u`, enforces `pu == prev_u && u > prev_u`, resets & resyncs on any gap.
- **Replay determinism**: identical `.lobe` captures replayed with identical `ReplayConfig` produce bit-identical SHA-256 `fills_hash` and `book_hash`.
- **Zero-allocation gates (`dhat`, release)**: `zero_alloc`, `zero_alloc_l3`, and `zero_alloc_parsers` all assert `0 blocks / 0 bytes`.
- **CI (`.github/workflows/ci.yml`)**: `clippy -D warnings`, `cargo test --workspace --all-targets`, all 3 `dhat` release gates, feature-split unit tests (`wasm-parse` & `wasm-codec`), and `wasm32-unknown-unknown` checks across `core`, `book`, `oms`, `feed`, `replay`, and `ui-gpui`.

---

## Quickstart

### Native Tests, Zero-Alloc Gate & Benchmarks

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo test --test zero_alloc --release
cargo test --test zero_alloc_l3 --release
cargo test --test zero_alloc_parsers --release
cargo test -p lob-feed --no-default-features --features wasm-parse
cargo test -p lob-replay --no-default-features --features wasm-codec
cargo bench --bench book_bench
cargo bench --bench l3_bench
cargo bench --bench parser_bench
cargo bench --bench latency_hist
cargo bench --bench tick_to_trade
cargo bench --bench rdtsc_bench
```

### `lob-runner` CLI

```bash
# Synthetic internal tick-to-trade latency (excludes WS/JSON)
cargo run --release -p lob-runner -- bench --ops 100000

# Live paper mode (Binance USD-M or Hyperliquid, optional engine core pinning)
cargo run --release -p lob-runner -- live-paper --venue binance --symbol BTCUSDT --seconds 10 --pin-core 0

# Record & deterministically replay an rkyv + zstd tick log
cargo run --release -p lob-runner -- record --venue binance --symbol BTCUSDT --out capture.lobe --seconds 900
cargo run --release -p lob-runner -- replay --input capture.lobe --md-latency-ns 500000 --order-latency-ns 200000

# Microstructure research pipeline (see docs/research_note.md)
cargo run --release -p lob-runner -- eval-strat capture.lobe --maker-bps 0.0 --taker-bps 4.0
cargo run --release -p lob-runner -- markout capture.lobe --maker-bps 0.0 --taker-bps 4.0
cargo run --release -p lob-runner -- latency-decay capture.lobe --latencies-us 0,100,500,1000,5000,20000,50000
cargo run --release -p lob-runner -- fee-sweep capture.lobe --maker-bps-grid -1.0,-0.5,-0.2,0.0,0.2,0.5,1.0 --strategy all
cargo run --release -p lob-runner -- signal-ic capture.lobe --lambda 0.5
cargo run --release -p lob-runner -- sweep capture.lobe --strategy all --blocks 8 --embargo-events 200
cargo run --release -p lob-runner -- sweep --inputs reg1.lobe,reg2.lobe,reg3.lobe --strategy dmm --blocks 8 --embargo-events 200

# Cross-venue lead-lag capture & evaluation (Binance USD-M + Hyperliquid)
cargo run --release -p lob-runner -- record-dual --binance-symbol BTCUSDT --hl-symbol BTC --price-decimals 2 --qty-decimals 5 --out dual_btc_15m.lobe --seconds 900
cargo run --release -p lob-runner -- lead-lag dual_btc_15m.lobe --price-decimals 2 --qty-decimals 5
cargo run --release -p lob-runner -- cross-venue-eval dual_btc_15m.lobe --laggard hyperliquid --price-decimals 2 --qty-decimals 5 --sweep --blocks 8 --embargo-events 200

# US Equities via Alpaca Market Data v2 WS (credentials strictly from env vars)
export APCA_API_KEY_ID="your-key-id"
export APCA_API_SECRET_KEY="your-secret-key"
cargo run --release -p lob-runner -- record --venue alpaca --alpaca-feed test --symbol FAKEPACA --out fakepaca.lobe --seconds 10
cargo run --release -p lob-runner -- record --venue alpaca --alpaca-feed iex --symbol SPY --price-decimals 2 --qty-decimals 0 --out spy_iex.lobe --seconds 900
cargo run --release -p lob-runner -- live-paper --venue alpaca --alpaca-feed iex --symbol SPY --seconds 15
```

See [docs/research_note.md](docs/research_note.md) for the reproducible 3-regime `BTCUSDT` (`3.50M` ev), wider-spread `AVAXUSDT`/`DOGEUSDT`, and dual-venue Binance+Hyperliquid lead-lag microstructure reports (markout, adverse-selection defense, fee/rebate breakeven, latency decay, `L1..L5` OFI `IC/ICIR`, CSCV `PBO`, `LORO`, and multi-trial `DSR(K)`).

### Pure-WASM GPUI Web Playground (Cloudflare Pages Ready)

```bash
cd crates/ui-gpui
trunk serve --release      # local dev server
trunk build --release      # outputs dist/ with index.html, *.js, *_bg.wasm, _headers (COOP/COEP)
```

---

## Intentional Scope Limits

- **L2 replay vs L3 book**: L2 tick replay (`crates/replay`) uses a conservative FIFO `qty_ahead` heuristic over aggregated price levels, while `crates/book/src/l3_book.rs` provides full order-by-order `L3Book`, exact `qty_ahead`, and zero-copy ITCH 5.0 wire decoding.
- **No live order routing / execution credentials**: OMS operates in paper/replay mode only.
- **Binance browser REST fetch**: may be geo-blocked depending on user region/CORS; the playground includes Hyperliquid live feed and an offline deterministic demo stream fallback.
- **Single-threaded WASM playground**: WebAssembly UI exists for interactive inspection and replay verification, not low-latency benchmarking.
