use super::{lerp_toward, paint_polyline};
use crate::ChartAnimState;
use crate::state::{SparkSample, fmt_fixed};
use crate::views::{ACCENT, AMBER, BORDER, CARD, GREEN, MUTED, RED, panel_card};
use gpui::{IntoElement, PathBuilder, Window, canvas, div, point, prelude::*, px, rgb, rgba};
use std::collections::VecDeque;

///    with translucent pressure fill (top) and lerped signed `Top-5 OBI` bars (bottom).
pub fn render_sparkline(
    samples: &VecDeque<SparkSample>,
    pdec: u8,
    anim: &mut ChartAnimState,
    window: &mut Window,
) -> impl IntoElement {
    let mut min_p = i64::MAX;
    let mut max_p = i64::MIN;
    for s in samples {
        let mid_ppm = s.mid_x2.saturating_mul(500_000);
        min_p = min_p.min(mid_ppm).min(s.micro_ppm);
        max_p = max_p.max(mid_ppm).max(s.micro_ppm);
    }
    let span = (i128::from(max_p) - i128::from(min_p)).max(1) as f32;

    let mut mid_pts = Vec::with_capacity(samples.len());
    let mut mic_pts = Vec::with_capacity(samples.len());
    let mut needs_anim = false;
    anim.spark_obi_fracs.resize(samples.len(), 0.0);
    for (i, s) in samples.iter().enumerate() {
        let mid_ppm = s.mid_x2.saturating_mul(500_000);
        let mid_y = 1.0 - ((i128::from(mid_ppm) - i128::from(min_p)) as f32 / span).clamp(0.06, 0.94);
        let mic_y =
            1.0 - ((i128::from(s.micro_ppm) - i128::from(min_p)) as f32 / span).clamp(0.06, 0.94);
        mid_pts.push((i, mid_y));
        mic_pts.push((i, mic_y));

        let target_obi = (s.obi_ppm as f32 / 1_000_000.0).clamp(-1.0, 1.0);
        needs_anim |= lerp_toward(&mut anim.spark_obi_fracs[i], target_obi, 0.22, 0.005);
    }
    if needs_anim {
        window.request_animation_frame();
    }
    let obi_vals = anim.spark_obi_fracs.clone();
    let total_slots = samples.len().max(2);

    let line_canvas = canvas(
        move |_b, _w, _cx| (),
        move |bounds, _s, window, _cx| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);
            let slot_w = w / total_slots as f32;

            for i in 1..4 {
                let gy = y0 + (i as f32 / 4.0) * h;
                let mut gb = PathBuilder::stroke(px(1.0));
                gb.move_to(point(px(x0), px(gy)));
                gb.line_to(point(px(x0 + w), px(gy)));
                if let Ok(path) = gb.build() {
                    window.paint_path(path, rgba(0x252d3866));
                }
            }

            // Translucent pressure fill between microprice & mid (green micro > mid, red micro < mid)
            if mid_pts.len() >= 2 {
                for i in 0..(mid_pts.len() - 1) {
                    let x_a = x0 + (i as f32 + 0.5) * slot_w;
                    let x_b = x0 + ((i + 1) as f32 + 0.5) * slot_w;
                    let ym0 = y0 + mid_pts[i].1 * h;
                    let ym1 = y0 + mid_pts[i + 1].1 * h;
                    let yc0 = y0 + mic_pts[i].1 * h;
                    let yc1 = y0 + mic_pts[i + 1].1 * h;
                    let bull = (ym0 - yc0) + (ym1 - yc1) >= 0.0;
                    let mut fb = PathBuilder::fill();
                    fb.move_to(point(px(x_a), px(ym0)));
                    fb.line_to(point(px(x_b), px(ym1)));
                    fb.line_to(point(px(x_b), px(yc1)));
                    fb.line_to(point(px(x_a), px(yc0)));
                    fb.close();
                    if let Ok(path) = fb.build() {
                        window.paint_path(
                            path,
                            rgba(if bull { 0x3fb95036 } else { 0xf8514936 }),
                        );
                    }
                }
                paint_polyline(window, bounds, total_slots, &mid_pts, ACCENT, 1.6, 1.0);
                paint_polyline(window, bounds, total_slots, &mic_pts, AMBER, 1.6, 1.0);
            }
        },
    )
    .size_full();

    let obi_canvas = canvas(
        move |_b, _w, _cx| (),
        move |bounds, _s, window, _cx| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);
            let mid_y = y0 + h * 0.5;
            let slot_w = w / total_slots as f32;

            let mut zb = PathBuilder::stroke(px(1.0));
            zb.move_to(point(px(x0), px(mid_y)));
            zb.line_to(point(px(x0 + w), px(mid_y)));
            if let Ok(path) = zb.build() {
                window.paint_path(path, rgba(0x30363daa));
            }

            for (i, &val) in obi_vals.iter().enumerate() {
                if val.abs() < 0.01 {
                    continue;
                }
                let bh = val.abs() * (h * 0.46);
                let lx = x0 + i as f32 * slot_w + 0.5;
                let rx = lx + (slot_w - 1.0).max(1.0);
                let (ty, by, col) = if val >= 0.0 {
                    (mid_y - bh, mid_y, GREEN)
                } else {
                    (mid_y, mid_y + bh, RED)
                };
                let mut fb = PathBuilder::fill();
                fb.move_to(point(px(lx), px(ty)));
                fb.line_to(point(px(rx), px(ty)));
                fb.line_to(point(px(rx), px(by)));
                fb.line_to(point(px(lx), px(by)));
                fb.close();
                if let Ok(path) = fb.build() {
                    window.paint_path(path, rgb(col));
                }
            }
        },
    )
    .size_full();

    let range_txt = if samples.is_empty() {
        "-".to_owned()
    } else {
        format!(
            "{}..{}",
            fmt_fixed(min_p / 1_000_000, pdec),
            fmt_fixed(max_p / 1_000_000, pdec)
        )
    };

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
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(div().text_color(rgb(ACCENT)).child("Mid"))
                        .child(div().text_color(rgb(AMBER)).child("Micro"))
                        .child(div().text_color(rgb(MUTED)).child("+ OBI")),
                )
                .child(div().text_color(rgb(MUTED)).child(range_txt)),
        )
        .child(
            div()
                .w_full()
                .flex_1()
                .min_h(px(76.0))
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded(px(4.0))
                .child(line_canvas),
        )
        .child(
            div()
                .w_full()
                .h(px(42.0))
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded(px(4.0))
                .child(obi_canvas),
        )
}
