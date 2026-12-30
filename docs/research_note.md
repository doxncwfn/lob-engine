# BTCUSDT Microstructure Research Note (Live 15-Minute Binance USD-M Capture)

> **Executive Verdict (Negative Result):** None of the five uncalibrated baseline strategies or 162 swept parameter configurations achieved positive net PnL or positive out-of-sample Sharpe on this live `BTCUSDT` capture — even at **`0.0 bp` maker fees**. Although `OFI / Microprice` exhibits strong predictive signal correlation (`IC = +0.51` at `0–5 ms` latency), passive fills earn only **`+0.02` to `+0.06 bp`** of spread capture against **`+0.80` to `+1.22 bp`** of post-fill adverse selection (`13×–50×` larger). Every swept configuration fails multi-trial deflation (`DSR(K) = 0.0%`, `P(OOS < 0) = 100.0%`).

---

## 1. Dataset Metadata

| Field | Value |
| --- | --- |
| Venue / Symbol | Binance USD-M Futures / `BTCUSDT` (`price_decimals=2`, `qty_decimals=3`) |
| Recording Window (UTC) | `2026-12-30T16:37:49Z` – `2026-12-30T16:52:49Z` |
| Duration | `899.15 s` (~15.0 min) |
| Feed Integrity | `31,401` WS frames, **`0` resyncs**, `1,359,370` engine events processed |
| Capture Breakdown | `1,359,423` total (`1,334,832` book deltas, `22,588` trades, `1` snapshot) |
| Top-of-Book Spread | **`0.036 bp` mean / `0.021 bp` median** |
| Annualized Realized Vol | `49.20%` (1-second mid-price log returns) |
| Fee Model | `0.0 bp` maker / `4.0 bp` taker (baseline; no rebates) |
| File Size / SHA-256 | `6.7M` (`captures/btcusdt_binance_15m.lobe`, gitignored) / `e236d8417806c1b5de035e3c4d6d7a52539ce3ca660ae6380c6567aead613559` |

---

## 2. Exact Reproduction

```bash
# 1. Record a comparable 15-minute live capture (note: live stream varies by window)
cargo run --release -p lob-runner -- record \
  --venue binance --symbol BTCUSDT --price-decimals 2 --qty-decimals 3 \
  --out captures/btcusdt_binance_15m.lobe --seconds 900

# 2. Reproduce all tables deterministically from the .lobe file
CAPTURE=captures/btcusdt_binance_15m.lobe
./target/release/lob-runner eval-strat "$CAPTURE" --price-decimals 2 --qty-decimals 3 && \
./target/release/lob-runner markout "$CAPTURE" --price-decimals 2 --qty-decimals 3 && \
./target/release/lob-runner latency-decay "$CAPTURE" --price-decimals 2 --qty-decimals 3 && \
./target/release/lob-runner sweep "$CAPTURE" --strategy all --blocks 8 --embargo-events 200 --price-decimals 2 --qty-decimals 3 && \
./target/release/lob-runner sweep "$CAPTURE" --strategy ofi --blocks 8 --embargo-events 200 --price-decimals 2 --qty-decimals 3 && \
./target/release/lob-runner sweep "$CAPTURE" --strategy as --blocks 8 --embargo-events 200 --price-decimals 2 --qty-decimals 3 && \
./target/release/lob-runner sweep "$CAPTURE" --strategy kalman --blocks 8 --embargo-events 200 --price-decimals 2 --qty-decimals 3
```

Internal engine replay throughput (`eval-strat`): `1,359,423` events processed in **`228.19 ms`** (`arena_step p50 = 541 ns`, `p99 = 750 ns`).

---

## 3. Post-Fill Markout & Adverse Selection (`0 / 0 µs`, `0.0 / 4.0 bp` fees)

Exact identity verified per-fill and in aggregate: `Markout(h) = Spread Capture − Adverse Selection(h)`. All strategies except `Black-76 Gamma` (100% taker) filled 100% passively as maker at zero latency.

| Strategy | Type | Fills | Gross / Net PnL | Spread Cap | AdvSel `+100ms` | Markout `+100ms` | AdvSel `+1s` | Markout `+1s` | AdvSel `+5s` | Markout `+5s` | AdvSel `+30s` | Markout `+30s` |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `OFI / Microprice` | Maker | 1,113 | `$-103.24` / `$-103.24` | `+0.06 bp` | `+0.80 bp` | `-0.74 bp` | `+0.99 bp` | `-0.94 bp` | `+1.22 bp` | `-1.17 bp` | `+0.95 bp` | `-0.89 bp` |
| `Avellaneda-Stoikov` | Maker | 13,069 | `$-1,167.69` / `$-1,167.69` | `-0.06 bp` | `+0.95 bp` | `-1.01 bp` | `+1.10 bp` | `-1.16 bp` | `+1.06 bp` | `-1.12 bp` | `+1.19 bp` | `-1.24 bp` |
| `Ichimoku + GEX` | Maker | 4,547 | `$-458.56` / `$-458.56` | `+0.02 bp` | `+0.88 bp` | `-0.85 bp` | `+1.04 bp` | `-1.02 bp` | `+1.00 bp` | `-0.98 bp` | `+1.22 bp` | `-1.20 bp` |
| `Black-76 Gamma` | Taker | 569 | `$-9.57` / `$-96.60` | `-0.02 bp` | `+0.10 bp` | `-0.12 bp` (`-4.12` net) | `+0.22 bp` | `-0.24 bp` (`-4.24` net) | `+0.22 bp` | `-0.24 bp` (`-4.24` net) | `+0.19 bp` | `-0.21 bp` (`-4.21` net) |
| `Kalman / OU MR` | Maker | 6,593 | `$-543.86` / `$-543.86` | `+0.02 bp` | `+0.88 bp` | `-0.86 bp` | `+1.00 bp` | `-0.98 bp` | `+1.06 bp` | `-1.04 bp` | `+1.05 bp` | `-1.03 bp` |

*Note:* Resolved counts at `+30s`: `OFI 1,106/1,113`, `AS 12,741/13,069`, `Ichimoku 4,423/4,547`, `B76G 553/569`, `Kalman 6,402/6,593`. End-of-stream fills remain unresolved (zero look-ahead). `Avellaneda-Stoikov`'s negative spread capture (`-0.06 bp`) reflects conservative `QueueFillSim` mid updates across tick boundaries when resting orders remain queued during fast price shifts.

---

## 4. Dual-Book Latency Decay (`Δ_md = Δ_ord = L µs`)

Selected curves from `lob-runner latency-decay` (`exch_book` at `t`, `strat_book` delayed by `Δ_md`, order/cancel arrivals delayed by `Δ_ord`):

### `OFI / Microprice`
| Latency (µs) | Fills | Maker% | Gross PnL | Net PnL | Spread Cap (bp) | AdvSel `+1s` (bp) | IC | NW t | SR(1D) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 1,113 | 100.0% | `-103.24` | `-103.24` | `+0.06` | `+0.99` | `+0.51` | `-4.76` | `-47.03` |
| 100 | 1,022 | 99.9% | `-109.71` | `-110.15` | `+0.02` | `+1.08` | `+0.51` | `-5.34` | `-52.03` |
| 500 | 1,035 | 99.9% | `-112.92` | `-113.43` | `+0.02` | `+1.09` | `+0.51` | `-5.58` | `-54.27` |
| 1,000 | 1,023 | 99.9% | `-117.19` | `-117.69` | `+0.02` | `+1.10` | `+0.51` | `-5.82` | `-56.77` |
| 5,000 | 1,040 | 99.5% | `-114.65` | `-125.79` | `+0.00` | `+1.14` | `+0.51` | `-6.16` | `-60.55` |
| 20,000 | 1,129 | 98.8% | `-119.08` | `-158.47` | `-0.04` | `+1.09` | `+0.48` | `-6.45` | `-64.39` |
| 50,000 | 1,363 | 97.3% | `-137.26` | `-212.90` | `-0.08` | `+0.95` | `+0.40` | `-7.85` | `-77.94` |

### `Avellaneda-Stoikov`
| Latency (µs) | Fills | Maker% | Gross PnL | Net PnL | Spread Cap (bp) | AdvSel `+1s` (bp) | IC | NW t | SR(1D) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 13,069 | 100.0% | `-1,167.69` | `-1,167.69` | `-0.06` | `+1.10` | `+0.05` | `-7.05` | `-69.18` |
| 100 | 11,348 | 100.0% | `-974.28` | `-982.07` | `-0.12` | `+1.08` | `+0.03` | `-6.28` | `-61.63` |
| 500 | 11,134 | 99.9% | `-955.67` | `-982.94` | `-0.13` | `+1.04` | `+0.03` | `-6.23` | `-61.44` |
| 1,000 | 10,906 | 99.9% | `-952.44` | `-994.11` | `-0.13` | `+1.04` | `+0.03` | `-6.30` | `-62.36` |
| 5,000 | 9,959 | 99.4% | `-879.42` | `-1,112.55` | `-0.16` | `+0.98` | `+0.02` | `-6.97` | `-68.90` |
| 20,000 | 8,682 | 97.4% | `-782.12` | `-1,627.23` | `-0.13` | `+0.79` | `+0.01` | `-9.73` | `-95.97` |
| 50,000 | 7,477 | 93.9% | `-803.48` | `-2,528.95` | `-0.07` | `+0.61` | `+0.02` | `-14.82` | `-141.05` |

*(Across the remaining families at `0 → 50,000 µs`: `Ichimoku + GEX` net `$-458.56 → $-825.68` (`Maker% 100.0 → 96.0%`), `Kalman / OU MR` net `$-543.86 → $-1,028.77` (`Maker% 100.0 → 94.7%`), and `Black-76 Gamma` stays 100% taker around `$-96.60 → $-95.26` with `$-87` fee drag.)*

---

## 5. Purged Sweep, CSCV `PBO` & Multi-Trial `DSR(K)` (`S = 8`, `70/70` splits, `purge_bars = 10`, `embargo_events = 200`)

### Per-Family Summary
| Strategy Scope | `K` | `V[SR]` | `SR_0(K)` | `PBO` | `P(OOS < 0)` | Med IS SR | Med OOS SR | Med Deg | WF Sel OOS SR |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `all` (`ofi + as + kalman`) | 162 | `0.000434` | `+0.0562` | `0.0%` | **`100.0%`** | `-0.032` | `-0.043` | `-0.011` | `-0.032` |
| `ofi` | 54 | `0.000065` | `+0.0186` | `11.4%` | **`100.0%`** | `-0.032` | `-0.043` | `-0.011` | `-0.032` |
| `as` | 54 | `0.000004` | `+0.0049` | `0.0%` | **`100.0%`** | `-0.078` | `-0.078` | `-0.001` | `-0.079` |
| `kalman` | 54 | `0.000068` | `+0.0190` | `0.0%` | **`100.0%`** | `-0.082` | `-0.084` | `-0.002` | `-0.081` |

### Top-5 In-Sample Configs (`--strategy all`, `K = 162`)
| Rank | Config | Fills | Net PnL | IS SR | OOS SR | WF OOS | NW t | `DSR(K)` |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `OFI(a=0.20,w=0.65,th=0.16,sz=1.4)` | 559 | `$-39.40` | `-0.036` | `-0.035` | `-0.019` | `-3.16` | **`0.0%`** |
| 2 | `OFI(a=0.10,w=0.65,th=0.16,sz=1.4)` | 532 | `$-39.59` | `-0.037` | `-0.035` | `-0.018` | `-3.10` | **`0.0%`** |
| 3 | `OFI(a=0.10,w=0.65,th=0.16,sz=0.8)` | 474 | `$-25.08` | `-0.037` | `-0.035` | `-0.018` | `-3.03` | **`0.0%`** |
| 4 | `OFI(a=0.35,w=0.65,th=0.16,sz=0.8)` | 574 | `$-27.72` | `-0.037` | `-0.036` | `-0.020` | `-3.12` | **`0.0%`** |
| 5 | `OFI(a=0.20,w=0.45,th=0.16,sz=1.4)` | 997 | `$-70.85` | `-0.037` | `-0.037` | `-0.033` | `-3.31` | **`0.0%`** |

---

## 6. QR Takeaways

1. **Signal vs. Execution Gap (`OFI` IC `+0.51` ≠ Positive PnL):** `OFI / Microprice` retains strong short-horizon correlation (`IC = +0.51` up to `5 ms`, decaying to `+0.40` at `50 ms`), confirming real order-flow predictability at the top of book. However, a naive `top-of-book` passive quoting rule suffers `+0.80` to `+1.22 bp` of adverse selection (`+100ms` to `+5s`) while earning only `+0.02` to `+0.06 bp` of spread capture — losing money before fees.
2. **Fee & Adverse-Selection Breakeven:** At `0.021 bp` median spread on Binance USD-M `BTCUSDT`, a passive strategy needs either a **maker rebate of `>= 0.8–1.2 bp`** or **adverse-selection filtering / alpha-skewed quoting** that cancels toxic quotes before sweeps occur. On the taker side, crossing the spread incurs **`4.0 bp`** fees plus **`~0.1–0.2 bp`** impact/adverse selection (`~4.2 bp` total hurdle per side).
3. **Latency Half-Life & Maker Ratio Erosion:** Raising symmetric latency from `0 µs` to `50,000 µs` drops `OFI` spread capture from `+0.06 bp` to `-0.08 bp`, drops `Maker%` from `100.0%` to `97.3%` (`93.9%` for `AS`), and more than doubles net losses due to accidental crossing taker fees (`AS`: `$-1,167.69 → $-2,528.95`, `OFI`: `$-103.24 → $-212.90`). The sharpest `OFI` spread-capture cliff occurs within the first **`100 µs`** (`+0.06 → +0.02 bp`) and crosses zero at **`5 ms`**.
4. **Overfitting Verdict — Reading `PBO` With `P(OOS < 0)` and `DSR(K)`:** `PBO = 0.0%` on `all`/`as`/`kalman` does **not** mean alpha exists. It means the *relative ranking* of 162 configurations is stable because **every config loses consistently** (`OFI` with high threshold `th=0.16` trades less and loses less than `AS`/`Kalman`). Reading `PBO` alongside **`P(OOS < 0) = 100.0%`** and **`DSR(K) = 0.0%`** (against `SR_0(162) = +0.0562`) prevents false positives. Notice also that `AS` top-3 configs (`k=50k/150k/400k`) produce identical fills because the half-spread clamp saturates at tight spreads.
5. **Next Research Steps:** Replace unconditional passive top-of-book placement with (a) toxic-flow / queue-depletion cancel triggers before adverse fills, (b) longer-horizon / multi-level OFI targets sized relative to `4.0 bp` taker fees, and (c) multi-day, multi-regime captures (`hours–weeks`) before any live paper capital claim.
