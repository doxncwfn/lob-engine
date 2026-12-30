use crate::LobPlayground;
use crate::state::{ActiveTab, VenueChoice};
use crate::views::{ACCENT, AMBER, AMBER_BG, BORDER, CARD, GREEN, GREEN_BG, MUTED, PANEL, TEXT, pill};
use gpui::{Context, IntoElement, div, prelude::*, px, rgb};

pub fn render_header(view: &LobPlayground, cx: &mut Context<LobPlayground>) -> impl IntoElement {
    let active_tab = view.state.active_tab;
    let active_venue = view.state.live.venue;
    let (sync_text, is_synced) = view.state.live.sync_badge();
    let resyncs = view.state.live.resync_count;
    let frames = view.state.live.ws_frames;

    let tab_btn = |id: &'static str, label: &'static str, tab: ActiveTab, cx: &mut Context<LobPlayground>| {
        let selected = active_tab == tab;
        div()
            .id(id)
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(5.0))
            .cursor_pointer()
            .bg(rgb(if selected { ACCENT } else { CARD }))
            .border_1()
            .border_color(rgb(if selected { ACCENT } else { BORDER }))
            .text_size(px(11.0))
            .text_color(rgb(if selected { 0x0b0f14 } else { TEXT }))
            .whitespace_nowrap()
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.state.active_tab = tab;
                cx.notify();
            }))
            .child(label)
    };

    let venue_btn = |id: &'static str, venue: VenueChoice, cx: &mut Context<LobPlayground>| {
        let selected = active_venue == venue;
        div()
            .id(id)
            .px(px(7.0))
            .py(px(3.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .bg(rgb(if selected { 0x1f3147 } else { CARD }))
            .border_1()
            .border_color(rgb(if selected { ACCENT } else { BORDER }))
            .text_size(px(10.5))
            .text_color(rgb(if selected { ACCENT } else { MUTED }))
            .whitespace_nowrap()
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.select_venue(venue, cx);
            }))
            .child(venue.label())
    };

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .pb(px(10.0))
        .border_b_1()
        .border_color(rgb(BORDER))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(16.0))
                                .text_color(rgb(ACCENT))
                                .whitespace_nowrap()
                                .child("lob-engine"),
                        )
                        .child(tab_btn("tab-live", "Live L2 & Paper OMS", ActiveTab::LiveL2, cx))
                        .child(tab_btn(
                            "tab-replay",
                            "Deterministic Replay",
                            ActiveTab::Replay,
                            cx,
                        ))
                        .child(tab_btn(
                            "tab-l3",
                            "L3 & Reconcile",
                            ActiveTab::L3Reconcile,
                            cx,
                        ))
                        .child(tab_btn(
                            "tab-bench",
                            "Benchmarks & Arch",
                            ActiveTab::Benchmarks,
                            cx,
                        ))
                        .child(tab_btn("tab-vol", "Vol & GEX", ActiveTab::VolGex, cx))
                        .child(tab_btn(
                            "tab-strat",
                            "Strategy Lab",
                            ActiveTab::StrategyLab,
                            cx,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.0))
                        .child(venue_btn("venue-demo", VenueChoice::OfflineDemo, cx))
                        .child(venue_btn("venue-hl", VenueChoice::Hyperliquid, cx))
                        .child(venue_btn("venue-bn", VenueChoice::BinanceUsdm, cx))
                        .child(pill(
                            sync_text,
                            rgb(if is_synced { GREEN } else { AMBER }),
                            rgb(if is_synced { GREEN_BG } else { AMBER_BG }),
                            rgb(if is_synced { GREEN } else { AMBER }),
                        ))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(rgb(MUTED))
                                .child(format!("resyncs={resyncs} · frames={frames}")),
                        ),
                ),
        )
        .child(
            div()
                .w_full()
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(5.0))
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .text_size(px(11.0))
                .text_color(rgb(AMBER))
                .child(
                    "Architecture Boundary: Native M1 Max = 11.1 ns FlatBook delta · 35 ns Risk+OMS · 0 heap allocs  |  Browser WASM (GPUI Web) = interactive playground reusing real Rust engine crates (no JS re-implementation)",
                ),
        )
}
