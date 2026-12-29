use lob_vol::{
    OptionQuote, VolSurface, compute_gex, parse_deribit_book_summary, sample_btc_chain,
};

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum VolMode {
    Mock,
    DeribitLive,
}

/// State for Tab 5 (`Vol & GEX`), isolated from `state.rs` so `state.rs` stays 100% zero-`f64`.
pub struct VolLabState {
    pub mode: VolMode,
    pub surface: VolSurface,
    pub quotes: Vec<OptionQuote>,
    pub source_label: String,
    pub quote_count: usize,
    pub selected_expiry: usize,
    pub last_error: Option<String>,
    pub tick_seq: u64,
    pub auto_orbit: bool,
    pub hover_hm: Option<(usize, usize)>,
    pub gex_net_mode: bool,
    pub term_show_rr: bool,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub dragging: bool,
    pub last_drag_x: f32,
    pub last_drag_y: f32,
}

impl Default for VolLabState {
    fn default() -> Self {
        Self::new()
    }
}

impl VolLabState {
    pub fn new() -> Self {
        let quotes = sample_btc_chain(95_000.0);
        let quote_count = quotes.len();
        let surface = VolSurface::build(&quotes, 95_000.0);
        Self {
            mode: VolMode::Mock,
            surface,
            quotes,
            source_label: "Mock BTC".to_owned(),
            quote_count,
            selected_expiry: 0,
            last_error: None,
            tick_seq: 0,
            auto_orbit: false,
            hover_hm: None,
            gex_net_mode: false,
            term_show_rr: false,
            yaw_deg: 38.0,
            pitch_deg: 32.0,
            dragging: false,
            last_drag_x: 0.0,
            last_drag_y: 0.0,
        }
    }

    pub fn load_mock(&mut self) {
        let quotes = sample_btc_chain(95_000.0);
        self.quote_count = quotes.len();
        self.surface = VolSurface::build(&quotes, 95_000.0);
        self.quotes = quotes;
        self.mode = VolMode::Mock;
        self.source_label = "Mock BTC".to_owned();
        self.selected_expiry = 0;
        self.last_error = None;
    }

    pub fn on_deribit_json(&mut self, raw: &str, now_unix_s: u64) {
        match parse_deribit_book_summary(raw, now_unix_s) {
            Ok(quotes) if !quotes.is_empty() => {
                let spot = quotes[0].forward.max(1.0);
                self.quote_count = quotes.len();
                self.surface = VolSurface::build(&quotes, spot);
                self.quotes = quotes;
                self.mode = VolMode::DeribitLive;
                self.source_label = "Deribit Live".to_owned();
                if self.selected_expiry >= self.surface.slices.len() {
                    self.selected_expiry = 0;
                }
                self.last_error = None;
            }
            Ok(_) => {
                self.last_error = Some("Deribit: 0 valid option quotes".to_owned());
            }
            Err(e) => {
                self.last_error = Some(format!("Deribit parse err: {e}"));
            }
        }
    }

    /// Updates mock surface with live L2 spot + subtle deterministic IV/OI jitter,
    /// or re-anchors live Deribit GEX against the latest L2 spot price.
    pub fn tick_live(&mut self, live_spot: Option<f64>) {
        match self.mode {
            VolMode::Mock => {
                self.tick_seq = self.tick_seq.wrapping_add(1);
                let base_spot = live_spot.filter(|s| *s > 1.0).unwrap_or(95_000.0);
                let t_seq = self.tick_seq as f64;
                let spot = base_spot * (1.0 + 0.0045 * (t_seq * 0.19).sin());
                let mut quotes = sample_btc_chain(spot);
                for (i, q) in quotes.iter_mut().enumerate() {
                    let ph = t_seq * 0.27 + i as f64 * 0.13;
                    let wave = (t_seq * 0.35 + (q.strike / spot - 1.0) * 14.0 + q.t_years * 4.0)
                        .sin();
                    q.mark_iv = (q.mark_iv * (1.0 + 0.022 * ph.sin())).clamp(0.08, 3.0);
                    q.open_interest = (q.open_interest * (1.0 + 0.22 * wave)).max(1.0);
                    q.bid_usd = None;
                    q.ask_usd = None;
                }
                self.quote_count = quotes.len();
                self.surface = VolSurface::build(&quotes, spot);
                self.quotes = quotes;
                if self.selected_expiry >= self.surface.slices.len() {
                    self.selected_expiry = 0;
                }
            }
            VolMode::DeribitLive => {
                if let Some(spot) = live_spot.filter(|s| *s > 1.0)
                    && !self.quotes.is_empty()
                {
                    self.surface.gex = compute_gex(&self.quotes, spot);
                    self.surface.spot = spot;
                }
            }
        }
    }

    /// Total-variance linear interpolation across maturity `T` between consecutive SVI slices:
    /// `w(k, T) = (1 - α) * w_i(k) + α * w_{i+1}(k)`, `iv = sqrt(w / T)`.
    pub fn interp_iv_at(&self, t_years: f64, k: f64) -> f64 {
        let slices = &self.surface.slices;
        if slices.is_empty() {
            return 0.0;
        }
        let t = t_years.max(1e-4);
        if slices.len() == 1 || t <= slices[0].t_years {
            return slices[0].svi.iv(k, slices[0].t_years);
        }
        let last = &slices[slices.len() - 1];
        if t >= last.t_years {
            return last.svi.iv(k, last.t_years);
        }
        for pair in slices.windows(2) {
            let s0 = &pair[0];
            let s1 = &pair[1];
            if t >= s0.t_years && t <= s1.t_years {
                let dt = (s1.t_years - s0.t_years).max(1e-8);
                let alpha = ((t - s0.t_years) / dt).clamp(0.0, 1.0);
                let w = (1.0 - alpha) * s0.svi.total_var(k) + alpha * s1.svi.total_var(k);
                return (w.max(1e-6) / t).sqrt();
            }
        }
        last.svi.iv(k, last.t_years)
    }

    pub fn reset_orbit(&mut self) {
        self.yaw_deg = 38.0;
        self.pitch_deg = 32.0;
    }

    pub fn orbit_delta(&mut self, dx: f32, dy: f32) {
        self.yaw_deg = (self.yaw_deg - dx * 0.45).rem_euclid(360.0);
        self.pitch_deg = (self.pitch_deg + dy * 0.35).clamp(8.0, 78.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vol_lab_state_initializes_surface_and_gex() {
        let mut v = VolLabState::new();
        assert_eq!(v.mode, VolMode::Mock);
        assert!((v.pitch_deg - 32.0).abs() < 1e-4);
        assert!(!v.surface.slices.is_empty());
        assert!(!v.surface.gex.by_strike.is_empty());
        assert!(v.surface.gex.call_wall.is_some());
        assert!(v.surface.gex.put_wall.is_some());
        v.orbit_delta(20.0, -10.0);
        assert!((v.yaw_deg - 29.0).abs() < 1e-4);
        assert!((v.pitch_deg - 28.5).abs() < 1e-4);
        v.orbit_delta(100.0, 0.0);
        assert!((0.0..360.0).contains(&v.yaw_deg));
    }

    #[test]
    fn tick_live_updates_mock_and_reanchors_live_gex() {
        let mut v = VolLabState::new();
        v.tick_live(Some(96_500.0));
        assert_eq!(v.tick_seq, 1);
        assert!((v.surface.spot - 96_500.0).abs() < 500.0);

        v.mode = VolMode::DeribitLive;
        v.tick_live(Some(98_200.0));
        assert!((v.surface.spot - 98_200.0).abs() < 1e-6);
        assert!((v.surface.gex.spot - 98_200.0).abs() < 1e-6);
    }

    #[test]
    fn interp_iv_at_matches_slice_endpoints_and_interpolates_mid() {
        let v = VolLabState::new();
        assert!(v.surface.slices.len() >= 2);
        let s0 = &v.surface.slices[0];
        let s1 = &v.surface.slices[1];
        let k = -0.10;
        let iv0 = v.interp_iv_at(s0.t_years, k);
        let iv1 = v.interp_iv_at(s1.t_years, k);
        assert!((iv0 - s0.svi.iv(k, s0.t_years)).abs() < 1e-6);
        assert!((iv1 - s1.svi.iv(k, s1.t_years)).abs() < 1e-6);

        let t_mid = 0.5 * (s0.t_years + s1.t_years);
        let iv_mid = v.interp_iv_at(t_mid, k);
        let w_mid = 0.5 * (s0.svi.total_var(k) + s1.svi.total_var(k));
        let expected = (w_mid.max(1e-6) / t_mid).sqrt();
        assert!((iv_mid - expected).abs() < 1e-6);
        assert!(iv_mid.is_finite() && iv_mid > 0.05 && iv_mid < 3.0);
    }
}
