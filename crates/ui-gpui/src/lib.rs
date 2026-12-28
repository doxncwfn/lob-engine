pub mod state;
#[cfg(target_family = "wasm")]
mod views;
#[cfg(target_family = "wasm")]
mod web_io;

#[cfg(target_family = "wasm")]
pub use wasm_app::LobPlayground;

#[cfg(target_family = "wasm")]
mod wasm_app {
    use crate::state::{ActiveTab, AppState, L3Mode, TapeKind, VenueChoice};
    use crate::views::{BG, TEXT, bench_tab, header, l3_tab, live_tab, replay_tab};
    use crate::web_io::{
        BrowserMsg, FeedHandle, SharedInbox, browser_now_ns, fetch_binance_snapshot,
        install_file_drop_listener,
    };
    use gpui::{
        App, AppContext, Context, Render, Window, WindowOptions, div, prelude::*, px, rgb,
    };
    use lob_feed::{COINBASE_WS_URL, VenueAdapter, coinbase_full_subscribe};
    use std::borrow::Cow;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::time::Duration;
    use wasm_bindgen::prelude::*;

    const FONT_BYTES: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");

    pub struct LobPlayground {
        pub state: AppState,
        pub inbox: SharedInbox,
        feed: FeedHandle,
    }

    impl LobPlayground {
        fn new(cx: &mut Context<Self>) -> Self {
            let inbox: SharedInbox = Rc::new(RefCell::new(VecDeque::new()));
            install_file_drop_listener(Rc::clone(&inbox));

            // 80ms UI refresh timer draining browser WS/fetch/drop inbox and ticking Demo Stream.
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(80))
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
            }
        }

        pub fn select_venue(&mut self, venue: VenueChoice, cx: &mut Context<Self>) {
            self.feed.disconnect();
            self.inbox.borrow_mut().clear();
            self.state.live.switch_venue(venue);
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
                    BrowserMsg::NetError(err) => {
                        self.state.live.last_error = Some(err.clone());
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

            if dirty {
                cx.notify();
            }
        }
    }

    impl Render for LobPlayground {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let body = match self.state.active_tab {
                ActiveTab::LiveL2 => live_tab::render_live_tab(self, cx).into_any_element(),
                ActiveTab::Replay => replay_tab::render_replay_tab(self, cx).into_any_element(),
                ActiveTab::L3Reconcile => l3_tab::render_l3_tab(self, cx).into_any_element(),
                ActiveTab::Benchmarks => bench_tab::render_bench_tab(self, cx).into_any_element(),
            };

            div()
                .size_full()
                .bg(rgb(BG))
                .text_color(rgb(TEXT))
                .font_family("JetBrains Mono")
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
