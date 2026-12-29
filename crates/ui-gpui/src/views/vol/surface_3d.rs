use super::heatmap::{HM_COLS, HM_K_COLS, HM_ROWS};
use super::iv_thermal_rgba;
use crate::LobPlayground;
use crate::views::{ACCENT, AMBER, BORDER, CARD, MUTED, TEXT, panel_card};
use crate::vol_state::VolLabState;
use gpui::{
    Context, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder,
    Window, canvas, div, point, prelude::*, px, rgb, rgba,
};

pub(super) fn render_surface_3d_panel(
    v: &VolLabState,
    t_min: f64,
    t_span: f64,
    cx: &mut Context<LobPlayground>,
) -> impl IntoElement {
    let hover_hm = v.hover_hm.filter(|&(hr, hc)| hr < HM_ROWS && hc < HM_COLS);
    let k_cols = HM_K_COLS;
    // 4. Dense 20 (T) x 21 (k) Isometric 3D Vol Surface with MIN dot & linked heatmap cursor dot
    let yaw = v.yaw_deg;
    let pitch = v.pitch_deg;
    let auto_orbit = v.auto_orbit;
    const S3D_ROWS: usize = 20;
    const S3D_COLS: usize = 21;
    let mut grid_slices: Vec<Vec<f32>> = Vec::with_capacity(S3D_ROWS);
    let mut s3d_min_iv = f32::MAX;
    let mut s3d_min_r = 0usize;
    let mut s3d_min_c = 0usize;
    for r in 0..S3D_ROWS {
        let t = t_min + t_span * (r as f64 / (S3D_ROWS - 1) as f64);
        let mut row = Vec::with_capacity(S3D_COLS);
        for c in 0..S3D_COLS {
            let k = -0.32 + 0.64 * (c as f64 / (S3D_COLS - 1) as f64);
            let iv = v.interp_iv_at(t, k) as f32;
            if iv < s3d_min_iv {
                s3d_min_iv = iv;
                s3d_min_r = r;
                s3d_min_c = c;
            }
            row.push(iv);
        }
        grid_slices.push(row);
    }

    let hover_3d: Option<(f32, f32, f32)> = hover_hm.map(|(hr, hc)| {
        let k = k_cols[hc];
        let k_frac = ((k + 0.32) / 0.64).clamp(0.0, 1.0) as f32;
        let t_frac = hr as f32 / (HM_ROWS - 1) as f32;
        let iv_val = v.interp_iv_at(t_min + t_span * f64::from(t_frac), k) as f32;
        (k_frac, t_frac, iv_val)
    });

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
                        .gap(px(8.0))
                        .child(div().text_color(rgb(TEXT)).child("3D Surface (20×21)"))
                        .child(
                            div()
                                .text_color(rgb(AMBER))
                                .child(format!("MIN {:.1}%", s3d_min_iv * 100.0)),
                        )
                        .child(div().text_color(rgb(MUTED)).child("K(X) · T(Y) · IV%(Z)")),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_color(rgb(MUTED))
                                .child(format!("{yaw:.0}°/{pitch:.0}°")),
                        )
                        .child(
                            div()
                                .id("vol-orbit-auto")
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .bg(rgb(if auto_orbit { 0x1f3147 } else { CARD }))
                                .border_1()
                                .border_color(rgb(if auto_orbit { ACCENT } else { BORDER }))
                                .text_size(px(9.0))
                                .text_color(rgb(if auto_orbit { ACCENT } else { MUTED }))
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.state.vol_lab.auto_orbit = !this.state.vol_lab.auto_orbit;
                                    cx.notify();
                                }))
                                .child("Auto"),
                        )
                        .child(
                            div()
                                .id("vol-orbit-rst")
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .bg(rgb(CARD))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .text_size(px(9.0))
                                .text_color(rgb(ACCENT))
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.state.vol_lab.reset_orbit();
                                    cx.notify();
                                }))
                                .child("Rst"),
                        ),
                ),
        )
        .child(
            div()
                .id("vol-3d-viewport")
                .flex_1()
                .min_h_0()
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded(px(4.0))
                .cursor_grab()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _w, cx| {
                        this.state.vol_lab.dragging = true;
                        this.state.vol_lab.last_drag_x = f32::from(ev.position.x);
                        this.state.vol_lab.last_drag_y = f32::from(ev.position.y);
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _w, cx| {
                    if this.state.vol_lab.dragging {
                        let nx = f32::from(ev.position.x);
                        let ny = f32::from(ev.position.y);
                        let dx = nx - this.state.vol_lab.last_drag_x;
                        let dy = ny - this.state.vol_lab.last_drag_y;
                        this.state.vol_lab.last_drag_x = nx;
                        this.state.vol_lab.last_drag_y = ny;
                        this.state.vol_lab.orbit_delta(dx, dy);
                        cx.notify();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _ev: &MouseUpEvent, _w, cx| {
                        this.state.vol_lab.dragging = false;
                        cx.notify();
                    }),
                )
                .child(
                    canvas(
                        move |_b, _w, _cx| (),
                        move |bounds, _s, window, _cx| {
                            let rows = grid_slices.len();
                            let cols = grid_slices[0].len();
                            let (mn, mx) = grid_slices
                                .iter()
                                .flat_map(|r| r.iter().copied())
                                .fold((f32::MAX, f32::MIN), |(a, b), x| (a.min(x), b.max(x)));
                            let iv_span = (mx - mn).max(0.05);

                            let w = f32::from(bounds.size.width);
                            let h = f32::from(bounds.size.height);
                            let cx_pt = f32::from(bounds.origin.x) + w * 0.5;
                            let cy_pt = f32::from(bounds.origin.y) + h * 0.54;
                            let scale = w.min(h) * 0.40;

                            let yr = yaw.to_radians();
                            let pr = pitch.to_radians();
                            let (sy_sin, sy_cos) = yr.sin_cos();
                            let (sp_sin, sp_cos) = pr.sin_cos();

                            let proj_xyz = |x: f32, y: f32, z: f32| -> (f32, f32, f32) {
                                let xr = x * sy_cos - y * sy_sin;
                                let yr_p = x * sy_sin + y * sy_cos;
                                let sx = cx_pt + xr * scale;
                                let sy = cy_pt + (yr_p * sp_sin - z * sp_cos) * scale;
                                let depth = yr_p * sp_cos + z * sp_sin;
                                (sx, sy, depth)
                            };

                            let draw_seg = |window: &mut Window,
                                            a: (f32, f32, f32),
                                            b: (f32, f32, f32),
                                            col: u32,
                                            width: f32| {
                                let pa = proj_xyz(a.0, a.1, a.2);
                                let pb = proj_xyz(b.0, b.1, b.2);
                                let mut sb = PathBuilder::stroke(px(width));
                                sb.move_to(point(px(pa.0), px(pa.1)));
                                sb.line_to(point(px(pb.0), px(pb.1)));
                                if let Ok(path) = sb.build() {
                                    window.paint_path(path, rgba(col));
                                }
                            };
                            let z0 = -0.58f32;
                            let z1 = 0.58f32;
                            draw_seg(window, (-1.0, -1.0, z0), (1.0, -1.0, z0), 0x8b949ecc, 1.1);
                            draw_seg(window, (1.0, -1.0, z0), (1.0, 1.0, z0), 0x30363daa, 0.9);
                            draw_seg(window, (1.0, 1.0, z0), (-1.0, 1.0, z0), 0x30363daa, 0.9);
                            draw_seg(window, (-1.0, 1.0, z0), (-1.0, -1.0, z0), 0x8b949ecc, 1.1);
                            draw_seg(window, (-1.0, -1.0, z0), (-1.0, -1.0, z1), 0x58a6ffcc, 1.2);
                            draw_seg(window, (1.0, -1.0, z0), (1.0, -1.0, z1), 0x30363d66, 0.8);
                            draw_seg(window, (-1.0, 1.0, z0), (-1.0, 1.0, z1), 0x30363d66, 0.8);

                            let mut quads = Vec::with_capacity((rows - 1) * (cols - 1));
                            for r in 0..(rows - 1) {
                                for c in 0..(cols - 1) {
                                    let p = |ri: usize, ci: usize| {
                                        let x = (ci as f32 / (cols - 1) as f32) * 2.0 - 1.0;
                                        let y = (ri as f32 / (rows - 1) as f32) * 2.0 - 1.0;
                                        let norm =
                                            ((grid_slices[ri][ci] - mn) / iv_span).clamp(0.0, 1.0);
                                        let z = norm * 1.12 - 0.56;
                                        let (sx, sy, depth) = proj_xyz(x, y, z);
                                        (sx, sy, depth, norm)
                                    };
                                    let p00 = p(r, c);
                                    let p10 = p(r + 1, c);
                                    let p11 = p(r + 1, c + 1);
                                    let p01 = p(r, c + 1);
                                    let avg_depth = (p00.2 + p10.2 + p11.2 + p01.2) * 0.25;
                                    let avg_norm = (p00.3 + p10.3 + p11.3 + p01.3) * 0.25;
                                    quads.push((avg_depth, avg_norm, p00, p10, p11, p01));
                                }
                            }
                            quads.sort_by(|a, b| a.0.total_cmp(&b.0));

                            for &(_, avg_norm, p00, p10, p11, p01) in &quads {
                                let mut fb = PathBuilder::fill();
                                fb.move_to(point(px(p00.0), px(p00.1)));
                                fb.line_to(point(px(p10.0), px(p10.1)));
                                fb.line_to(point(px(p11.0), px(p11.1)));
                                fb.line_to(point(px(p01.0), px(p01.1)));
                                fb.close();
                                if let Ok(path) = fb.build() {
                                    window.paint_path(path, rgba(iv_thermal_rgba(avg_norm, 0x7c)));
                                }
                                let mut sb = PathBuilder::stroke(px(0.8));
                                sb.move_to(point(px(p00.0), px(p00.1)));
                                sb.line_to(point(px(p10.0), px(p10.1)));
                                sb.line_to(point(px(p11.0), px(p11.1)));
                                sb.line_to(point(px(p01.0), px(p01.1)));
                                sb.line_to(point(px(p00.0), px(p00.1)));
                                if let Ok(path) = sb.build() {
                                    window.paint_path(path, rgba(0x0b0f1466));
                                }
                            }

                            let paint_dot = |window: &mut Window,
                                             sx: f32,
                                             sy: f32,
                                             r: f32,
                                             fill_hex: u32,
                                             ring_hex: u32,
                                             ring_w: f32| {
                                let mut fb = PathBuilder::fill();
                                let mut sb = PathBuilder::stroke(px(ring_w));
                                for i in 0..8 {
                                    let ang = i as f32 * std::f32::consts::FRAC_PI_4;
                                    let p = point(px(sx + ang.cos() * r), px(sy + ang.sin() * r));
                                    if i == 0 {
                                        fb.move_to(p);
                                        sb.move_to(p);
                                    } else {
                                        fb.line_to(p);
                                        sb.line_to(p);
                                    }
                                }
                                fb.close();
                                sb.close();
                                if let Ok(path) = fb.build() {
                                    window.paint_path(path, rgb(fill_hex));
                                }
                                if let Ok(path) = sb.build() {
                                    window.paint_path(path, rgb(ring_hex));
                                }
                            };

                            // Global MIN yellow/amber dot on 3D surface
                            let mx_pt = (s3d_min_c as f32 / (cols - 1) as f32) * 2.0 - 1.0;
                            let my_pt = (s3d_min_r as f32 / (rows - 1) as f32) * 2.0 - 1.0;
                            let mz_pt = -0.56f32;
                            let (msx, msy, _) = proj_xyz(mx_pt, my_pt, mz_pt);
                            paint_dot(window, msx, msy, 4.8, AMBER, 0x0b0f14, 1.3);

                            // Linked Heatmap -> 3D cyan/white cursor tracking dot
                            if let Some((kf, tf, hiv)) = hover_3d {
                                let hx = kf * 2.0 - 1.0;
                                let hy = tf * 2.0 - 1.0;
                                let hnorm = ((hiv - mn) / iv_span).clamp(0.0, 1.0);
                                let hz = hnorm * 1.12 - 0.56;
                                let (hsx, hsy, _) = proj_xyz(hx, hy, hz);
                                paint_dot(window, hsx, hsy, 5.2, 0xffffff, ACCENT, 2.0);
                            }
                        },
                    )
                    .size_full(),
                ),
        )
}
