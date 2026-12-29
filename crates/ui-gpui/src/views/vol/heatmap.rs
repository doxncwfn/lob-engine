use super::iv_thermal_rgba;
use crate::LobPlayground;
use crate::views::{ACCENT, AMBER, BORDER, CARD, MUTED, TEXT, panel_card};
use crate::vol_state::VolLabState;
use gpui::{Context, IntoElement, div, prelude::*, px, rgb, rgba};
use lob_vol::{OptionKind, greeks_b76};

pub(super) const HM_ROWS: usize = 9;
pub(super) const HM_COLS: usize = 9;
pub(super) const HM_K_COLS: [f64; HM_COLS] = [-0.24, -0.18, -0.12, -0.06, 0.0, 0.06, 0.12, 0.18, 0.24];

pub(super) fn render_heatmap_panel(
    v: &VolLabState,
    sel_idx: usize,
    t_min: f64,
    t_span: f64,
    cx: &mut Context<LobPlayground>,
) -> impl IntoElement {
    let surf = &v.surface;
    // 1. 2D IV Heatmap: 9 (T) x 9 (k) total-variance interpolated grid with MIN highlight & linked hover
    const HM_ROWS: usize = 9;
    const HM_COLS: usize = 9;
    let k_cols: [f64; HM_COLS] = [-0.24, -0.18, -0.12, -0.06, 0.0, 0.06, 0.12, 0.18, 0.24];
    let col_labels = ["-24%", "-18%", "-12%", "-6%", "ATM", "+6%", "+12%", "+18%", "+24%"];
    let sel_t = surf.slices.get(sel_idx).map(|s| s.t_years).unwrap_or(t_min);

    let mut hm_rows_data: Vec<(String, f64, Vec<f32>)> = Vec::with_capacity(HM_ROWS);
    let mut hm_min = f32::MAX;
    let mut hm_max = f32::MIN;
    let mut min_hm_r = 0usize;
    let mut min_hm_c = 0usize;
    for r in 0..HM_ROWS {
        let frac = if HM_ROWS == 1 {
            0.0
        } else {
            r as f64 / (HM_ROWS - 1) as f64
        };
        let t = t_min + t_span * frac;
        let lbl = format!("{:.0}D", (t * 365.0).round());
        let mut vals = Vec::with_capacity(HM_COLS);
        for (c, &k) in k_cols.iter().enumerate() {
            let iv = v.interp_iv_at(t, k) as f32;
            if iv < hm_min {
                hm_min = iv;
                min_hm_r = r;
                min_hm_c = c;
            }
            hm_max = hm_max.max(iv);
            vals.push(iv);
        }
        hm_rows_data.push((lbl, t, vals));
    }
    let hm_span = (hm_max - hm_min).max(0.05);
    let active_hm_row = hm_rows_data
        .iter()
        .enumerate()
        .min_by(|a, b| (a.1.1 - sel_t).abs().total_cmp(&(b.1.1 - sel_t).abs()))
        .map(|(i, _)| i)
        .unwrap_or(0);

    let hover_hm = v.hover_hm.filter(|&(hr, hc)| hr < HM_ROWS && hc < HM_COLS);
    let (hm_hdr_txt, hm_hdr_col) = if let Some((hr, hc)) = hover_hm {
        let t = hm_rows_data[hr].1;
        let k = k_cols[hc];
        let iv = hm_rows_data[hr].2[hc];
        let strike = surf.spot * k.exp();
        let g = greeks_b76(OptionKind::Call, surf.spot, strike, t, f64::from(iv), 1.0);
        (
            format!(
                "{:.0}D k{:+.0}% IV{:.1}% D{:.2} G{:.1e}",
                t * 365.0,
                k * 100.0,
                iv * 100.0,
                g.delta,
                g.gamma
            ),
            ACCENT,
        )
    } else {
        (
            format!(
                "MIN {:.1}% · {:.0}%..{:.0}%",
                hm_min * 100.0,
                hm_min * 100.0,
                hm_max * 100.0
            ),
            AMBER,
        )
    };

    let mut hm_grid = div()
        .id("hm-grid-box")
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(1.0))
        .on_hover(cx.listener(|this, &hovered, _w, cx| {
            if !hovered && this.state.vol_lab.hover_hm.is_some() {
                this.state.vol_lab.hover_hm = None;
                cx.notify();
            }
        }))
        .child(
            div()
                .w_full()
                .h(px(13.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(1.0))
                .child(div().w(px(30.0)))
                .children(col_labels.iter().map(|cl| {
                    div()
                        .flex_1()
                        .flex()
                        .justify_center()
                        .text_size(px(8.5))
                        .text_color(rgb(if *cl == "ATM" { ACCENT } else { MUTED }))
                        .whitespace_nowrap()
                        .child(*cl)
                })),
        );
    for (r_idx, (r_lbl, _t, vals)) in hm_rows_data.into_iter().enumerate() {
        let is_sel = r_idx == active_hm_row;
        let mut row_div = div()
            .w_full()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(1.0))
            .child(
                div()
                    .w(px(30.0))
                    .pr(px(3.0))
                    .flex()
                    .justify_end()
                    .text_size(px(8.5))
                    .text_color(rgb(if is_sel { ACCENT } else { MUTED }))
                    .whitespace_nowrap()
                    .child(r_lbl),
            );
        for (c_idx, iv) in vals.into_iter().enumerate() {
            let norm = ((iv - hm_min) / hm_span).clamp(0.0, 1.0);
            let bg_col = iv_thermal_rgba(norm, 0xc8);
            let fg_col = if norm > 0.42 { 0x0b0f14 } else { TEXT };
            let is_hov = hover_hm == Some((r_idx, c_idx));
            let is_min = r_idx == min_hm_r && c_idx == min_hm_c;
            let border_col = if is_hov {
                0xffffff
            } else if is_min {
                AMBER
            } else if is_sel {
                TEXT
            } else {
                CARD
            };
            row_div = row_div.child(
                div()
                    .id(("hm-cell", r_idx * HM_COLS + c_idx))
                    .flex_1()
                    .h_full()
                    .bg(rgba(bg_col))
                    .border_1()
                    .border_color(rgb(border_col))
                    .rounded(px(1.5))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(8.5))
                    .text_color(rgb(fg_col))
                    .whitespace_nowrap()
                    .on_hover(cx.listener(move |this, &hovered, _w, cx| {
                        if hovered && this.state.vol_lab.hover_hm != Some((r_idx, c_idx)) {
                            this.state.vol_lab.hover_hm = Some((r_idx, c_idx));
                            cx.notify();
                        }
                    }))
                    .child(format!("{:.1}", iv * 100.0)),
            );
        }
        hm_grid = hm_grid.child(row_div);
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
                .text_size(px(10.0))
                .child(div().text_color(rgb(TEXT)).child("IV Heatmap (9×9)"))
                .child(
                    div()
                        .text_color(rgb(hm_hdr_col))
                        .whitespace_nowrap()
                        .child(hm_hdr_txt),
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
                .child(hm_grid),
        )
}
