pub mod candles;
pub mod depth;
pub mod sparkline;

pub use candles::render_mini_candles;
pub use depth::render_cumulative_depth;
pub use sparkline::render_sparkline;

use gpui::{Bounds, PathBuilder, Pixels, Window, point, px, rgba};

pub(super) const GRID_COLOR: u32 = 0x1c232d;
pub(super) const VWAP_COLOR: u32 = 0xbc8cff;
pub(super) const SMA_COLOR: u32 = 0xe3b341;
pub(super) const EMA_COLOR: u32 = 0x39c5cf;
pub(super) const BB_COLOR: u32 = 0x58a6ff;
pub(super) const ICHI_TENKAN_COLOR: u32 = 0x4ea8de;
pub(super) const ICHI_KIJUN_COLOR: u32 = 0xf0883e;
pub(super) const ICHI_SPAN_A_STROKE: u32 = 0x2ea043;
pub(super) const ICHI_SPAN_B_STROKE: u32 = 0xd24b4b;
pub(super) const ICHI_CLOUD_BULL_A: u32 = 0x1e6b3a58;
pub(super) const ICHI_CLOUD_BEAR_A: u32 = 0x8a2c3258;

#[inline]
pub(super) fn with_alpha(rgb_hex: u32, alpha_01: f32) -> u32 {
    let a = (alpha_01.clamp(0.0, 1.0) * 255.0).round() as u32;
    (rgb_hex << 8) | a
}

#[inline]
pub(super) fn scale_rgba_alpha(rgba_hex: u32, alpha_01: f32) -> u32 {
    let base_a = (rgba_hex & 0xff) as f32;
    let a = (base_a * alpha_01.clamp(0.0, 1.0)).round() as u32;
    (rgba_hex & 0xffff_ff00) | a.min(255)
}

#[inline]
pub(super) fn lerp_toward(curr: &mut f32, target: f32, factor: f32, eps: f32) -> bool {
    let diff = target - *curr;
    if diff.abs() <= eps {
        *curr = target;
        false
    } else {
        *curr += diff * factor;
        true
    }
}

/// Paint a smooth Catmull-Rom cubic Bezier spline across a fixed-slot chart area.
pub(crate) fn paint_polyline(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    total_slots: usize,
    pts: &[(usize, f32)],
    color: u32,
    width: f32,
    alpha: f32,
) {
    if pts.len() < 2 || total_slots == 0 || alpha <= 0.01 {
        return;
    }
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let slot_w = w / total_slots as f32;
    const TENSION: f32 = 0.25;

    let to_xy = |(idx, y_frac): (usize, f32)| -> (f32, f32) {
        (
            x0 + (idx as f32 + 0.5) * slot_w,
            y0 + y_frac.clamp(0.0, 1.0) * h,
        )
    };

    let mut builder = PathBuilder::stroke(px(width));
    let mut run_start = 0usize;
    while run_start < pts.len() {
        let mut run_end = run_start + 1;
        while run_end < pts.len() && pts[run_end].0 == pts[run_end - 1].0 + 1 {
            run_end += 1;
        }
        let run = &pts[run_start..run_end];
        if run.len() >= 2 {
            let p_start = to_xy(run[0]);
            builder.move_to(point(px(p_start.0), px(p_start.1)));
            for i in 0..(run.len() - 1) {
                let p0 = to_xy(run[i.saturating_sub(1)]);
                let p1 = to_xy(run[i]);
                let p2 = to_xy(run[i + 1]);
                let p3 = to_xy(run[(i + 2).min(run.len() - 1)]);
                let c1x = p1.0 + (p2.0 - p0.0) * TENSION;
                let c1y = (p1.1 + (p2.1 - p0.1) * TENSION).clamp(y0, y0 + h);
                let c2x = p2.0 - (p3.0 - p1.0) * TENSION;
                let c2y = (p2.1 - (p3.1 - p1.1) * TENSION).clamp(y0, y0 + h);
                builder.cubic_bezier_to(
                    point(px(p2.0), px(p2.1)),
                    point(px(c1x), px(c1y)),
                    point(px(c2x), px(c2y)),
                );
            }
        }
        run_start = run_end;
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, rgba(with_alpha(color, alpha)));
    }
}
