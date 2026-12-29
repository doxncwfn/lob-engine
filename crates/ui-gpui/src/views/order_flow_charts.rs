use crate::order_flow::{BubblePoint, FootprintBar};
use crate::views::{ACCENT, AMBER, BORDER, CARD, GREEN, MUTED, RED};
use gpui::{
    Bounds, IntoElement, PathBuilder, Pixels, Window, canvas, div, point, prelude::*, px,
    relative, rgb, rgba,
};

const BUB_BUY_FILL: u32 = 0x3fb95055;
const BUB_SELL_FILL: u32 = 0xf8514955;
const BUB_BUY_RING: u32 = 0x3fb950cc;
const BUB_SELL_RING: u32 = 0xf85149cc;
const DELTA_POS_FILL: u32 = 0x1e5c2e99;
const DELTA_NEG_FILL: u32 = 0x6b262699;

/// Paints aggregated trade-size bubbles (`sqrt(qty)` radius) directly on a `gpui::canvas`
/// layer so layout node count stays O(1) regardless of tick rate.
pub fn paint_bubbles(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    total_slots: usize,
    view_min: i128,
    span: f32,
    view_max: i128,
    bubbles: &[BubblePoint],
) {
    if bubbles.is_empty() || total_slots == 0 || span <= 0.0 {
        return;
    }
    let max_qty = bubbles.iter().map(|b| b.qty).max().unwrap_or(1).max(1) as f32;
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let slot_w = w / total_slots as f32;

    const SIDES: usize = 10;
    let _ = view_min;

    for b in bubbles {
        let cx = x0 + (b.slot as f32 + 0.5) * slot_w;
        let y_frac = ((view_max - i128::from(b.price)) as f32 / span).clamp(0.02, 0.98);
        let cy = y0 + y_frac * h;
        let r = (3.0 + (b.qty as f32 / max_qty).sqrt() * 10.0).clamp(3.0, 13.0);

        let mut fill_b = PathBuilder::fill();
        for s in 0..SIDES {
            let ang = (s as f32 / SIDES as f32) * std::f32::consts::TAU;
            let p = point(px(cx + r * ang.cos()), px(cy + r * ang.sin()));
            if s == 0 {
                fill_b.move_to(p);
            } else {
                fill_b.line_to(p);
            }
        }
        fill_b.close();
        if let Ok(path) = fill_b.build() {
            window.paint_path(
                path,
                rgba(if b.is_buy {
                    BUB_BUY_FILL
                } else {
                    BUB_SELL_FILL
                }),
            );
        }

        if b.is_outlier {
            let mut stroke_b = PathBuilder::stroke(px(1.5));
            for s in 0..=SIDES {
                let ang = (s as f32 / SIDES as f32) * std::f32::consts::TAU;
                let p = point(px(cx + r * ang.cos()), px(cy + r * ang.sin()));
                if s == 0 {
                    stroke_b.move_to(p);
                } else {
                    stroke_b.line_to(p);
                }
            }
            if let Ok(path) = stroke_b.build() {
                window.paint_path(
                    path,
                    rgba(if b.is_buy {
                        BUB_BUY_RING
                    } else {
                        BUB_SELL_RING
                    }),
                );
            }
        }
    }
}

/// Compact `h(40px)` sub-panel displaying per-bar delta histogram + continuous CVD polyline
/// painted entirely in `gpui::canvas`.
pub fn render_cvd_panel(
    cvd_series: Vec<(i64, i64)>,
    total_slots: usize,
    alpha: f32,
) -> impl IntoElement {
    let last_cvd = cvd_series.last().map(|x| x.1).unwrap_or(0);
    let cvd_color = if last_cvd >= 0 { GREEN } else { RED };
    let label = if cvd_series.is_empty() {
        "-".to_owned()
    } else {
        format!("{last_cvd:+}")
    };

    let plot = canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, _state, window, _cx| {
            if cvd_series.is_empty() || total_slots == 0 {
                return;
            }
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);
            let slot_w = w / total_slots as f32;

            // Per-bar delta histogram around mid-line.
            let max_abs_delta = cvd_series
                .iter()
                .map(|(d, _)| d.unsigned_abs())
                .max()
                .unwrap_or(1)
                .max(1) as f32;
            let mid_y = y0 + h * 0.5;
            for (idx, &(delta, _)) in cvd_series.iter().enumerate() {
                if delta == 0 {
                    continue;
                }
                let bh = (delta.unsigned_abs() as f32 / max_abs_delta) * (h * 0.42);
                let lx = x0 + idx as f32 * slot_w + 0.5;
                let rx = lx + (slot_w - 1.0).max(1.0);
                let (ty, by) = if delta > 0 {
                    (mid_y - bh, mid_y)
                } else {
                    (mid_y, mid_y + bh)
                };
                let mut b = PathBuilder::fill();
                b.move_to(point(px(lx), px(ty)));
                b.line_to(point(px(rx), px(ty)));
                b.line_to(point(px(rx), px(by)));
                b.line_to(point(px(lx), px(by)));
                b.close();
                if let Ok(path) = b.build() {
                    window.paint_path(
                        path,
                        rgba(if delta > 0 {
                            DELTA_POS_FILL
                        } else {
                            DELTA_NEG_FILL
                        }),
                    );
                }
            }

            // Continuous CVD smooth Bezier curve.
            if cvd_series.len() >= 2 && alpha > 0.01 {
                let mut min_c = i64::MAX;
                let mut max_c = i64::MIN;
                for &(_, c) in &cvd_series {
                    min_c = min_c.min(c);
                    max_c = max_c.max(c);
                }
                let span = (i128::from(max_c) - i128::from(min_c)).max(1) as f32;
                let mut pts = Vec::with_capacity(cvd_series.len());
                for (idx, &(_, c)) in cvd_series.iter().enumerate() {
                    let y_frac =
                        ((i128::from(max_c) - i128::from(c)) as f32 / span).clamp(0.08, 0.92);
                    pts.push((idx, y_frac));
                }
                crate::views::charts::paint_polyline(
                    window,
                    bounds,
                    total_slots,
                    &pts,
                    ACCENT,
                    1.5,
                    alpha,
                );
            }
        },
    )
    .absolute()
    .top_0()
    .bottom_0()
    .left_0()
    .right_0();

    div()
        .w_full()
        .h(px(64.0))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded(px(4.0))
        .flex()
        .flex_row()
        .child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(
                    div()
                        .absolute()
                        .top(relative(0.5))
                        .left_0()
                        .right_0()
                        .h(px(1.0))
                        .bg(rgb(0x232b36)),
                )
                .child(plot),
        )
        .child(
            div()
                .w(px(74.0))
                .h_full()
                .pl(px(6.0))
                .border_l_1()
                .border_color(rgb(BORDER))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .text_size(px(10.0))
                .child(div().text_color(rgb(MUTED)).child("CVD"))
                .child(div().text_color(rgb(cvd_color)).child(label)),
        )
}

#[inline]
fn fill_rect(window: &mut Window, lx: f32, ty: f32, rx: f32, by: f32, color: u32) {
    let mut b = PathBuilder::fill();
    b.move_to(point(px(lx), px(ty)));
    b.line_to(point(px(rx), px(ty)));
    b.line_to(point(px(rx), px(by)));
    b.line_to(point(px(lx), px(by)));
    b.close();
    if let Ok(path) = b.build() {
        window.paint_path(path, rgba(color));
    }
}

#[inline]
fn stroke_rect(window: &mut Window, lx: f32, ty: f32, rx: f32, by: f32, color: u32, width: f32) {
    let mut b = PathBuilder::stroke(px(width));
    b.move_to(point(px(lx), px(ty)));
    b.line_to(point(px(rx), px(ty)));
    b.line_to(point(px(rx), px(by)));
    b.line_to(point(px(lx), px(by)));
    b.line_to(point(px(lx), px(ty)));
    if let Ok(path) = b.build() {
        window.paint_path(path, rgb(color));
    }
}

/// Paints grouped-tick Footprint (Cluster) bars using batched `gpui::canvas` rectangles:
/// left half = bid (sell aggressor), right half = ask (buy aggressor), amber border = POC,
/// bright side accents = 3:1 diagonal imbalances.
pub fn paint_footprint_bars(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    total_slots: usize,
    view_max: i128,
    span: f32,
    bin_ticks: i64,
    bars: &[FootprintBar],
) {
    if bars.is_empty() || total_slots == 0 || span <= 0.0 {
        return;
    }
    let bin = bin_ticks.max(1);
    let mut max_side_vol = 1i64;
    for bar in bars {
        for c in &bar.cells {
            max_side_vol = max_side_vol.max(c.bid_vol).max(c.ask_vol);
        }
    }
    let max_v = max_side_vol as f32;
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let slot_w = w / total_slots as f32;

    for (slot, bar) in bars.iter().enumerate() {
        let lx = x0 + slot as f32 * slot_w + 1.0;
        let rx = lx + (slot_w - 2.0).max(2.0);
        let mid_x = (lx + rx) * 0.5;
        let half_w = (mid_x - lx).max(1.0);

        for cell in &bar.cells {
            let tf = ((view_max - i128::from(cell.price_bin + bin)) as f32 / span).clamp(0.0, 0.99);
            let bf = ((view_max - i128::from(cell.price_bin)) as f32 / span).clamp(0.01, 1.0);
            let ty = y0 + tf * h;
            let by = (y0 + bf * h).max(ty + 2.0);

            if cell.bid_vol > 0 {
                let frac = (cell.bid_vol as f32 / max_v).clamp(0.18, 1.0);
                let alpha = (0x28 + (frac * 0x77 as f32) as u32).min(0xaa);
                fill_rect(window, mid_x - half_w * frac, ty, mid_x, by, 0xf8514900 | alpha);
                if cell.sell_imb {
                    fill_rect(window, lx, ty, (lx + 2.0).min(mid_x), by, 0xf85149ee);
                }
            }
            if cell.ask_vol > 0 {
                let frac = (cell.ask_vol as f32 / max_v).clamp(0.18, 1.0);
                let alpha = (0x28 + (frac * 0x77 as f32) as u32).min(0xaa);
                fill_rect(window, mid_x, ty, mid_x + half_w * frac, by, 0x3fb95000 | alpha);
                if cell.buy_imb {
                    fill_rect(window, (rx - 2.0).max(mid_x), ty, rx, by, 0x3fb950ee);
                }
            }
            if cell.price_bin == bar.poc_bin {
                stroke_rect(window, lx, ty, rx, by, AMBER, 1.2);
            }
        }
    }
}

/// Compact `h(18px)` bar-delta strip directly aligned beneath Footprint bars.
pub fn render_footprint_delta_strip(bars: &[FootprintBar], total_slots: usize) -> impl IntoElement {
    let empty_slots = total_slots.saturating_sub(bars.len());
    let mut row = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_row()
        .gap(px(1.0))
        .px(px(2.0));
    let show_text = bars.len() <= 24;
    for bar in bars {
        let fg = if bar.delta >= 0 { GREEN } else { RED };
        let bg = if bar.delta >= 0 { 0x12301a } else { 0x38161a };
        let label = if show_text {
            format!("{:+}", bar.delta)
        } else {
            String::new()
        };
        row = row.child(
            div()
                .flex_1()
                .h_full()
                .bg(rgb(bg))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(8.5))
                .text_color(rgb(fg))
                .child(label),
        );
    }
    for _ in 0..empty_slots {
        row = row.child(div().flex_1().h_full());
    }
    let total_delta: i64 = bars.iter().map(|b| b.delta).sum();
    div()
        .w_full()
        .h(px(18.0))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded(px(4.0))
        .flex()
        .flex_row()
        .child(row)
        .child(
            div()
                .w(px(74.0))
                .h_full()
                .pl(px(6.0))
                .border_l_1()
                .border_color(rgb(BORDER))
                .flex()
                .items_center()
                .text_size(px(9.0))
                .text_color(rgb(if total_delta >= 0 { GREEN } else { RED }))
                .child(format!("d{total_delta:+}")),
        )
}
