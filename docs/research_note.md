# BTCUSDT Microstructure Research Note (M12–M13: 3-Regime Live Binance USD-M Study)

> **Executive Verdict (Honest Negative / Non-Significant Result at `0.0 bp` Maker Fees):** Across **45 minutes / 3,502,044 real live Binance USD-M `BTCUSDT` events (`0` resyncs)** and **216 swept parameter configurations**, **zero baseline strategies achieve positive net PnL at `0.0 bp` maker fees**.
> - However, **adverse-selection defense (`OFI Defensive MM` with volume-weighted VPIN + queue-depletion cancel + anti-repost lockout)** cuts `AdvSel +1s` vs `AS` across all 3 regimes (R1: `+1.10 → +0.87 bp`, R2: `+1.18 → +0.52 bp`, R3: `+1.22 → +0.95 bp`), raises R1 spread capture to **`+0.14 bp`**, turns R1 `+1s` net markout **positive at `-1.0 bp` rebate (`+0.25 bp`)**, and slashes default 3-regime loss from `$-2,234.52` (`AS`) to `$-119.31`.
> - Under multi-regime parameter sweeping (`K = 216`), top-1 `DMM(sk=0.25,vp=0.25,qd=0.80,ht=1)` reaches **`+$101.75`** (`IS SR = +0.005`, `OOS SR = +0.004`), **but fails statistical significance and cross-regime generalization** (`NW t = +0.62`, `LORO = -0.003`, `DSR(216) = 0.0%`, `DSR(54) = 1.6%`, `P(OOS < 0) = 48.6%`).
> - Distance-weighted **`L1..L5` OFI (`λ = 0.5`)** improves `+1s` `IC` and `ICIR` in quieter `0.021 bp`-spread regimes (R2 & R3), but slightly lowers `ICIR` in higher-volatility R1. Event-time alpha half-life is consistently **`~5 seconds`** across all 3 regimes.

---

## 1. Multi-Regime Dataset Metadata

All three captures are live Binance USD-M Futures `BTCUSDT` (`price_decimals=2`, `qty_decimals=3`, fee baseline `0.0 / 4.0 bp`, files gitignored under `captures/`).

| Regime | File | UTC Window (2026-12-30) | Duration | Events (`deltas / trades`) | WS Frames / Resyncs | Spread (mean / med) | RVol (ann) | Size | SHA-256 |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| **R1** | `btcusdt_binance_15m.lobe` | `16:37:49Z` – `16:52:49Z` | `899.15 s` | `1,359,423` (`1,334,832 / 22,588`) | `31,401 / 0` | `0.036 / 0.021 bp` | `49.20%` | `6.7M` | `e236d8417806c1b5de035e3c4d6d7a52539ce3ca660ae6380c6567aead613559` |
| **R2** | `btcusdt_binance_regime2_15m.lobe` | `17:10:42Z` – `17:25:42Z` | `899.16 s` | `1,108,769` (`1,091,463 / 15,303`) | `24,107 / 0` | `0.021 / 0.021 bp` | `39.76%` | `5.5M` | `069db8b1ecad7c551c37f62ca357645de45244ce1660c1245e53567753a06e61` |
| **R3** | `btcusdt_binance_regime3_15m.lobe` | `17:25:47Z` – `17:40:47Z` | `899.19 s` | `1,033,852` (`1,018,862 / 12,987`) | `21,794 / 0` | `0.021 / 0.021 bp` | `37.20%` | `5.1M` | `b8aa1b6b3964b8c505cdb0ab1ce9d59c387b56e584234bfabbe819ef69515a2f` |

**Total:** `3,502,044` events across `~45 min`, `77,302` WS frames, **`0` resyncs**, `17.3M` compressed.

---

## 2. Exact Reproduction

```bash
# Record live 15-minute captures (Binance USD-M BTCUSDT)
cargo run --release -p lob-runner -- record --venue binance --symbol BTCUSDT \
  --price-decimals 2 --qty-decimals 3 --out captures/btcusdt_binance_15m.lobe --seconds 900

# Reproduce R1 baselines, defensive MM, fee breakeven & latency decay
R1=captures/btcusdt_binance_15m.lobe
R2=captures/btcusdt_binance_regime2_15m.lobe
R3=captures/btcusdt_binance_regime3_15m.lobe
./target/release/lob-runner eval-strat "$R1" --price-decimals 2 --qty-decimals 3
./target/release/lob-runner markout "$R1" --price-decimals 2 --qty-decimals 3
./target/release/lob-runner latency-decay "$R1" --strategy dmm --price-decimals 2 --qty-decimals 3
./target/release/lob-runner fee-sweep "$R1" --strategy all --price-decimals 2 --qty-decimals 3

# Reproduce L1 vs L1..L5 OFI IC/ICIR and 3-regime purged CSCV/LORO/DSR(K) sweep
./target/release/lob-runner signal-ic "$R1" --lambda 0.5 --price-decimals 2 --qty-decimals 3
./target/release/lob-runner signal-ic "$R2" --lambda 0.5 --price-decimals 2 --qty-decimals 3
./target/release/lob-runner signal-ic "$R3" --lambda 0.5 --price-decimals 2 --qty-decimals 3
./target/release/lob-runner sweep --inputs "$R1,$R2,$R3" --strategy all --blocks 8 --embargo-events 200
```

Internal engine replay throughput (`eval-strat` on R1): `1,359,423` events in **`228.19 ms`** (`arena_step p50 = 541 ns`, `p99 = 750 ns`).

---

## 3. M12c vs M13a: Markout & Adverse-Selection Defense (R1, `0 / 0 µs`, `0.0 / 4.0 bp`)

Exact identity verified per-fill and in aggregate: `Markout(h) = Spread Capture − Adverse Selection(h)`.

| Strategy | Type | Fills | Net PnL | Spread Cap | AdvSel `+100ms` | Markout `+100ms` | AdvSel `+1s` | Markout `+1s` | AdvSel `+5s` | Markout `+5s` | AdvSel `+30s` | Markout `+30s` |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `OFI / Microprice` | Maker | 1,113 | `$-103.24` | `+0.06 bp` | `+0.80 bp` | `-0.74 bp` | `+0.99 bp` | `-0.94 bp` | `+1.22 bp` | `-1.17 bp` | `+0.95 bp` | `-0.89 bp` |
| `Avellaneda-Stoikov` | Maker | 13,069 | `$-1,167.69` | `-0.06 bp` | `+0.95 bp` | `-1.01 bp` | `+1.10 bp` | `-1.16 bp` | `+1.06 bp` | `-1.12 bp` | `+1.19 bp` | `-1.24 bp` |
| `Ichimoku + GEX` | Maker | 4,547 | `$-458.56` | `+0.02 bp` | `+0.88 bp` | `-0.85 bp` | `+1.04 bp` | `-1.02 bp` | `+1.00 bp` | `-0.98 bp` | `+1.22 bp` | `-1.20 bp` |
| `Black-76 Gamma` | Taker | 569 | `$-96.60` | `-0.02 bp` | `+0.10 bp` | `-0.12 bp` (`-4.12` net) | `+0.22 bp` | `-0.24 bp` (`-4.24` net) | `+0.22 bp` | `-0.24 bp` (`-4.24` net) | `+0.19 bp` | `-0.21 bp` (`-4.21` net) |
| `Kalman / OU MR` | Maker | 6,593 | `$-543.86` | `+0.02 bp` | `+0.88 bp` | `-0.86 bp` | `+1.00 bp` | `-0.98 bp` | `+1.06 bp` | `-1.04 bp` | `+1.05 bp` | `-1.03 bp` |
| **`OFI Defensive MM`** | 99.9% Maker | **1,054** | **`$-103.03`** | **`+0.14 bp`** | **`+0.84 bp`** | **`-0.69 bp`** | **`+0.87 bp`** | **`-0.72 bp`** | **`+1.12 bp`** | **`-0.98 bp`** | **`+1.49 bp`** | **`-1.35 bp`** |

### R2 & R3 Summary (`0 / 0 µs`, `0.0 / 4.0 bp`)
- **R2 (`39.76%` vol):** `OFI` 583 fills (`$-24.02`, `AdvSel +1s = +0.59 bp`), `AS` 9,393 fills (`$-583.38`, `+1.18 bp`), `DMM` 437 fills (**`$-8.97`**, `AdvSel +100ms = +0.52 bp`, **`AdvSel +1s = +0.52 bp`**).
- **R3 (`37.20%` vol):** `OFI` 775 fills (`$-60.48`, `AdvSel +1s = +1.43 bp`), `AS` 8,529 fills (`$-483.45`, `+1.22 bp`), `DMM` 453 fills (**`$-7.31`**, `AdvSel +100ms = +0.81 bp`, **`AdvSel +1s = +0.95 bp`**, `+30s = +0.22 bp`).

---

## 4. Maker Fee / Rebate Breakeven & Latency Sensitivity (R1)

### `fee-sweep` (`taker_bps = 4.0 bp`, `0 / 0 µs`)
| Maker Fee (bp) | `OFI` Net PnL / Net Mk `+1s` | `AS` Net PnL / Net Mk `+1s` | **`DMM` Net PnL / Net Mk `+1s`** | `DMM SR(1D)` |
| ---: | ---: | ---: | ---: | ---: |
| `-1.00` | `$-19.46` / `+0.06 bp` | `$-375.15` / `-0.16 bp` | `$-37.40` / **`+0.25 bp`** | `-2.97` |
| `-0.50` | `$-61.35` / `-0.44 bp` | `$-771.42` / `-0.66 bp` | `$-70.22` / `-0.25 bp` | `-5.57` |
| `-0.20` | `$-86.48` / `-0.74 bp` | `$-1,009.18` / `-0.96 bp` | `$-89.91` / `-0.55 bp` | `-7.13` |
| `+0.00` | `$-103.24` / `-0.94 bp` | `$-1,167.69` / `-1.16 bp` | `$-103.03` / `-0.75 bp` | `-8.17` |
| `+0.50` | `$-145.13` / `-1.44 bp` | `$-1,563.96` / `-1.66 bp` | `$-135.85` / `-1.24 bp` | `-10.76` |
| `+1.00` | `$-187.01` / `-1.94 bp` | `$-1,960.23` / `-2.16 bp` | `$-168.67` / `-1.74 bp` | `-13.33` |

### `latency-decay` (`OFI Defensive MM`, R1)
| Latency (µs) | Fills | Maker% | Gross PnL | Net PnL | Spread Cap (bp) | AdvSel `+1s` (bp) | IC | NW t | SR(1D) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 1,054 | 99.9% | `-101.42` | `-103.03` | `+0.14` | `+0.87` | `+0.51` | `-0.80` | `-8.17` |
| 100 | 1,334 | 99.9% | `-182.02` | `-183.64` | `+0.05` | `+0.95` | `+0.51` | `-1.30` | `-13.36` |
| 500 | 1,438 | 99.9% | `-131.04` | `-132.89` | `+0.05` | `+1.01` | `+0.51` | `-0.85` | `-8.76` |
| 1,000 | 1,416 | 99.9% | `-141.48` | `-143.33` | `+0.05` | `+0.97` | `+0.51` | `-0.83` | `-8.55` |
| 5,000 | 1,824 | 99.2% | `-132.31` | `-170.49` | `+0.02` | `+0.97` | `+0.51` | `-1.00` | `-10.26` |
| 20,000 | 2,319 | 97.6% | `-108.97` | `-286.34` | `-0.03` | `+0.86` | `+0.48` | `-1.72` | `-17.88` |
| 50,000 | 2,753 | 94.9% | `-278.23` | `-793.73` | `-0.05` | `+0.72` | `+0.40` | `-5.14` | `-52.36` |

---

## 5. M13b: Multi-Level Signal (`L1` vs `L1..L5` OFI, `λ = 0.5`)

Strict zero-look-ahead event-time forward returns:

| Regime | Horizon | `n` | `L1 IC` | `L1 ICIR` | `L5 IC` | `L5 ICIR` | Winner |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| **R1** (`49.20%` vol) | `+100ms` | 31,392 | `+0.109` | **`+2.592`** | **`+0.113`** | `+2.381` | L5 IC / L1 ICIR |
| **R1** | `+1s` | 31,381 | `+0.122` | **`+2.593`** | `+0.122` | `+1.824` | L1 ICIR |
| **R1** | `+5s` | 31,273 | **`+0.069`** | **`+1.511`** | `+0.068` | `+1.496` | L1 |
| **R1** | `+30s` | 30,638 | `+0.026` | **`+0.320`** | **`+0.028`** | `+0.161` | L5 IC / L1 ICIR |
| **R2** (`39.76%` vol) | `+100ms` | 24,100 | `+0.185` | `+3.511` | **`+0.190`** | **`+3.730`** | **L5** |
| **R2** | `+1s` | 24,088 | `+0.226` | `+3.189` | **`+0.233`** | **`+3.247`** | **L5** |
| **R2** | `+5s` | 24,042 | `+0.154` | `+1.697` | **`+0.157`** | **`+1.740`** | **L5** |
| **R2** | `+30s` | 23,597 | **`+0.031`** | `-0.272` | `+0.026` | `-0.269` | decayed |
| **R3** (`37.20%` vol) | `+100ms` | 21,787 | `+0.179` | `+3.004` | **`+0.183`** | **`+3.095`** | **L5** |
| **R3** | `+1s` | 21,774 | `+0.196` | `+1.939` | **`+0.203`** | **`+1.992`** | **L5** |
| **R3** | `+5s` | 21,633 | `+0.120` | `+0.898` | **`+0.125`** | **`+0.911`** | **L5** |
| **R3** | `+30s` | 20,805 | **`+0.053`** | `-0.377` | `+0.052` | `-0.407` | decayed |

---

## 6. M13b: 3-Regime Purged CSCV `PBO`, `LORO` & Multi-Trial `DSR(K)` (`bars = [7848, 6025, 5447]`, `S = 8`, `70/70` splits)

| Scope | `K` | `V[SR]` | `SR_0(K)` | `PBO` | `P(OOS < 0)` | Med IS SR | Med OOS SR | WF Sel OOS | **`LORO` Sel OOS** |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `all` | 216 | `0.001337` | `+0.1020` | `0.0%` | `48.6%` | `+0.005` | `+0.001` | `-0.017` | **`-0.003`** |
| `dmm` | 54 | `0.000078` | `+0.0203` | `7.1%` | `48.6%` | `+0.005` | `+0.001` | `-0.004` | **`-0.003`** |
| `ofi` | 54 | `0.000030` | `+0.0126` | `4.3%` | `100.0%` | `-0.034` | `-0.038` | `-0.027` | `-0.042` |
| `as` | 54 | `0.000007` | `+0.0060` | `4.3%` | `100.0%` | `-0.070` | `-0.070` | `-0.069` | `-0.070` |
| `kalman` | 54 | `0.000132` | `+0.0265` | `0.0%` | `100.0%` | `-0.082` | `-0.082` | `-0.082` | `-0.081` |

### Top-5 Configs Across 3 Live Regimes (`--strategy all`, `K = 216`)
| Rank | Config | Fills | Net PnL | IS SR | OOS SR | WF OOS | `LORO` | NW t | `DSR(K)` |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `DMM(sk=0.25,vp=0.25,qd=0.80,ht=1)` | 1,381 | `$+101.75` | `+0.005` | `+0.004` | `-0.001` | `-0.003` | `+0.62` | `0.0%` |
| 2 | `DMM(sk=0.25,vp=0.25,qd=0.80,ht=3)` | 1,381 | `$+101.75` | `+0.005` | `+0.004` | `-0.001` | `-0.003` | `+0.62` | `0.0%` |
| 3 | `DMM(sk=0.25,vp=0.25,qd=0.35,ht=1)` | 1,391 | `$+83.35` | `+0.004` | `+0.003` | `-0.001` | `-0.002` | `+0.49` | `0.0%` |
| 4 | `DMM(sk=0.25,vp=0.25,qd=0.35,ht=3)` | 1,391 | `$+83.35` | `+0.004` | `+0.003` | `-0.001` | `-0.002` | `+0.49` | `0.0%` |
| 5 | `DMM(sk=0.25,vp=0.25,qd=0.60,ht=1)` | 1,381 | `$+86.70` | `+0.004` | `+0.003` | `+0.000` | `-0.001` | `+0.48` | `0.0%` |

*(For `DMM` alone `K=54`, top-1 `DSR(54) = 1.6%`, vs `0.0%` for `ofi`, `as`, and `kalman`.)*

---

## 7. Key QR Takeaways

1. **Adverse-Selection Defense Works — But Latency Kills It:** Volume-weighted VPIN + queue-depletion pulling + anti-repost lockout cuts `AdvSel +1s` vs `AS` in every regime (`+1.10 → +0.87 bp` in R1, `+1.18 → +0.52 bp` in R2, `+1.22 → +0.95 bp` in R3). However, at just **`100 µs`** latency, `DMM`'s R1 spread capture collapses (`+0.14 → +0.05 bp`) and net loss jumps `78%` (`$-103.03 → $-183.64`) — proving toxic-flow cancellation requires **sub-100 µs co-location**.
2. **Fee / Rebate Breakeven:** At `0 µs`, `OFI Defensive MM` crosses **positive `+1s` net markout around `-0.75 bp` maker rebate** (`+0.25 bp` at `-1.0 bp` rebate), ahead of `OFI` (`+0.06 bp`) and `AS` (`-0.16 bp`). Unrebated `0.0 bp` maker fills on a `0.021 bp`-spread contract remain marginal or negative without deeper alpha.
3. **`L1..L5` OFI Is Regime-Dependent:** Multi-level OFI (`λ = 0.5`) beats `L1` in both `IC` and `ICIR` during tighter, lower-vol regimes (`R2` & `R3`, `+1s IC = +0.233 / +0.203`), but adds variance in higher-vol `R1` (`ICIR +2.593 → +1.824`). Alpha half-life is strictly **`~5 seconds`** in every regime.
4. **Always Pair `PBO` With `P(OOS < 0)`, `LORO`, and `DSR(K)`:** Even when top-1 `DMM` hits `+$101.75` (`PBO = 0.0%`, `OOS SR = +0.004`), **`NW t = +0.62`**, **`LORO = -0.003`**, **`P(OOS < 0) = 48.6%`**, and **`DSR(216) = 0.0%`** (`DSR(54) = 1.6%`) correctly reject it as statistically indistinguishable from noise after multiple-testing deflation.
5. **US Equities Extension (M13c / M14a Live Verified):** `lob-engine` supports Alpaca Market Data v2 WS (`iex`/`sip`/`test`, `Venue::Alpaca = 3`, RFC-3339 ns timestamps, round-lot ×100 scaling, atomic BBO batches). Verified live on `FAKEPACA` (`test` feed, 15s: `recorded=11`, `ws_frames=8`, `resyncs=0`, `trades=4`, `deltas=6`, `spread_bps=142.423/142.423`, clean `markout`/`latency-decay` decode with `0` panics) and `SPY` (`iex` feed, 15s: `ws_frames=3`, `resyncs=0`, `recorded=1` — auth/subscribe verified; `0` quotes outside US regular market hours at `00:24 EST`).

---

## 8. M14b: Wider-Spread Asset Breakeven Study (`BTCUSDT` vs `AVAXUSDT` vs `DOGEUSDT`)

Live 15-minute Binance USD-M captures recorded with **`0` resyncs** (gitignored under `captures/`):

| Instrument | File | Duration | Events (`deltas / trades`) | Spread (mean / med) | RVol (ann) | Size | SHA-256 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| **`BTCUSDT`** (R1 baseline, `pdec=2, qdec=3`) | `btcusdt_binance_15m.lobe` | `899.15 s` | `1,359,423` (`1,334,832 / 22,588`) | `0.036 / 0.021 bp` | `49.20%` | `6.7M` | `e236d8417806c1b5de035e3c4d6d7a52539ce3ca660ae6380c6567aead613559` |
| **`AVAXUSDT`** (`pdec=3, qdec=0`) | `avaxusdt_binance_15m.lobe` | `898.89 s` | `53,115` (`50,509 / 603`) | `1.744 / 1.744 bp` | `37.82%` | `389K` | `efe0f48c40e9a55790dd0756be7a06eb65bc53ae1d6806482fa87e01ff1d4bb7` |
| **`DOGEUSDT`** (`pdec=5, qdec=0`) | `dogeusdt_binance_15m.lobe` | `898.87 s` | `105,169` (`102,421 / 745`) | `2.081 / 2.081 bp` | `41.25%` | `738K` | `10612345b461bfe5f084594db4824932e9ac774495b18f3c7862fad1fec1d0ef` |

*(Probed `Hyperliquid HYPE`: `0.143 bp` spread, `127` ev / 15s; `Hyperliquid SOL` requires `pdec=3`.)*

### Markout, Fee Breakeven & Sweep Comparison (`0 / 0 µs`, `0.0 / 4.0 bp`)
| Asset (Spread) | Strategy | Fills | Spread Cap | AdvSel `+100ms` | AdvSel `+1s` | Net Mk `+1s` (`0 bp`) | Net Mk `+1s` (`-1 bp`) | Breakeven Rebate | `L1` vs `L5` `+1s` IC (`ICIR`) | Sweep `K=216` `PBO` / `P(OOS<0)` / Top-1 `DSR(K)` |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| `BTCUSDT` (`0.021 bp`) | `AS` | 13,069 | `-0.06 bp` | `+0.95 bp` | `+1.10 bp` | `-1.16 bp` | `-0.16 bp` | `~ -1.16 bp` | `+0.122 (+2.593)` vs `+0.122 (+1.824)` | `0.0%` / `48.6%` / `0.0%` (3-reg `all`) |
| `BTCUSDT` (`0.021 bp`) | `DMM` | 1,054 | `+0.14 bp` | `+0.84 bp` | `+0.87 bp` | `-0.75 bp` | **`+0.25 bp`** | `~ -0.75 bp` | — | — |
| `AVAXUSDT` (`1.744 bp`) | `AS` | 47 | `-0.17 bp` | `+0.26 bp` | `+0.52 bp` | `-0.69 bp` | **`+0.31 bp`** | `~ -0.69 bp` | **`+0.174 (+0.816)`** vs `+0.107 (+0.323)` | `51.4%` / `41.4%` / `0.8%` (`fills=2`, `NW t=+1.34`) |
| `AVAXUSDT` (`1.744 bp`) | `Kalman/OU` | 8 | `+0.87 bp` | `+0.22 bp` | `+0.65 bp` | **`+0.22 bp`** | `+1.22 bp` | sample `n=8` | — | — |
| `DOGEUSDT` (`2.081 bp`) | `AS` | 50 | `-0.04 bp` | `+0.67 bp` | `+0.62 bp` | `-0.67 bp` | **`+0.33 bp`** | `~ -0.67 bp` | **`+0.115 (+0.902)`** vs `+0.009 (-0.107)` | `48.6%` / `48.6%` / `0.1%` (`fills=0` tie) |
| `DOGEUSDT` (`2.081 bp`) | `Kalman/OU` | 12 | `+1.04 bp` | `+1.21 bp` | `+1.39 bp` | `-0.35 bp` | `+0.65 bp` | sample `n=12` | — | — |

### M14b Takeaways (Honest Verdict)
1. **FIFO Queue Priority Dominates Tick-Constrained Altcoins:** Even with **`83×–99×` wider spreads** (`1.74–2.08 bp` vs `0.021 bp`), resting 1-lot orders sit behind deep BBO queues (`AS`: 47–50 fills, `Kalman/OU`: 8–12 fills, `Ichimoku`: 4 fills, `OFI`: 0–2 fills, `DMM`: 0 fills in 15 min under conservative FIFO `QueueFillSim`).
2. **Wider Spread Alone Does Not Turn `0.0 bp` Maker Profitable:** `AS` `+1s` net markout stays **`-0.67` to `-0.69 bp`** on `DOGEUSDT`/`AVAXUSDT` (breakeven rebate **`~ -0.68 bp`**, improved from `-1.16 bp` on `BTCUSDT` but still negative at `0.0 bp`).
3. **`L1` Beats `L1..L5` on Tick-Constrained Altcoins:** Deep resting walls on `DOGEUSDT`/`AVAXUSDT` sharply dilute `L5` OFI (`DOGE +1s IC: +0.115 → +0.009`, `AVAX +1s IC: +0.174 → +0.107`).
4. **No Statistically Significant Edge (`DSR(216)`):** Swept `K=216` configs fail significance (`DSR(216) <= 0.8%`, `PBO = 48.6–51.4%`).

---

## 9. M14c: Cross-Venue Lead-Lag (`Binance USD-M` ↔ `Hyperliquid`) & `CrossVenueDefensiveMm`

Simultaneous 15-minute dual-venue capture (`captures/dual_btc_15m.lobe`, `pdec=2`, `qdec=5`, gitignored):
- **Metadata:** `984,262` events (`bn_events=977,048`, `hl_events=7,214`), `901.54 s`, `bn_frames=25,304` (`0` resyncs), `hl_frames=1,240` (`0` resyncs, `50` `l2Book` snapshots), `5.8M`, SHA-256 `b03a7385f1b81aa6a4184160802d846fd1944889d5d1789a69183ab5723e3640`.
- **Cross-Venue Basis (`BN - HL`, book updates only):** mean **`-0.414 bp`**, median **`-0.556 bp`**. *(Hyperliquid emits `BookReset` before every normal `l2Book` snapshot replacement; `leadlag.rs` preserves `prev_mid`/`prev_bb`/`prev_ba` and pending queues across Hyperliquid snapshots, updates `ret_bps` and resolves lead-lag horizons strictly on book updates, and uses wall-clock time-decayed basis EWMA.)*

### Empirical Bidirectional Lead-Lag `IC / ICIR` (Zero Look-Ahead, `ts_recv_ns`)
| Horizon | `BN → HL` `n` | `BN → HL` Mid IC (`ICIR`) | `BN → HL` OFI IC (`ICIR`) | `HL → BN` `n` | `HL → BN` Mid IC (`ICIR`) | `HL → BN` OFI IC (`ICIR`) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `+10ms` | 25,074 | **`+0.188 (+0.916)`** | **`+0.147 (+1.055)`** | 5,131 | `-0.016 (-0.080)` | `-0.017 (-0.202)` |
| `+50ms` | 25,072 | **`+0.187 (+0.915)`** | **`+0.147 (+1.061)`** | 5,131 | `+0.209 (+0.040)` | `+0.042 (-0.248)` |
| `+100ms` | 25,071 | **`+0.187 (+0.910)`** | **`+0.147 (+1.079)`** | 5,131 | `+0.160 (+0.055)` | `+0.070 (-0.053)` |
| `+500ms` | 25,048 | **`+0.188 (+0.943)`** | **`+0.150 (+1.084)`** | 5,129 | `+0.207 (-0.008)` | `+0.065 (+0.070)` |
| `+1s` | 25,043 | **`+0.186 (+0.908)`** | **`+0.149 (+1.082)`** | 5,129 | `+0.156 (-0.140)` | `+0.063 (+0.065)` |

### Single-Venue `DMM` vs `Cross-Venue DMM` (`0 / 0 µs`, `0.0 / 4.0 bp`)
| Laggard Venue | Strategy | Fills | Maker% | Gross PnL | Fees | Net PnL | Spread Cap | AdvSel `+100ms` | AdvSel `+1s` | Net Mk `+1s` | Sweep `K=54` (`PBO` / `P(OOS<0)` / Top-1 `DSR`) |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `Hyperliquid` | `Single-Venue DMM` | 567 | 100.0% | `$-177.66` | `$0.00` | `$-177.66` | `+0.11 bp` | `+0.11 bp` | `+0.14 bp` | `-0.03 bp` | — |
| `Hyperliquid` | `Cross-Venue DMM` | 148 | 100.0% | `$-102.30` | `$0.00` | `$-102.30` | `+0.11 bp` | `+0.27 bp` | `+0.27 bp` | `-0.16 bp` | `54.3%` / `70.0%` / `21.3%` (`$-17.51`, `NW t=-0.15`) |
| `Binance` | `Single-Venue DMM` | 1,306 | 100.0% | `$-150.73` | `$0.00` | `$-150.73` | `+0.02 bp` | `+0.45 bp` | `+0.45 bp` | `-0.43 bp` | — |
| `Binance` | `Cross-Venue DMM` | 588 | 99.7% | **`$-1.04`** | `$5.92` | **`$-6.96`** | `+0.02 bp` | **`+0.35 bp`** | **`+0.39 bp`** | `-0.45 bp` | `62.9%` / `58.6%` / `36.9%` (`$+58.82`, `NW t=+0.46`) |

*(Note: `Gross PnL` is verified bit-invariant across all `maker_bps` rows. On `Binance`, `Cross-Venue DMM` slashes default loss from `$-150.73 → $-6.96` (`$-1.04` gross) and turns `+$31.04` at `-0.50 bp` rebate / `+$69.03` at `-1.00 bp` rebate, yet fails statistical significance under `K=54` sweep (`NW t=+0.46`, `PBO=62.9%`, `DSR=36.9%`).)*

### Exact M14 Reproduction
```bash
# M14a: Live Alpaca smoke tests (.env sourced without echoing secrets)
set -a; source .env; set +a
./target/release/lob-runner record --venue alpaca --alpaca-feed test --symbol FAKEPACA \
  --price-decimals 2 --qty-decimals 0 --out captures/fakepaca_test.lobe --seconds 15
./target/release/lob-runner markout captures/fakepaca_test.lobe --price-decimals 2 --qty-decimals 0

# M14b: Wider-spread Binance USD-M captures
./target/release/lob-runner record --venue binance --symbol DOGEUSDT --price-decimals 5 --qty-decimals 0 \
  --out captures/dogeusdt_binance_15m.lobe --seconds 900
./target/release/lob-runner markout captures/dogeusdt_binance_15m.lobe --price-decimals 5 --qty-decimals 0
./target/release/lob-runner fee-sweep captures/dogeusdt_binance_15m.lobe --strategy all --price-decimals 5 --qty-decimals 0
./target/release/lob-runner signal-ic captures/dogeusdt_binance_15m.lobe --lambda 0.5 --price-decimals 5 --qty-decimals 0
./target/release/lob-runner sweep captures/dogeusdt_binance_15m.lobe --strategy all --blocks 8 --embargo-events 200 --price-decimals 5 --qty-decimals 0

# M14c: Dual-venue synchronous capture & cross-venue lead-lag evaluation
./target/release/lob-runner record-dual --binance-symbol BTCUSDT --hl-symbol BTC \
  --price-decimals 2 --qty-decimals 5 --out captures/dual_btc_15m.lobe --seconds 900
./target/release/lob-runner lead-lag captures/dual_btc_15m.lobe --price-decimals 2 --qty-decimals 5
./target/release/lob-runner cross-venue-eval captures/dual_btc_15m.lobe --laggard hyperliquid \
  --price-decimals 2 --qty-decimals 5 --sweep --blocks 8 --embargo-events 200
./target/release/lob-runner cross-venue-eval captures/dual_btc_15m.lobe --laggard binance \
  --price-decimals 2 --qty-decimals 5 --sweep --blocks 8 --embargo-events 200
```

### M14c Verdict
**Binance USD-M strongly leads Hyperliquid** across all sub-second horizons (`+10ms..+1s`: `Mid IC = +0.186..+0.188`, `Mid ICIR = +0.91..+0.94`, `OFI IC = +0.147..+0.150`, `OFI ICIR = +1.06..+1.08` across `~25,050` book updates), whereas `Hyperliquid → Binance` has `ICIR ≈ 0`. However, because Hyperliquid's WS `l2Book` only refreshes `50` times in `15 min` and non-colocated execution suffers latency/queue drag, neither direction achieves statistically significant `0.0 bp` maker alpha (`PBO = 54.3–62.9%`, `DSR(54) = 21.3–36.9%`, `NW t ≤ +0.46`).
