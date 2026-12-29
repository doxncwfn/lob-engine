use crate::LobPlayground;
use crate::state::{fmt_bps_x100, fmt_fixed};
use crate::views::{
    ACCENT, AMBER, AMBER_BG, BORDER, CARD, GREEN, GREEN_BG, MUTED, RED, RED_BG, TEXT, panel_card,
};
use gpui::{Context, IntoElement, div, prelude::*, px, relative, rgb};
use lob_book::L2Book;
use lob_core::Side;

pub(super) fn render_dom_col(
    view: &LobPlayground,
    cx: &mut Context<LobPlayground>,
) -> impl IntoElement + use<> {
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

    let mid_x2_opt = live.book.mid_price_x2();
    let spread_txt = live
        .book
        .spread_ticks()
        .map(|s| format!("${}", fmt_fixed(s, pdec)))
        .unwrap_or_else(|| "-".to_owned());
    let spread_bps_txt = live
        .spread_bps_x100()
        .map(|b| fmt_bps_x100(b).trim_start_matches('+').to_owned())
        .unwrap_or_else(|| "-".to_owned());
    let mid_txt = mid_x2_opt
        .map(|m| format!("${}", fmt_fixed(m / 2, pdec)))
        .unwrap_or_else(|| "-".to_owned());
    let micro_diff_ticks = live.micro_minus_mid_ticks().unwrap_or(0);
    let micro_diff_bps = live.micro_minus_mid_bps_x100().unwrap_or(0);
    let micro_sign = if micro_diff_ticks >= 0 { "+" } else { "" };
    let micro_txt = format!(
        "{micro_sign}{} ({})",
        fmt_fixed(micro_diff_ticks, pdec),
        fmt_bps_x100(micro_diff_bps)
    );
    let obi_ppm = live.book.top_k_obi_ppm();
    let obi_pct = obi_ppm / 10_000;
    let obi_frac = (obi_ppm.unsigned_abs() as f32 / 1_000_000.0).clamp(0.0, 1.0);
    let obi_pos = obi_ppm >= 0;

    let vp_max = live.session_vp.max_total().max(1);
    let vp_poc = live.session_vp.poc_price();

    let render_row = |side: Side, row_idx: usize, price: i64, qty: i64, cx: &mut Context<LobPlayground>| {
        let is_ask = side == Side::Ask;
        let ratio = (qty as f32 / max_qty as f32).clamp(0.02, 1.0);
        let vp_tot = live.session_vp.total_at(price);
        let vp_ratio = (vp_tot as f32 / vp_max as f32).clamp(0.0, 1.0);
        let is_poc = vp_poc == Some(price) && vp_tot > 0;
        let own_qty = live.own_resting_qty_at(side, lob_core::Price(price));
        let pinned = live.selected_limit_price == Some(lob_core::Price(price));
        let fg = if is_ask { RED } else { GREEN };
        let bar_bg = if is_ask { RED_BG } else { GREEN_BG };
        let dom_id = if is_ask {
            ("dom-ask", row_idx)
        } else {
            ("dom-bid", row_idx)
        };
        div()
            .id(dom_id)
            .relative()
            .w_full()
            .flex_1()
            .min_h_0()
            .cursor_pointer()
            .border_1()
            .border_color(rgb(if pinned { ACCENT } else { 0x000000 }))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(4.0))
            .px(px(4.0))
            .text_size(px(10.5))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.state
                    .live
                    .select_dom_price(Some(lob_core::Price(price)));
                cx.notify();
            }))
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
                    .w(px(26.0))
                    .h(px(7.0))
                    .bg(rgb(0x161c24))
                    .child(
                        div()
                            .h_full()
                            .w(relative(vp_ratio))
                            .bg(rgb(if is_poc { AMBER } else { 0x3b4858 })),
                    ),
            )
            .child(
                div()
                    .relative()
                    .text_color(rgb(fg))
                    .whitespace_nowrap()
                    .child(fmt_fixed(price, pdec)),
            )
            .child(
                div()
                    .relative()
                    .text_color(rgb(TEXT))
                    .whitespace_nowrap()
                    .child(fmt_fixed(qty, qdec)),
            )
            .when(own_qty > 0, |d| {
                d.child(
                    div()
                        .relative()
                        .text_size(px(10.0))
                        .text_color(rgb(ACCENT))
                        .whitespace_nowrap()
                        .child(fmt_fixed(own_qty, qdec)),
                )
            })
    };

    let mut ladder = panel_card()
        .w_full()
        .flex_1()
        .min_h_0()
        .p(px(8.0))
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .text_size(px(10.5))
                .text_color(rgb(MUTED))
                .pb(px(3.0))
                .border_b_1()
                .border_color(rgb(BORDER))
                .child("DOM (15L)")
                .child("VP · PX · QTY"),
        );

    let mut ask_box = div().flex_1().min_h_0().flex().flex_col().gap(px(1.0));
    for (i, lvl) in asks.iter().enumerate() {
        ask_box = ask_box.child(render_row(Side::Ask, i, lvl.price.0, lvl.qty.0, cx));
    }
    ladder = ladder.child(ask_box);

    // Human-readable fixed-point Mid / Spread / Microprice / Top-5 OBI center strip.
    ladder = ladder.child(
        div()
            .my(px(2.0))
            .p(px(5.0))
            .rounded(px(4.0))
            .bg(rgb(CARD))
            .border_1()
            .border_color(rgb(BORDER))
            .flex()
            .flex_col()
            .gap(px(3.0))
            .text_size(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .child(div().text_color(rgb(TEXT)).child(format!("Spr {spread_txt} ({spread_bps_txt})")))
                    .child(div().text_color(rgb(ACCENT)).child(mid_txt)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .child(
                        div()
                            .text_color(rgb(if micro_diff_bps >= 0 { GREEN } else { RED }))
                            .child(format!("Mic {micro_txt}")),
                    )
                    .child(
                        div()
                            .text_color(rgb(if obi_pos { GREEN } else { RED }))
                            .child(format!("OBI {obi_pct:+}%")),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(5.0))
                    .rounded(px(2.5))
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
    );

    let mut bid_box = div().flex_1().min_h_0().flex().flex_col().gap(px(1.0));
    for (i, lvl) in bids.iter().enumerate() {
        bid_box = bid_box.child(render_row(Side::Bid, i, lvl.price.0, lvl.qty.0, cx));
    }
    ladder = ladder.child(bid_box);

    // Time & Sales (fills panel height, highlights >= p95 large prints).
    let p95_qty = live.p95_recent_trade_qty();
    let mut tns_rows = div()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .gap(px(1.0))
        .text_size(px(10.0));
    if live.recent_trades.is_empty() {
        tns_rows = tns_rows.child(div().text_color(rgb(MUTED)).child("waiting for trades..."));
    } else {
        for t in live.recent_trades.iter().take(24) {
            let is_large = t.qty >= p95_qty;
            let fg = if t.side == Side::Bid { GREEN } else { RED };
            let tag = if t.side == Side::Bid { "B" } else { "S" };
            tns_rows = tns_rows.child(
                div()
                    .w_full()
                    .h(px(15.0))
                    .rounded(px(2.0))
                    .when(is_large, |d| d.bg(rgb(AMBER_BG)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(4.0))
                    .child(div().text_color(rgb(if is_large { AMBER } else { fg })).child(fmt_fixed(t.price, pdec)))
                    .child(div().text_color(rgb(if is_large { AMBER } else { TEXT })).child(fmt_fixed(t.qty, qdec)))
                    .child(div().w(px(14.0)).text_color(rgb(fg)).child(tag)),
            );
        }
    }

    div()
        .w(px(252.0))
        .h_full()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(ladder)
        .child(
            panel_card()
                .w_full()
                .h(px(240.0))
                .p(px(8.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .text_size(px(10.5))
                        .text_color(rgb(MUTED))
                        .pb(px(3.0))
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .child("Time & Sales")
                        .child("PX / QTY"),
                )
                .child(tns_rows),
        )
}
