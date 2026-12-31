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
5. **US Equities Extension (M13c):** `lob-engine` now supports Alpaca Market Data v2 WS (`iex`/`sip`/`test`, `Venue::Alpaca = 3`, RFC-3339 ns timestamps, round-lot ×100 scaling, atomic BBO batches) feeding straight into the exact same `FlatBook<5>` / `LOBE0001` / `markout` / `latency-decay` / `sweep` pipeline. Live Alpaca smoke testing awaits `APCA_API_KEY_ID` / `APCA_API_SECRET_KEY` on the host.
