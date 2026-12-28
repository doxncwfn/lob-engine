use crate::LobPlayground;
use crate::state::{TapeKind, VenueChoice, fmt_fixed};
use crate::views::{
    ACCENT, AMBER, BORDER, CARD, GREEN, GREEN_BG, MUTED, RED, RED_BG, TEXT, charts, panel_card,
    pill,
};
use crate::web_io::browser_now_ns;
use gpui::{Context, IntoElement, div, prelude::*, px, relative, rgb};
use lob_book::L2Book;
use lob_core::Side;

pub fn render_live_tab(view: &LobPlayground, cx: &mut Context<LobPlayground>) -> impl IntoElement {
    let live = &view.state.live;
    let pdec = live.venue.price_decimals();
    let qdec = live.venue.qty_decimals();
    let (mut asks, bids) = view.state.ladder_snapshot();
    // Show asks descending (worst at top, best right above spread).
    asks.reverse();

    let max_qty = asks
        .iter()
        .chain(bids.iter())
        .map(|l| l.qty.0)
        .max()
        .unwrap_or(1)
        .max(1);

    let spread_txt = live
        .book
        .spread_ticks()
        .map(|s| fmt_fixed(s, pdec))
        .unwrap_or_else(|| "-".to_owned());
    let mid_x2_txt = live
        .book
        .mid_price_x2()
        .map(|m| m.to_string())
        .unwrap_or_else(|| "-".to_owned());
    let micro_txt = live
        .book
        .microprice_scaled()
        .map(|m| m.to_string())
        .unwrap_or_else(|| "-".to_owned());
    let obi_ppm = live.book.top_k_obi_ppm();
    let obi_frac = (obi_ppm.unsigned_abs() as f32 / 1_000_000.0).clamp(0.0, 1.0);
    let obi_pos = obi_ppm >= 0;

    let render_row = |is_ask: bool, price: i64, qty: i64| {
        let ratio = (qty as f32 / max_qty as f32).clamp(0.02, 1.0);
        let fg = if is_ask { RED } else { GREEN };
        let bar_bg = if is_ask { RED_BG } else { GREEN_BG };
        div()
            .relative()
            .w_full()
            .h(px(17.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px(px(6.0))
            .text_size(px(11.0))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(relative(ratio))
                    .bg(rgb(bar_bg)),
            )
            .child(
                div()
                    .relative()
                    .text_color(rgb(fg))
                    .child(fmt_fixed(price, pdec)),
            )
            .child(
                div()
                    .relative()
                    .text_color(rgb(TEXT))
                    .child(fmt_fixed(qty, qdec)),
            )
    };

    let mut ladder = panel_card()
        .w(px(270.0))
        .h_full()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .text_size(px(11.0))
                .text_color(rgb(MUTED))
                .pb(px(3.0))
                .border_b_1()
                .border_color(rgb(BORDER))
                .child("L2 Book (15L)")
                .child("PRICE / QTY"),
        );

    let mut ask_box = div().flex_1().flex().flex_col().justify_end().gap(px(1.0));
    for lvl in &asks {
        ask_box = ask_box.child(render_row(true, lvl.price.0, lvl.qty.0));
    }
    ladder = ladder.child(ask_box);

    // Mid / Spread / Microprice / Top-5 OBI center strip.
    ladder = ladder.child(
        div()
            .my(px(2.0))
            .p(px(6.0))
            .rounded(px(5.0))
            .bg(rgb(CARD))
            .border_1()
            .border_color(rgb(BORDER))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .text_size(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .child(format!("Spread {spread_txt}"))
                    .child(format!("Mid×2 {mid_x2_txt}")),
            )
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .child(format!("Micro(ppm) {micro_txt}")),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .child("Top-5 OBI (ppm)")
                            .child(
                                div()
                                    .text_color(rgb(if obi_pos { GREEN } else { RED }))
                                    .child(format!("{obi_ppm:+}")),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(6.0))
                            .rounded(px(3.0))
                            .bg(rgb(0x21262d))
                            .flex()
                            .flex_row()
                            .child(
                                div().w(relative(0.5)).h_full().flex().justify_end().child(
                                    div()
                                        .h_full()
                                        .w(relative(if obi_pos { 0.0 } else { obi_frac }))
                                        .bg(rgb(RED)),
                                ),
                            )
                            .child(
                                div().w(relative(0.5)).h_full().child(
                                    div()
                                        .h_full()
                                        .w(relative(if obi_pos { obi_frac } else { 0.0 }))
                                        .bg(rgb(GREEN)),
                                ),
                            ),
                    ),
            ),
    );

    let mut bid_box = div().flex_1().flex().flex_col().justify_start().gap(px(1.0));
    for lvl in &bids {
        bid_box = bid_box.child(render_row(false, lvl.price.0, lvl.qty.0));
    }
    ladder = ladder.child(bid_box);

    // Right column: OMS + RiskGate + Stress + Tape.
    let ks_tripped = live.kill_switch.is_tripped();
    type ActionFn = Box<dyn Fn(&mut LobPlayground, &mut Context<LobPlayground>)>;
    let action_btn = |id: &'static str,
                      label: &'static str,
                      bg_hex: u32,
                      fg_hex: u32,
                      on_hit: ActionFn| {
        div()
            .id(id)
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(5.0))
            .cursor_pointer()
            .bg(rgb(bg_hex))
            .border_1()
            .border_color(rgb(fg_hex))
            .text_size(px(11.0))
            .text_color(rgb(fg_hex))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                on_hit(this, cx);
                cx.notify();
            }))
            .child(label)
    };

    let mut qty_row = div().flex().flex_row().items_center().gap(px(6.0)).child(
        div()
            .text_size(px(11.0))
            .text_color(rgb(MUTED))
            .child("Qty:"),
    );
    for (id, qty) in [("q-100", 100i64), ("q-500", 500), ("q-1000", 1_000), ("q-2500", 2_500)] {
        let sel = live.order_qty_lots == qty;
        qty_row = qty_row.child(
            div()
                .id(id)
                .px(px(7.0))
                .py(px(3.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .bg(rgb(if sel { 0x1f3147 } else { CARD }))
                .border_1()
                .border_color(rgb(if sel { ACCENT } else { BORDER }))
                .text_size(px(11.0))
                .text_color(rgb(if sel { ACCENT } else { MUTED }))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.state.live.order_qty_lots = qty;
                    cx.notify();
                }))
                .child(fmt_fixed(qty, qdec)),
        );
    }

    let mut off_row = div().flex().flex_row().items_center().gap(px(6.0)).child(
        div()
            .text_size(px(11.0))
            .text_color(rgb(MUTED))
            .child("Tick off:"),
    );
    for (id, off) in [("o-m2", -2i64), ("o-m1", -1), ("o-0", 0), ("o-p1", 1), ("o-p2", 2)] {
        let sel = live.price_offset_ticks == off;
        off_row = off_row.child(
            div()
                .id(id)
                .px(px(7.0))
                .py(px(3.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .bg(rgb(if sel { 0x1f3147 } else { CARD }))
                .border_1()
                .border_color(rgb(if sel { ACCENT } else { BORDER }))
                .text_size(px(11.0))
                .text_color(rgb(if sel { ACCENT } else { MUTED }))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.state.live.price_offset_ticks = off;
                    cx.notify();
                }))
                .child(format!("{off:+}")),
        );
    }

    let mut order_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(action_btn(
            "btn-bid",
            "Submit Bid",
            GREEN_BG,
            GREEN,
            Box::new(|this, _| this.state.live.submit_paper_order(Side::Bid, browser_now_ns())),
        ))
        .child(action_btn(
            "btn-ask",
            "Submit Ask",
            RED_BG,
            RED,
            Box::new(|this, _| this.state.live.submit_paper_order(Side::Ask, browser_now_ns())),
        ))
        .child(action_btn(
            "btn-cancel-all",
            "Cancel All",
            CARD,
            TEXT,
            Box::new(|this, _| this.state.live.cancel_all_active()),
        ));

    if live.venue == VenueChoice::OfflineDemo {
        order_row = order_row.child(action_btn(
            "btn-gap",
            "Inject pu Gap",
            0x2c2210,
            AMBER,
            Box::new(|this, _| this.state.live.inject_demo_gap()),
        ));
    }

    let stress_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap(px(6.0))
        .child(action_btn(
            "s-ff",
            "FatFingerCollar",
            CARD,
            AMBER,
            Box::new(|this, _| this.state.live.stress_fat_finger(browser_now_ns())),
        ))
        .child(action_btn(
            "s-stp",
            "SelfTradePrevention",
            CARD,
            AMBER,
            Box::new(|this, _| this.state.live.stress_self_trade(browser_now_ns())),
        ))
        .child(action_btn(
            "s-pos",
            "MaxPositionExceeded",
            CARD,
            AMBER,
            Box::new(|this, _| this.state.live.stress_max_position(browser_now_ns())),
        ))
        .child(action_btn(
            "s-rl",
            "RateLimitExceeded",
            CARD,
            AMBER,
            Box::new(|this, _| this.state.live.stress_rate_limit(browser_now_ns())),
        ));

    let ks_btn = div()
        .id("btn-ks")
        .px(px(12.0))
        .py(px(6.0))
        .rounded(px(5.0))
        .cursor_pointer()
        .bg(rgb(if ks_tripped { RED } else { CARD }))
        .border_1()
        .border_color(rgb(RED))
        .text_size(px(12.0))
        .text_color(rgb(if ks_tripped { 0x0b0f14 } else { RED }))
        .on_click(cx.listener(|this, _ev, _window, cx| {
            this.state.live.toggle_kill_switch();
            cx.notify();
        }))
        .child(if ks_tripped {
            "KillSwitch: TRIPPED (Click to Reset)"
        } else {
            "KillSwitch: ARMED (Click to Halt)"
        });

    let metrics_strip = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .justify_between()
        .gap(px(6.0))
        .p(px(7.0))
        .rounded(px(5.0))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
        .text_size(px(10.0))
        .child(format!("Pos {}", live.oms.net_position()))
        .child(format!("Bid {}", live.oms.open_bid_qty()))
        .child(format!("Ask {}", live.oms.open_ask_qty()))
        .child(format!("Act {}", live.oms.active_count()))
        .child(format!("Trd {}", live.trades_seen));

    let mut tape_box = div()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .text_size(px(11.0));
    if let Some(err) = &live.last_error {
        tape_box = tape_box.child(div().text_color(rgb(RED)).child(format!("NET: {err}")));
    }
    for entry in live.tape.iter().take(14) {
        let color = match entry.kind {
            TapeKind::Info => MUTED,
            TapeKind::Order => ACCENT,
            TapeKind::Fill => GREEN,
            TapeKind::RiskReject => RED,
            TapeKind::Resync => AMBER,
        };
        tape_box = tape_box.child(div().text_color(rgb(color)).child(entry.text.clone()));
    }

    let right_col = div()
        .w(px(330.0))
        .h_full()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            panel_card()
                .flex()
                .flex_col()
                .gap(px(7.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(TEXT))
                                .child("Pre-Trade Risk Gate & Paper OMS"),
                        )
                        .child(pill(
                            "max_pos=10k · collar=100bps · rl=10/s b5",
                            rgb(MUTED),
                            rgb(CARD),
                            rgb(BORDER),
                        )),
                )
                .child(qty_row)
                .child(off_row)
                .child(order_row)
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(MUTED))
                        .child("One-click RiskGate stress triggers:"),
                )
                .child(stress_row)
                .child(ks_btn)
                .child(metrics_strip),
        )
        .child(
            panel_card()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(MUTED))
                        .pb(px(4.0))
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .child("Order / Risk Reject / Sync Event Tape"),
                )
                .child(tape_box),
        );

    let (asks_for_chart, bids_for_chart) = view.state.ladder_snapshot();
    let left_col = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(charts::render_mini_candles(&live.candles, pdec, cx))
        .child(
            div()
                .w_full()
                .h(px(240.0))
                .flex()
                .flex_row()
                .gap(px(10.0))
                .child(charts::render_cumulative_depth(
                    &asks_for_chart,
                    &bids_for_chart,
                    pdec,
                    qdec,
                ))
                .child(charts::render_sparkline(&live.sparkline, pdec)),
        );

    let mut tns_rows = div().flex().flex_col().gap(px(1.0)).text_size(px(10.0));
    if live.recent_trades.is_empty() {
        tns_rows = tns_rows.child(div().text_color(rgb(MUTED)).child("waiting for trades..."));
    } else {
        for t in live.recent_trades.iter().take(11) {
            let fg = if t.side == Side::Bid { GREEN } else { RED };
            let tag = if t.side == Side::Bid { "BUY" } else { "SELL" };
            tns_rows = tns_rows.child(
                div()
                    .w_full()
                    .h(px(15.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(4.0))
                    .child(div().text_color(rgb(fg)).child(fmt_fixed(t.price, pdec)))
                    .child(div().text_color(rgb(TEXT)).child(fmt_fixed(t.qty, qdec)))
                    .child(div().w(px(34.0)).text_color(rgb(fg)).child(tag)),
            );
        }
    }

    let mid_col = div()
        .w(px(270.0))
        .h_full()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(ladder.flex_1().min_h_0())
        .child(
            panel_card()
                .w_full()
                .h(px(240.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .text_size(px(11.0))
                        .text_color(rgb(MUTED))
                        .pb(px(3.0))
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .child("Time & Sales")
                        .child("PX / QTY / SIDE"),
                )
                .child(tns_rows),
        );

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_row()
        .gap(px(10.0))
        .child(left_col)
        .child(mid_col)
        .child(right_col)
}
