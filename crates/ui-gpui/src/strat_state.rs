use crate::state::SAMPLE_CAPTURE_BYTES;
use lob_book::FlatBook;
use lob_core::{NormalizedEvent, Side};
use lob_replay::RkyvZstdReader;
use lob_strategy::{ArenaSnapshot, BottleneckProbe, FeeModel, StrategyArena, StrategyId};
use lob_vol::{GexRegime, VolSurface};
use std::io::Cursor;

/// Wrapper for Tab 6 (`Strategy Lab`), keeping `state.rs` 100% zero-`f64`.
pub struct StratLabState {
    pub arena: StrategyArena,
    pub selected_lane: usize,
    pub live_running: bool,
    pub alpha_view: bool,
    pub show_portfolio: bool,
    pub fee_preset: usize,
    pub horizon_bars: usize,
    pub last_seen_trade_seq: u64,
    pub last_status: String,
    pub last_snapshot: ArenaSnapshot,
    cached_replay_events: Vec<NormalizedEvent>,
}

impl Default for StratLabState {
    fn default() -> Self {
        Self::new()
    }
}

impl StratLabState {
    pub fn new() -> Self {
        let fees = FeeModel {
            maker_bps: 0.0,
            taker_bps: 4.0,
        };
        let arena = StrategyArena::new(fees, 10);
        let last_snapshot = arena.snapshot();
        Self {
            arena,
            selected_lane: StrategyId::Black76GammaScalp.idx(),
            live_running: true,
            alpha_view: false,
            show_portfolio: true,
            fee_preset: 0,
            horizon_bars: 10,
            last_seen_trade_seq: 0,
            last_status: "Live ready".to_owned(),
            last_snapshot,
            cached_replay_events: Vec::new(),
        }
    }

    pub fn set_fee_preset(&mut self, preset: usize) {
        self.fee_preset = preset;
        let fees = match preset {
            0 => FeeModel {
                maker_bps: 0.0,
                taker_bps: 4.0,
            },
            1 => FeeModel {
                maker_bps: -1.0,
                taker_bps: 4.0,
            },
            _ => FeeModel {
                maker_bps: 2.0,
                taker_bps: 5.0,
            },
        };
        self.arena.set_fees(fees);
        self.last_status = format!("Fee {:.0}/{:.0}bp", fees.maker_bps, fees.taker_bps);
    }

    pub fn set_horizon(&mut self, h: usize) {
        self.horizon_bars = h;
        self.arena.set_horizon(h);
        self.last_status = format!("IC horizon h={h}b");
    }

    pub fn set_probe(&mut self, probe: BottleneckProbe) {
        self.arena.probe = probe;
        self.last_status = format!("Probe: {}", probe.label());
        self.last_snapshot = self.arena.snapshot();
    }

    pub fn toggle_lane(&mut self, idx: usize) {
        let cur = self.arena.is_enabled(idx);
        self.arena.set_enabled(idx, !cur);
        self.last_snapshot = self.arena.snapshot();
    }

    pub fn reset(&mut self) {
        self.arena.reset();
        self.last_seen_trade_seq = 0;
        self.last_snapshot = self.arena.snapshot();
        self.last_status = "Reset".to_owned();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_live_step(
        &mut self,
        book: &FlatBook<5>,
        trades: &[(Side, i64, i64)],
        vol: &VolSurface,
        pdec: u8,
        qdec: u8,
        now_ns: u64,
        clock_ns: impl Fn() -> u64,
    ) {
        if !self.live_running {
            return;
        }
        self.arena.set_bar_secs(0.32); // 4 * 80ms UI tick interval
        let atm_iv = vol.slices.first().map(|s| s.atm_iv).unwrap_or(0.55);
        let gex_long_gamma = vol.gex.regime == GexRegime::LongGamma;
        self.arena.on_step_trades(
            book,
            trades,
            atm_iv,
            gex_long_gamma,
            pdec,
            qdec,
            now_ns,
            clock_ns,
        );
        self.last_snapshot = self.arena.snapshot();
    }

    /// Runs the embedded `.lobe` capture through all 5 strategies deterministically.
    pub fn run_embedded_replay(&mut self, vol: &VolSurface) {
        if self.cached_replay_events.is_empty()
            && let Ok(reader) = RkyvZstdReader::new(Cursor::new(SAMPLE_CAPTURE_BYTES))
            && let Ok(evs) = reader.collect::<Result<Vec<_>, _>>()
        {
            self.cached_replay_events = evs;
        }
        if self.cached_replay_events.is_empty() {
            self.last_status = "Replay decode empty".to_owned();
            return;
        }
        let atm_iv = vol.slices.first().map(|s| s.atm_iv).unwrap_or(0.58);
        let gex_long_gamma = vol.gex.regime == GexRegime::LongGamma;
        self.live_running = false;
        self.arena.set_bar_secs(1.0);
        self.arena.run_replay_events(
            &self.cached_replay_events,
            2,
            3,
            atm_iv,
            gex_long_gamma,
        );
        self.last_snapshot = self.arena.snapshot();
        let bars = self.last_snapshot.lanes.first().map(|l| l.stats.bars).unwrap_or(0);
        self.last_status = format!(
            "Replayed {} ev ({bars} bars)",
            self.cached_replay_events.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lob_vol::sample_btc_chain;

    #[test]
    fn embedded_lobe_replay_runs_all_five_strategies() {
        let quotes = sample_btc_chain(95_000.0);
        let vol = VolSurface::build(&quotes, 95_000.0);
        let mut s = StratLabState::new();
        s.run_embedded_replay(&vol);
        assert_eq!(s.last_snapshot.lanes.len(), 5);
        for lane in &s.last_snapshot.lanes {
            assert!(lane.stats.bars > 100, "{} bars={}", lane.id.label(), lane.stats.bars);
            assert!(lane.stats.net_pnl_usd.is_finite());
            assert!(
                lane.stats.position_btc.abs() <= 2.001,
                "{} pos={}",
                lane.id.label(),
                lane.stats.position_btc
            );
        }
        let b76 = &s.last_snapshot.lanes[StrategyId::Black76GammaScalp.idx()];
        assert!(b76.stats.fills < 200, "b76 churned {} fills", b76.stats.fills);
        assert!(
            s.last_snapshot.lanes.iter().any(|l| l.stats.ic.is_some()),
            "expected at least one strategy with non-flat IC on sample_capture.lobe"
        );
    }
}
