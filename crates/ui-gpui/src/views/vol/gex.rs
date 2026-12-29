use super::fmt_strike_k;
use crate::LobPlayground;
use crate::views::{ACCENT, AMBER, BORDER, CARD, GREEN, MUTED, RED, TEXT, panel_card};
use crate::vol_state::VolLabState;
use gpui::{Context, IntoElement, div, prelude::*, px, relative, rgb, rgba};

pub(super) fn render_gex_panel(
    v: &VolLabState,
    cx: &mut Context<LobPlayground>,
) -> impl IntoElement {
    let surf = &v.surface;
    // 5. GEX Profile Panel with Split | Net toggle, Strike Labels, CW/PW $M & SPOT/FLIP tags
    let gex_net_mode = v.gex_net_mode;
    let gex_bars = surf.gex.by_strike.clone();
    let gex_flip = surf.gex.gamma_flip;
    let gex_cw = surf.gex.call_wall;
    let gex_pw = surf.gex.put_wall;
    let gex_spot = surf.spot;
    let net_gex_m = surf.gex.total_net_gex / 1_000_000.0;

    let min_k = gex_bars.first().map(|b| b.strike).unwrap_or(gex_spot);
    let max_k = gex_bars.last().map(|b| b.strike).unwrap_or(gex_spot);
    let k_span = (max_k - min_k).max(1.0);
    let spot_y_frac = (1.0 - ((gex_spot - min_k) / k_span).clamp(0.03, 0.97)) as f32;
    let flip_y_frac = gex_flip.map(|fl| (1.0 - ((fl - min_k) / k_span).clamp(0.03, 0.97)) as f32);

    let max_abs_gex = gex_bars
        .iter()
        .map(|b| {
            if gex_net_mode {
                b.net_gex.abs()
            } else {
                b.call_gex.abs().max(b.put_gex.abs())
            }
        })
        .fold(1.0f64, f64::max) as f32;

    let mut gex_rows = div()
        .relative()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col();

    for bar in gex_bars.iter().rev() {
        let is_cw = gex_cw
            .map(|c| (c - bar.strike).abs() < 1.0)
            .unwrap_or(false);
        let is_pw = gex_pw
            .map(|p| (p - bar.strike).abs() < 1.0)
            .unwrap_or(false);
        let (pw_frac, cw_frac) = if gex_net_mode {
            let frac = (bar.net_gex.abs() as f32 / max_abs_gex).clamp(0.0, 1.0);
            if bar.net_gex >= 0.0 {
                (0.0, frac)
            } else {
                (frac, 0.0)
            }
        } else {
            (
                (bar.put_gex.abs() as f32 / max_abs_gex).clamp(0.0, 1.0),
                (bar.call_gex as f32 / max_abs_gex).clamp(0.0, 1.0),
            )
        };
        let pw_val_m = if gex_net_mode {
            bar.net_gex / 1_000_000.0
        } else {
            bar.put_gex / 1_000_000.0
        };
        let cw_val_m = if gex_net_mode {
            bar.net_gex / 1_000_000.0
        } else {
            bar.call_gex / 1_000_000.0
        };

        gex_rows = gex_rows.child(
            div()
                .w_full()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .w(px(42.0))
                        .pr(px(2.0))
                        .flex()
                        .justify_end()
                        .text_size(px(8.5))
                        .text_color(rgb(if is_cw {
                            GREEN
                        } else if is_pw {
                            RED
                        } else {
                            MUTED
                        }))
                        .whitespace_nowrap()
                        .child(fmt_strike_k(bar.strike)),
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .h_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .child(
                            div()
                                .relative()
                                .w(relative(0.5))
                                .h_full()
                                .flex()
                                .flex_row()
                                .justify_end()
                                .items_center()
                                .border_r_1()
                                .border_color(rgb(BORDER))
                                .child(
                                    div()
                                        .w(relative(pw_frac))
                                        .h(relative(0.72))
                                        .bg(rgba(if is_pw { 0xf85149ee } else { 0xf8514977 })),
                                )
                                .when(is_pw && (!gex_net_mode || bar.net_gex < 0.0), |d| {
                                    d.child(
                                        div()
                                            .absolute()
                                            .left(px(3.0))
                                            .text_size(px(8.5))
                                            .text_color(rgb(TEXT))
                                            .whitespace_nowrap()
                                            .child(format!("PW {pw_val_m:.1}M")),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .relative()
                                .w(relative(0.5))
                                .h_full()
                                .flex()
                                .flex_row()
                                .justify_start()
                                .items_center()
                                .child(
                                    div()
                                        .w(relative(cw_frac))
                                        .h(relative(0.72))
                                        .bg(rgba(if is_cw { 0x3fb950ee } else { 0x3fb95077 })),
                                )
                                .when(is_cw && (!gex_net_mode || bar.net_gex >= 0.0), |d| {
                                    d.child(
                                        div()
                                            .absolute()
                                            .right(px(3.0))
                                            .text_size(px(8.5))
                                            .text_color(rgb(TEXT))
                                            .whitespace_nowrap()
                                            .child(format!("CW {cw_val_m:+.1}M")),
                                    )
                                }),
                        ),
                ),
        );
    }

    gex_rows = gex_rows.child(
        div()
            .absolute()
            .top(relative(spot_y_frac))
            .left(px(46.0))
            .right_0()
            .h(px(1.5))
            .bg(rgb(ACCENT))
            .child(
                div()
                    .absolute()
                    .top(px(-10.0))
                    .right(px(4.0))
                    .px(px(4.0))
                    .rounded(px(2.0))
                    .bg(rgb(ACCENT))
                    .text_size(px(8.0))
                    .text_color(rgb(0x0b0f14))
                    .whitespace_nowrap()
                    .child(format!("SPOT {}", fmt_strike_k(gex_spot))),
            ),
    );
    if let (Some(fl), Some(fy)) = (gex_flip, flip_y_frac) {
        gex_rows = gex_rows.child(
            div()
                .absolute()
                .top(relative(fy))
                .left(px(46.0))
                .right_0()
                .h(px(1.5))
                .bg(rgb(AMBER))
                .child(
                    div()
                        .absolute()
                        .top(px(-10.0))
                        .left(px(4.0))
                        .px(px(4.0))
                        .rounded(px(2.0))
                        .bg(rgb(AMBER))
                        .text_size(px(8.0))
                        .text_color(rgb(0x0b0f14))
                        .whitespace_nowrap()
                        .child(format!("FLIP {}", fmt_strike_k(fl))),
                ),
        );
    }

    panel_card()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .text_size(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(div().text_color(rgb(TEXT)).child("Dealer GEX"))
                        .child(
                            div()
                                .id("gex-mode-split")
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .bg(rgb(if !gex_net_mode { 0x1f3147 } else { CARD }))
                                .border_1()
                                .border_color(rgb(if !gex_net_mode { ACCENT } else { BORDER }))
                                .text_size(px(9.0))
                                .text_color(rgb(if !gex_net_mode { ACCENT } else { MUTED }))
                                .on_click(cx.listener(|this, _ev, _w, cx| {
                                    this.state.vol_lab.gex_net_mode = false;
                                    cx.notify();
                                }))
                                .child("Split"),
                        )
                        .child(
                            div()
                                .id("gex-mode-net")
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .bg(rgb(if gex_net_mode { 0x1f3147 } else { CARD }))
                                .border_1()
                                .border_color(rgb(if gex_net_mode { ACCENT } else { BORDER }))
                                .text_size(px(9.0))
                                .text_color(rgb(if gex_net_mode { ACCENT } else { MUTED }))
                                .on_click(cx.listener(|this, _ev, _w, cx| {
                                    this.state.vol_lab.gex_net_mode = true;
                                    cx.notify();
                                }))
                                .child("Net"),
                        ),
                )
                .child(
                    div()
                        .text_color(rgb(if net_gex_m >= 0.0 { GREEN } else { RED }))
                        .child(format!("Net {net_gex_m:+.2}M$/1%")),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded(px(4.0))
                .p(px(3.0))
                .flex()
                .flex_col()
                .child(gex_rows),
        )
}
