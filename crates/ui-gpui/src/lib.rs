pub mod order_flow;
pub mod state;
pub mod strat_state;
pub mod vol_state;
#[cfg(target_family = "wasm")]
mod views;
#[cfg(target_family = "wasm")]
mod web_io;

#[cfg(target_family = "wasm")]
pub use wasm_app::{ChartAnimState, LobPlayground};

#[cfg(target_family = "wasm")]
mod wasm_app {
    use crate::state::{ActiveTab, AppState, L3Mode, TapeKind, VenueChoice};
    use crate::views::{BG, TEXT, bench_tab, header, l3_tab, live_tab, replay_tab, strategy_tab, vol_tab};
    use crate::web_io::{
        BrowserMsg, FeedHandle, SharedInbox, browser_now_ns, browser_now_unix_s,
        fetch_binance_snapshot, fetch_deribit_options, install_file_drop_listener,
    };
    use gpui::{
        App, AppContext, Context, Render, Window, WindowOptions, div, prelude::*, px, rgb,
    };
    use lob_book::L2Book;
    use lob_feed::{COINBASE_WS_URL, VenueAdapter, coinbase_full_subscribe};
    use std::borrow::Cow;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::time::Duration;
    use wasm_bindgen::prelude::*;

    const FONT_BYTES: &[u8] = include_bytes!("../assets/fonts/IBMPlexMono-Medium.ttf");

    pub struct ChartAnimState {
        pub initialized: bool,
        pub view_min: f32,
        pub view_max: f32,
        pub last_frac: f32,
        pub has_last_frac: bool,
        pub y_auto: bool,
        pub y_manual_min: f32,
        pub y_manual_max: f32,
        pub y_last_close: f32,
        pub y_dragging: bool,
        pub y_drag_last_y: f32,
        pub x_dragging: bool,
        pub x_drag_last_x: f32,
        pub x_drag_last_y: f32,
        pub x_drag_accum: f32,
        pub depth_bid_fracs: [f32; 15],
        pub depth_ask_fracs: [f32; 15],
        pub depth_hover: Option<(bool, usize)>,
        pub spark_obi_fracs: Vec<f32>,
        pub vwap_alpha: f32,
        pub sma7_alpha: f32,
        pub ema14_alpha: f32,
        pub bb20_alpha: f32,
        pub ichi_alpha: f32,
        pub rsi14_alpha: f32,
        pub cvd_alpha: f32,
    }

    impl Default for ChartAnimState {
        fn default() -> Self {
            let ind = crate::state::IndicatorFlags::default();
            Self {
                initialized: false,
                view_min: 0.0,
                view_max: 100.0,
                last_frac: 0.5,
                has_last_frac: false,
                y_auto: true,
                y_manual_min: 0.0,
                y_manual_max: 100.0,
                y_last_close: 0.0,
                y_dragging: false,
                y_drag_last_y: 0.0,
                x_dragging: false,
                x_drag_last_x: 0.0,
                x_drag_last_y: 0.0,
                x_drag_accum: 0.0,
                depth_bid_fracs: [0.0; 15],
                depth_ask_fracs: [0.0; 15],
                depth_hover: None,
                spark_obi_fracs: Vec::new(),
                vwap_alpha: if ind.vwap { 1.0 } else { 0.0 },
                sma7_alpha: if ind.sma7 { 1.0 } else { 0.0 },
                ema14_alpha: if ind.ema14 { 1.0 } else { 0.0 },
                bb20_alpha: if ind.bb20 { 1.0 } else { 0.0 },
                ichi_alpha: if ind.ichimoku { 1.0 } else { 0.0 },
                rsi14_alpha: if ind.rsi14 { 1.0 } else { 0.0 },
                cvd_alpha: if ind.cvd { 1.0 } else { 0.0 },
            }
        }
    }

    pub struct LobPlayground {
        pub state: AppState,
        pub inbox: SharedInbox,
        feed: FeedHandle,
        pub chart_anim: ChartAnimState,
        vol_tick_div: u32,
    }

    impl LobPlayground {
        fn new(cx: &mut Context<Self>) -> Self {
            let inbox: SharedInbox = Rc::new(RefCell::new(VecDeque::new()));
            install_file_drop_listener(Rc::clone(&inbox));

            // 25ms UI refresh timer draining browser WS/fetch/drop inbox and ticking Demo Stream.
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(25))
                        .await;
                    let keep = this.update(cx, |view, cx| {
                        view.on_tick(cx);
                    });
                    if keep.is_err() {
                        break;
                    }
                }
            })
            .detach();

            Self {
                state: AppState::new(),
                inbox,
                feed: FeedHandle::default(),
                chart_anim: ChartAnimState::default(),
                vol_tick_div: 0,
            }
        }

        pub fn select_venue(&mut self, venue: VenueChoice, cx: &mut Context<Self>) {
            if self.state.live.venue == venue {
                return;
            }
            self.feed.disconnect();
            self.inbox.borrow_mut().clear();
            self.state.switch_venue(venue);
            self.chart_anim.initialized = false;
            self.chart_anim.y_auto = true;
            self.chart_anim.has_last_frac = false;
            self.chart_anim.y_dragging = false;
            self.chart_anim.x_dragging = false;
            match venue {
                VenueChoice::OfflineDemo => {}
                VenueChoice::BinanceUsdm => {
                    let depth_ws_url = self.state.live.binance.depth_ws_url();
                    let trades_ws_url = self.state.live.binance.trades_ws_url();
                    if let Some(snap_url) = self.state.live.binance.rest_snapshot_url() {
                        self.feed.connect_binance(
                            &depth_ws_url,
                            &trades_ws_url,
                            snap_url,
                            Rc::clone(&self.inbox),
                        );
                    }
                }
                VenueChoice::Hyperliquid => {
                    let ws_url = self.state.live.hyperliquid.ws_url();
                    let subs = self.state.live.hyperliquid.subscribe_messages();
                    self.feed
                        .connect_hyperliquid(&ws_url, subs, Rc::clone(&self.inbox));
                }
            }
            cx.notify();
        }

        pub fn select_l3_mode(&mut self, mode: L3Mode, cx: &mut Context<Self>) {
            self.feed.disconnect_coinbase();
            self.state.l3_lab.switch_mode(mode);
            if mode == L3Mode::LiveCoinbase {
                self.feed.connect_coinbase(
                    COINBASE_WS_URL,
                    coinbase_full_subscribe("BTC-USD"),
                    Rc::clone(&self.inbox),
                );
            }
            cx.notify();
        }

        pub fn fetch_deribit(&mut self, cx: &mut Context<Self>) {
            fetch_deribit_options(
                lob_vol::DERIBIT_BTC_OPTIONS_URL.to_owned(),
                Rc::clone(&self.inbox),
            );
            cx.notify();
        }

        pub fn select_vol_mode(
            &mut self,
            mode: crate::vol_state::VolMode,
            cx: &mut Context<Self>,
        ) {
            match mode {
                crate::vol_state::VolMode::Mock => {
                    self.state.vol_lab.load_mock();
                }
                crate::vol_state::VolMode::DeribitLive => {
                    self.state.vol_lab.mode = crate::vol_state::VolMode::DeribitLive;
                    self.fetch_deribit(cx);
                }
            }
            cx.notify();
        }

        fn on_tick(&mut self, cx: &mut Context<Self>) {
            let mut dirty = false;
            let now = browser_now_ns();
            let msgs: Vec<BrowserMsg> = self.inbox.borrow_mut().drain(..).collect();

            for msg in msgs {
                dirty = true;
                match msg {
                    BrowserMsg::BinanceWs(txt) => {
                        if self.state.live.venue == VenueChoice::BinanceUsdm
                            && self.state.live.on_binance_ws_text(&txt, now)
                            && let Some(snap_url) = self.state.live.binance.rest_snapshot_url()
                        {
                            fetch_binance_snapshot(snap_url, Rc::clone(&self.inbox));
                        }
                    }
                    BrowserMsg::BinanceSnapshot(txt) => {
                        if self.state.live.venue == VenueChoice::BinanceUsdm
                            && self.state.live.on_binance_rest_snapshot(&txt, now)
                            && let Some(snap_url) = self.state.live.binance.rest_snapshot_url()
                        {
                            fetch_binance_snapshot(snap_url, Rc::clone(&self.inbox));
                        }
                    }
                    BrowserMsg::HyperliquidWs(txt) => {
                        if self.state.live.venue == VenueChoice::Hyperliquid {
                            self.state.live.on_hyperliquid_ws_text(&txt, now);
                        }
                    }
                    BrowserMsg::CoinbaseWs(txt) => {
                        if self.state.l3_lab.mode == L3Mode::LiveCoinbase {
                            self.state.l3_lab.on_coinbase_ws_text(&txt);
                        }
                    }
                    BrowserMsg::CoinbaseError(err) => {
                        self.state.l3_lab.live_last_err = Some(err.clone());
                        self.state.live.push_tape(TapeKind::RiskReject, err);
                    }
                    BrowserMsg::DeribitOptions(txt) => {
                        self.state.vol_lab.on_deribit_json(&txt, browser_now_unix_s());
                    }
                    BrowserMsg::NetError(err) => {
                        self.state.live.last_error = Some(err.clone());
                        self.state.vol_lab.last_error = Some(err.clone());
                        self.state.live.push_tape(TapeKind::RiskReject, err);
                    }
                    BrowserMsg::FileLoaded { name, bytes } => {
                        self.state.replay.load_lobe_bytes(&name, &bytes);
                        self.state.replay.run_and_verify();
                        self.state.active_tab = ActiveTab::Replay;
                    }
                }
            }

            if self.state.live.venue == VenueChoice::OfflineDemo {
                self.state.live.tick_offline_demo();
                dirty = true;
            }

            if self.state.strat_lab.live_running
                && (self.state.active_tab == ActiveTab::StrategyLab || !dirty)
            {
                let pdec = self.state.live.venue.price_decimals();
                let qdec = self.state.live.venue.qty_decimals();
                let last_seq = self.state.strat_lab.last_seen_trade_seq;
                // Drain ONLY newly arrived trades in oldest-to-newest FIFO order.
                let new_trades: Vec<(lob_core::Side, i64, i64)> = self
                    .state
                    .live
                    .recent_trades
                    .iter()
                    .rev()
                    .filter(|t| t.seq > last_seq)
                    .map(|t| (t.side, t.price, t.qty))
                    .collect();
                if let Some(newest) = self.state.live.recent_trades.front()
                    && newest.seq > last_seq
                {
                    self.state.strat_lab.last_seen_trade_seq = newest.seq;
                }
                if self.state.active_tab == ActiveTab::StrategyLab {
                    self.state.strat_lab.on_live_step(
                        &self.state.live.book,
                        &new_trades,
                        &self.state.vol_lab.surface,
                        pdec,
                        qdec,
                        now,
                        browser_now_ns,
                    );
                    dirty = true;
                } else {
                    let atm_iv = self
                        .state
                        .vol_lab
                        .surface
                        .slices
                        .first()
                        .map(|s| s.atm_iv)
                        .unwrap_or(0.55);
                    let gex_long_gamma =
                        self.state.vol_lab.surface.gex.regime == lob_vol::GexRegime::LongGamma;
                    self.state.strat_lab.arena.on_step_trades(
                        &self.state.live.book,
                        &new_trades,
                        atm_iv,
                        gex_long_gamma,
                        pdec,
                        qdec,
                        now,
                        browser_now_ns,
                    );
                }
            }

            if self.state.active_tab == ActiveTab::VolGex {
                self.vol_tick_div = self.vol_tick_div.wrapping_add(1);
                if self.state.vol_lab.auto_orbit && !self.state.vol_lab.dragging {
                    self.state.vol_lab.orbit_delta(0.8, 0.0);
                    dirty = true;
                }
                let pdec = self.state.live.venue.price_decimals();
                let live_spot = self
                    .state
                    .live
                    .book
                    .mid_price_x2()
                    .map(|m2| (m2 as f64) / (2.0 * 10f64.powi(i32::from(pdec))));
                if self.vol_tick_div.is_multiple_of(5) {
                    self.state.vol_lab.tick_live(live_spot);
                    dirty = true;
                }
                if self.state.vol_lab.mode == crate::vol_state::VolMode::DeribitLive
                    && self.vol_tick_div.is_multiple_of(63)
                {
                    fetch_deribit_options(
                        lob_vol::DERIBIT_BTC_OPTIONS_URL.to_owned(),
                        Rc::clone(&self.inbox),
                    );
                }
            }

            if dirty {
                cx.notify();
            }
        }
    }

    impl Render for LobPlayground {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let body = match self.state.active_tab {
                ActiveTab::LiveL2 => live_tab::render_live_tab(self, window, cx).into_any_element(),
                ActiveTab::Replay => replay_tab::render_replay_tab(self, cx).into_any_element(),
                ActiveTab::L3Reconcile => l3_tab::render_l3_tab(self, cx).into_any_element(),
                ActiveTab::Benchmarks => bench_tab::render_bench_tab(self, cx).into_any_element(),
                ActiveTab::VolGex => vol_tab::render_vol_tab(self, cx).into_any_element(),
                ActiveTab::StrategyLab => {
                    strategy_tab::render_strategy_tab(self, cx).into_any_element()
                }
            };

            div()
                .size_full()
                .bg(rgb(BG))
                .text_color(rgb(TEXT))
                .font_family("IBM Plex Mono")
                .flex()
                .flex_col()
                .gap(px(12.0))
                .p(px(14.0))
                .child(header::render_header(self, cx))
                .child(body)
        }
    }

    #[wasm_bindgen(start)]
    pub fn start() {
        gpui_platform::web_init();
        gpui_platform::single_threaded_web().run(|cx: &mut App| {
            let _ = cx
                .text_system()
                .add_fonts(vec![Cow::Borrowed(FONT_BYTES)]);
            let opening = cx.open_window(WindowOptions::default(), |_window, cx| {
                cx.new(LobPlayground::new)
            });
            cx.spawn(async move |_cx| {
                let _ = opening.await;
            })
            .detach();
        });
    }
}
