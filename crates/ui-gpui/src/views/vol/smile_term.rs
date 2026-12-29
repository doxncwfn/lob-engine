use super::fmt_strike_k;
use crate::LobPlayground;
use crate::views::{ACCENT, AMBER, AMBER_BG, BORDER, CARD, GREEN, MUTED, TEXT, panel_card};
use crate::vol_state::VolLabState;
use gpui::{Context, IntoElement, PathBuilder, canvas, div, point, prelude::*, px, rgb, rgba};

pub(super) fn render_smile_panel(v: &VolLabState, sel_idx: usize) -> impl IntoElement {
    let surf = &v.surface;
    // 2. SVI Smile IV(K) with Y-axis IV% ticks & X-axis strike ticks
    let smile_slice = surf.slices.get(sel_idx).cloned();
    let k_min = -0.32f64;
    let k_max = 0.32f64;
    let (smile_vmin, smile_vmax, smile_fwd, smile_meta) = if let Some(sl) = smile_slice.as_ref() {
        let mut mn = f64::MAX;
        let mut mx = f64::MIN;
        for i in 0..48 {
            let k = k_min + (k_max - k_min) * (i as f64 / 47.0);
            let iv = sl.svi.iv(k, sl.t_years);
            mn = mn.min(iv);
            mx = mx.max(iv);
        }
        for p in &sl.points {
            mn = mn.min(p.market_iv);
            mx = mx.max(p.market_iv);
        }
        let pad = ((mx - mn) * 0.14).max(0.03);
        let meta = format!(
            "{} · ATM {:.1}% · RR {:+.1}% · BF {:+.1}%",
            sl.label,
            sl.atm_iv * 100.0,
            sl.rr_25d * 100.0,
            sl.bf_25d * 100.0
        );
        (mn - pad, mx + pad, sl.forward, meta)
    } else {
        (0.3, 0.9, surf.spot, "-".to_owned())
    };
    let smile_vspan = (smile_vmax - smile_vmin).max(0.05);

    let smile_y_axis = div()
        .w(px(36.0))
        .h_full()
        .flex()
        .flex_col()
        .justify_between()
        .items_end()
        .pr(px(3.0))
        .py(px(1.0))
        .text_size(px(8.5))
        .text_color(rgb(MUTED))
        .children((0..4).map(|i| {
            let val = smile_vmax - smile_vspan * (i as f64 / 3.0);
            div().whitespace_nowrap().child(format!("{:.0}%", val * 100.0))
        }));

    let smile_x_axis = div()
        .w_full()
        .h(px(13.0))
        .pl(px(36.0))
        .flex()
        .flex_row()
        .justify_between()
        .items_center()
        .text_size(px(8.5))
        .text_color(rgb(MUTED))
        .children((0..5).map(|i| {
            let k = k_min + (k_max - k_min) * (i as f64 / 4.0);
            let strike = smile_fwd * k.exp();
            div()
                .whitespace_nowrap()
                .text_color(rgb(if i == 2 { ACCENT } else { MUTED }))
                .child(fmt_strike_k(strike))
        }));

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
                .text_size(px(10.0))
                .child(div().text_color(rgb(TEXT)).child("SVI Smile"))
                .child(div().text_color(rgb(ACCENT)).child(smile_meta)),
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
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_row()
                        .child(smile_y_axis)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .child(
                                    canvas(
                                        move |_b, _w, _cx| (),
                                        move |bounds, _s, window, _cx| {
                                            let Some(sl) = smile_slice.as_ref() else {
                                                return;
                                            };
                                            let w = f32::from(bounds.size.width);
                                            let h = f32::from(bounds.size.height);
                                            let x0 = f32::from(bounds.origin.x);
                                            let y0 = f32::from(bounds.origin.y);

                                            for i in 0..4 {
                                                let gy = y0 + (i as f32 / 3.0) * h;
                                                let mut gb = PathBuilder::stroke(px(1.0));
                                                gb.move_to(point(px(x0), px(gy)));
                                                gb.line_to(point(px(x0 + w), px(gy)));
                                                if let Ok(path) = gb.build() {
                                                    window.paint_path(path, rgba(0x252d3899));
                                                }
                                            }
                                            let atm_x =
                                                x0 + ((0.0 - k_min) / (k_max - k_min)) as f32 * w;
                                            let mut vb = PathBuilder::stroke(px(1.0));
                                            vb.move_to(point(px(atm_x), px(y0)));
                                            vb.line_to(point(px(atm_x), px(y0 + h)));
                                            if let Ok(path) = vb.build() {
                                                window.paint_path(path, rgb(BORDER));
                                            }

                                            let steps = 48usize;
                                            let mut cb = PathBuilder::stroke(px(1.8));
                                            for i in 0..steps {
                                                let k = k_min
                                                    + (k_max - k_min)
                                                        * (i as f64 / (steps - 1) as f64);
                                                let iv = sl.svi.iv(k, sl.t_years);
                                                let px_x =
                                                    x0 + ((k - k_min) / (k_max - k_min)) as f32 * w;
                                                let px_y = y0
                                                    + (1.0 - ((iv - smile_vmin) / smile_vspan) as f32)
                                                        .clamp(0.02, 0.98)
                                                        * h;
                                                if i == 0 {
                                                    cb.move_to(point(px(px_x), px(px_y)));
                                                } else {
                                                    cb.line_to(point(px(px_x), px(px_y)));
                                                }
                                            }
                                            if let Ok(path) = cb.build() {
                                                window.paint_path(path, rgb(ACCENT));
                                            }

                                            for pt in &sl.points {
                                                if pt.log_moneyness < k_min
                                                    || pt.log_moneyness > k_max
                                                {
                                                    continue;
                                                }
                                                let dx = x0
                                                    + ((pt.log_moneyness - k_min) / (k_max - k_min))
                                                        as f32
                                                        * w;
                                                let dy = y0
                                                    + (1.0
                                                        - ((pt.market_iv - smile_vmin)
                                                            / smile_vspan)
                                                            as f32)
                                                        .clamp(0.02, 0.98)
                                                        * h;
                                                let r = 2.6f32;
                                                let mut db = PathBuilder::fill();
                                                db.move_to(point(px(dx - r), px(dy - r)));
                                                db.line_to(point(px(dx + r), px(dy - r)));
                                                db.line_to(point(px(dx + r), px(dy + r)));
                                                db.line_to(point(px(dx - r), px(dy + r)));
                                                db.close();
                                                if let Ok(path) = db.build() {
                                                    window.paint_path(path, rgb(AMBER));
                                                }
                                            }
                                        },
                                    )
                                    .size_full(),
                                ),
                        ),
                )
                .child(smile_x_axis),
        )
}

pub(super) fn render_term_panel(
    v: &VolLabState,
    sel_idx: usize,
    t_min: f64,
    t_span: f64,
    cx: &mut Context<LobPlayground>,
) -> impl IntoElement {
    let surf = &v.surface;
    // 3. ATM Term Structure / 25Δ RR Skew toggle panel
    let term_show_rr = v.term_show_rr;
    let term_pts: Vec<(String, f64, f64)> = surf
        .slices
        .iter()
        .map(|s| {
            let val = if term_show_rr { s.rr_25d } else { s.atm_iv };
            (s.label.clone(), s.t_years, val)
        })
        .collect();
    let term_curve: Vec<(f64, f64)> = if term_show_rr {
        term_pts.iter().map(|&(_, t, rr)| (t, rr)).collect()
    } else {
        (0..32)
            .map(|i| {
                let t = t_min + t_span * (i as f64 / 31.0);
                (t, v.interp_iv_at(t, 0.0))
            })
            .collect()
    };
    let (term_mn_raw, term_mx_raw) = term_pts
        .iter()
        .map(|x| x.2)
        .chain(term_curve.iter().map(|x| x.1))
        .fold((f64::MAX, f64::MIN), |(a, b), x| (a.min(x), b.max(x)));
    let (term_mn_adj, term_mx_adj) = if term_show_rr {
        (term_mn_raw.min(0.0), term_mx_raw.max(0.0))
    } else {
        (term_mn_raw, term_mx_raw)
    };
    let term_pad = ((term_mx_adj - term_mn_adj) * 0.16).max(0.015);
    let term_vmin = term_mn_adj - term_pad;
    let term_vspan = ((term_mx_adj + term_pad) - term_vmin).max(0.03);
    let term_callout = if term_show_rr {
        let cur = term_pts.get(sel_idx).map(|x| x.2 * 100.0).unwrap_or(0.0);
        format!("25d RR {cur:+.1}%")
    } else {
        let slope = match (term_pts.first(), term_pts.last()) {
            (Some(f), Some(l)) => (l.2 - f.2) * 100.0,
            _ => 0.0,
        };
        format!("Slope {slope:+.1}%")
    };

    let term_y_axis = div()
        .w(px(36.0))
        .h_full()
        .flex()
        .flex_col()
        .justify_between()
        .items_end()
        .pr(px(3.0))
        .py(px(1.0))
        .text_size(px(8.5))
        .text_color(rgb(MUTED))
        .children((0..4).map(|i| {
            let val = (term_vmin + term_vspan) - term_vspan * (i as f64 / 3.0);
            let txt = if term_show_rr {
                format!("{:+.1}%", val * 100.0)
            } else {
                format!("{:.1}%", val * 100.0)
            };
            div().whitespace_nowrap().child(txt)
        }));

    let term_x_axis = div()
        .w_full()
        .h(px(13.0))
        .pl(px(36.0))
        .flex()
        .flex_row()
        .justify_between()
        .items_center()
        .text_size(px(8.5))
        .children(term_pts.iter().enumerate().map(|(i, (lbl, _, _))| {
            div()
                .whitespace_nowrap()
                .text_color(rgb(if i == sel_idx { AMBER } else { MUTED }))
                .child(lbl.clone())
        }));

    let term_line_col = if term_show_rr { AMBER } else { GREEN };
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
                        .gap(px(5.0))
                        .child(
                            div()
                                .id("term-mode-atm")
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .bg(rgb(if !term_show_rr { 0x1f3147 } else { CARD }))
                                .border_1()
                                .border_color(rgb(if !term_show_rr { GREEN } else { BORDER }))
                                .text_size(px(9.0))
                                .text_color(rgb(if !term_show_rr { GREEN } else { MUTED }))
                                .on_click(cx.listener(|this, _ev, _w, cx| {
                                    this.state.vol_lab.term_show_rr = false;
                                    cx.notify();
                                }))
                                .child("ATM"),
                        )
                        .child(
                            div()
                                .id("term-mode-rr")
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .cursor_pointer()
                                .bg(rgb(if term_show_rr { AMBER_BG } else { CARD }))
                                .border_1()
                                .border_color(rgb(if term_show_rr { AMBER } else { BORDER }))
                                .text_size(px(9.0))
                                .text_color(rgb(if term_show_rr { AMBER } else { MUTED }))
                                .on_click(cx.listener(|this, _ev, _w, cx| {
                                    this.state.vol_lab.term_show_rr = true;
                                    cx.notify();
                                }))
                                .child("25d RR"),
                        ),
                )
                .child(div().text_color(rgb(term_line_col)).child(term_callout)),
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
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_row()
                        .child(term_y_axis)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .child(
                                    canvas(
                                        move |_b, _w, _cx| (),
                                        move |bounds, _s, window, _cx| {
                                            if term_pts.is_empty() {
                                                return;
                                            }
                                            let w = f32::from(bounds.size.width);
                                            let h = f32::from(bounds.size.height);
                                            let x0 = f32::from(bounds.origin.x) + 6.0;
                                            let y0 = f32::from(bounds.origin.y) + 4.0;
                                            let uw = (w - 12.0).max(1.0);
                                            let uh = (h - 8.0).max(1.0);

                                            for i in 0..4 {
                                                let gy = y0 + (i as f32 / 3.0) * uh;
                                                let mut gb = PathBuilder::stroke(px(1.0));
                                                gb.move_to(point(px(x0), px(gy)));
                                                gb.line_to(point(px(x0 + uw), px(gy)));
                                                if let Ok(path) = gb.build() {
                                                    window.paint_path(path, rgba(0x252d3899));
                                                }
                                            }

                                            if term_show_rr && term_vmin < 0.0 && term_vmin + term_vspan > 0.0 {
                                                let zy = y0
                                                    + (1.0 - ((0.0 - term_vmin) / term_vspan) as f32)
                                                        .clamp(0.03, 0.97)
                                                        * uh;
                                                let mut zb = PathBuilder::stroke(px(1.0));
                                                zb.move_to(point(px(x0), px(zy)));
                                                zb.line_to(point(px(x0 + uw), px(zy)));
                                                if let Ok(path) = zb.build() {
                                                    window.paint_path(path, rgba(0x8b949e88));
                                                }
                                            }

                                            let mut lb = PathBuilder::stroke(px(1.8));
                                            for (i, &(t, val)) in term_curve.iter().enumerate() {
                                                let fx = ((t - t_min) / t_span).clamp(0.0, 1.0) as f32;
                                                let px_x = x0 + fx * uw;
                                                let px_y = y0
                                                    + (1.0 - ((val - term_vmin) / term_vspan) as f32)
                                                        .clamp(0.03, 0.97)
                                                        * uh;
                                                if i == 0 {
                                                    lb.move_to(point(px(px_x), px(px_y)));
                                                } else {
                                                    lb.line_to(point(px(px_x), px(px_y)));
                                                }
                                            }
                                            if let Ok(path) = lb.build() {
                                                window.paint_path(path, rgb(term_line_col));
                                            }

                                            for (i, &(_, t, val)) in term_pts.iter().enumerate() {
                                                let fx = ((t - t_min) / t_span).clamp(0.0, 1.0) as f32;
                                                let px_x = x0 + fx * uw;
                                                let px_y = y0
                                                    + (1.0 - ((val - term_vmin) / term_vspan) as f32)
                                                        .clamp(0.03, 0.97)
                                                        * uh;
                                                let r = if i == sel_idx { 3.8 } else { 2.6 };
                                                let mut db = PathBuilder::fill();
                                                db.move_to(point(px(px_x - r), px(px_y - r)));
                                                db.line_to(point(px(px_x + r), px(px_y - r)));
                                                db.line_to(point(px(px_x + r), px(px_y + r)));
                                                db.line_to(point(px(px_x - r), px(px_y + r)));
                                                db.close();
                                                if let Ok(path) = db.build() {
                                                    window.paint_path(
                                                        path,
                                                        rgb(if i == sel_idx {
                                                            0xffffff
                                                        } else {
                                                            term_line_col
                                                        }),
                                                    );
                                                }
                                            }
                                        },
                                    )
                                    .size_full(),
                                ),
                        ),
                )
                .child(term_x_axis),
        )
}
