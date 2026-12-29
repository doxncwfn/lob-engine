use super::lerp_toward;
use crate::ChartAnimState;
use crate::LobPlayground;
use crate::state::{cumulative_depth, fmt_fixed};
use crate::views::{ACCENT, BORDER, CARD, GREEN, MUTED, RED, TEXT, panel_card};
use gpui::{
    Context, IntoElement, PathBuilder, Window, canvas, div, point, prelude::*, px, rgb, rgba,
};
use lob_book::BookLevel;

#[allow(clippy::too_many_arguments)]
pub fn render_cumulative_depth(
    asks: &[BookLevel],
    bids: &[BookLevel],
    mid_x2: Option<i64>,
    pdec: u8,
    qdec: u8,
    anim: &mut ChartAnimState,
    window: &mut Window,
    cx: &mut Context<LobPlayground>,
) -> impl IntoElement {
    let (bid_curve, ask_curve) = cumulative_depth(asks, bids);
    let max_cum = bid_curve
        .last()
        .map(|x| x.1)
        .unwrap_or(1)
        .max(ask_curve.last().map(|x| x.1).unwrap_or(1))
        .max(1);
    let bid_wall_px = bids.iter().max_by_key(|l| l.qty.0).map(|l| l.price.0);
    let ask_wall_px = asks.iter().max_by_key(|l| l.qty.0).map(|l| l.price.0);

    let mut needs_anim = false;
    let bid_len = bid_curve.len().min(15);
    let ask_len = ask_curve.len().min(15);
    for i in 0..15 {
        let target_b = if i < bid_len {
            (bid_curve[bid_len - 1 - i].1 as f32 / max_cum as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        needs_anim |= lerp_toward(&mut anim.depth_bid_fracs[i], target_b, 0.22, 0.002);
        let target_a = if i < ask_len {
            (ask_curve[i].1 as f32 / max_cum as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        needs_anim |= lerp_toward(&mut anim.depth_ask_fracs[i], target_a, 0.22, 0.002);
    }
    if needs_anim {
        window.request_animation_frame();
    }

    let bid_fracs = anim.depth_bid_fracs;
    let ask_fracs = anim.depth_ask_fracs;
    let bid_wall_slot = bid_wall_px.and_then(|wp| {
        bid_curve
            .iter()
            .take(bid_len)
            .rev()
            .position(|&(p, _)| p == wp)
            .map(|p| (15 - bid_len) + p)
    });
    let ask_wall_slot = ask_wall_px.and_then(|wp| ask_curve.iter().take(ask_len).position(|&(p, _)| p == wp));

    let hover_txt = match anim.depth_hover {
        Some((true, slot)) if bid_len > 0 => {
            let offset = 15 - bid_len;
            if slot >= offset {
                let idx = bid_len - 1 - (slot - offset);
                let (px_v, cum_q) = bid_curve[idx];
                let bps = mid_x2
                    .filter(|&m| m > 0)
                    .map(|m| {
                        let d = (i128::from(px_v) * 2 - i128::from(m)) * 10_000 / i128::from(m);
                        format!("{:+.1}bp", d as f32 * 0.1)
                    })
                    .unwrap_or_else(|| "-".to_owned());
                format!("B {} · {} · {bps}", fmt_fixed(px_v, pdec), fmt_fixed(cum_q, qdec))
            } else {
                format!("max {}", fmt_fixed(max_cum, qdec))
            }
        }
        Some((false, slot)) if slot < ask_len => {
            let (px_v, cum_q) = ask_curve[slot];
            let bps = mid_x2
                .filter(|&m| m > 0)
                .map(|m| {
                    let d = (i128::from(px_v) * 2 - i128::from(m)) * 10_000 / i128::from(m);
                    format!("{:+.1}bp", d as f32 * 0.1)
                })
                .unwrap_or_else(|| "-".to_owned());
            format!("A {} · {} · {bps}", fmt_fixed(px_v, pdec), fmt_fixed(cum_q, qdec))
        }
        _ => format!("max {}", fmt_fixed(max_cum, qdec)),
    };

    let mut hover_cols = div()
        .id("depth-hover-layer")
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right_0()
        .flex()
        .flex_row()
        .on_hover(cx.listener(|this, &hovered, _w, cx| {
            if !hovered && this.chart_anim.depth_hover.is_some() {
                this.chart_anim.depth_hover = None;
                cx.notify();
            }
        }));
    for i in 0..15 {
        hover_cols = hover_cols.child(
            div()
                .id(("depth-b", i))
                .flex_1()
                .h_full()
                .on_hover(cx.listener(move |this, &hovered, _w, cx| {
                    if hovered && this.chart_anim.depth_hover != Some((true, i)) {
                        this.chart_anim.depth_hover = Some((true, i));
                        cx.notify();
                    }
                })),
        );
    }
    for i in 0..15 {
        hover_cols = hover_cols.child(
            div()
                .id(("depth-a", i))
                .flex_1()
                .h_full()
                .on_hover(cx.listener(move |this, &hovered, _w, cx| {
                    if hovered && this.chart_anim.depth_hover != Some((false, i)) {
                        this.chart_anim.depth_hover = Some((false, i));
                        cx.notify();
                    }
                })),
        );
    }

    let bid_start = bid_curve.last().map(|x| fmt_fixed(x.0, pdec)).unwrap_or_else(|| "-".to_owned());
    let mid_lbl = mid_x2
        .map(|m| fmt_fixed(m / 2, pdec))
        .unwrap_or_else(|| "-".to_owned());
    let ask_end = ask_curve.last().map(|x| fmt_fixed(x.0, pdec)).unwrap_or_else(|| "-".to_owned());

    let hover_side_slot = anim.depth_hover;
    let depth_canvas = canvas(
        move |_b, _w, _cx| (),
        move |bounds, _s, window, _cx| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);
            let half_w = w * 0.5;
            let step_w = half_w / 15.0;
            let base_y = y0 + h;

            // Horizontal subtle gridlines
            for i in 1..4 {
                let gy = y0 + (i as f32 / 4.0) * h;
                let mut gb = PathBuilder::stroke(px(1.0));
                gb.move_to(point(px(x0), px(gy)));
                gb.line_to(point(px(x0 + w), px(gy)));
                if let Ok(path) = gb.build() {
                    window.paint_path(path, rgba(0x252d3866));
                }
            }

            // Bid stepped filled area (slots 0..15, far bid left -> best bid center)
            let mut bfill = PathBuilder::fill();
            let mut bstroke = PathBuilder::stroke(px(1.8));
            let b_offset = 15usize.saturating_sub(bid_len);
            bfill.move_to(point(px(x0), px(base_y)));
            let mut started = false;
            for i in 0..15 {
                let frac = if i >= b_offset {
                    bid_fracs[i - b_offset]
                } else {
                    0.0
                };
                let lx = x0 + i as f32 * step_w;
                let rx = lx + step_w;
                let sy = base_y - frac * (h - 6.0);
                bfill.line_to(point(px(lx), px(sy)));
                bfill.line_to(point(px(rx), px(sy)));
                if !started {
                    bstroke.move_to(point(px(lx), px(sy)));
                    started = true;
                } else {
                    bstroke.line_to(point(px(lx), px(sy)));
                }
                bstroke.line_to(point(px(rx), px(sy)));
            }
            bfill.line_to(point(px(x0 + half_w), px(base_y)));
            bfill.close();
            if let Ok(path) = bfill.build() {
                window.paint_path(path, rgba(0x3fb95040));
            }
            if let Ok(path) = bstroke.build() {
                window.paint_path(path, rgb(GREEN));
            }

            // Ask stepped filled area (slots 0..15, best ask center -> far ask right)
            let mut afill = PathBuilder::fill();
            let mut astroke = PathBuilder::stroke(px(1.8));
            let ax0 = x0 + half_w;
            afill.move_to(point(px(ax0), px(base_y)));
            for (i, &frac) in ask_fracs.iter().enumerate() {
                let lx = ax0 + i as f32 * step_w;
                let rx = lx + step_w;
                let sy = base_y - frac * (h - 6.0);
                afill.line_to(point(px(lx), px(sy)));
                afill.line_to(point(px(rx), px(sy)));
                if i == 0 {
                    astroke.move_to(point(px(lx), px(sy)));
                } else {
                    astroke.line_to(point(px(lx), px(sy)));
                }
                astroke.line_to(point(px(rx), px(sy)));
            }
            afill.line_to(point(px(x0 + w), px(base_y)));
            afill.close();
            if let Ok(path) = afill.build() {
                window.paint_path(path, rgba(0xf8514940));
            }
            if let Ok(path) = astroke.build() {
                window.paint_path(path, rgb(RED));
            }

            // Wall markers
            if let Some(bs) = bid_wall_slot {
                let wx = x0 + (bs as f32 + 0.5) * step_w;
                let mut wb = PathBuilder::stroke(px(1.5));
                wb.move_to(point(px(wx), px(y0)));
                wb.line_to(point(px(wx), px(base_y)));
                if let Ok(path) = wb.build() {
                    window.paint_path(path, rgba(0xd29922aa));
                }
            }
            if let Some(ask_s) = ask_wall_slot {
                let wx = ax0 + (ask_s as f32 + 0.5) * step_w;
                let mut wb = PathBuilder::stroke(px(1.5));
                wb.move_to(point(px(wx), px(y0)));
                wb.line_to(point(px(wx), px(base_y)));
                if let Ok(path) = wb.build() {
                    window.paint_path(path, rgba(0xd29922aa));
                }
            }

            // Hover crosshair
            if let Some((is_bid, slot)) = hover_side_slot {
                let hx = if is_bid {
                    x0 + (slot as f32 + 0.5) * step_w
                } else {
                    ax0 + (slot as f32 + 0.5) * step_w
                };
                let mut hb = PathBuilder::stroke(px(1.0));
                hb.move_to(point(px(hx), px(y0)));
                hb.line_to(point(px(hx), px(base_y)));
                if let Ok(path) = hb.build() {
                    window.paint_path(path, rgba(0xe6edf399));
                }
            }
        },
    )
    .size_full();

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
                .text_size(px(11.0))
                .child(div().text_color(rgb(TEXT)).child("Depth 15L"))
                .child(
                    div()
                        .text_color(rgb(if anim.depth_hover.is_some() {
                            ACCENT
                        } else {
                            MUTED
                        }))
                        .whitespace_nowrap()
                        .child(hover_txt),
                ),
        )
        .child(
            div()
                .relative()
                .w_full()
                .flex_1()
                .min_h(px(120.0))
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded(px(4.0))
                .child(depth_canvas)
                .child(hover_cols),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .text_size(px(10.0))
                .text_color(rgb(MUTED))
                .child(div().whitespace_nowrap().child(bid_start))
                .child(div().text_color(rgb(TEXT)).whitespace_nowrap().child(mid_lbl))
                .child(div().whitespace_nowrap().child(ask_end)),
        )
}
