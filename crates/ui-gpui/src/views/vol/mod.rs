mod gex;
mod heatmap;
mod smile_term;
mod surface_3d;

use crate::LobPlayground;
use crate::views::{ACCENT, AMBER, AMBER_BG, BORDER, CARD, GREEN, GREEN_BG, MUTED, RED, RED_BG, TEXT};
use crate::vol_state::VolMode;
use gpui::{Context, IntoElement, div, prelude::*, px, rgb};
use lob_vol::GexRegime;

/// Maps normalized `[0.0, 1.0]` IV to an `0xRRGGBBAA` thermal color.
fn iv_thermal_rgba(norm: f32, alpha: u8) -> u32 {
    let t = norm.clamp(0.0, 1.0);
    let (r, g, b) = if t < 0.33 {
        let u = t / 0.33;
        (
            (25.0 + u * 20.0) as u32,
            (75.0 + u * 110.0) as u32,
            (180.0 + u * 30.0) as u32,
        )
    } else if t < 0.66 {
        let u = (t - 0.33) / 0.33;
        (
            (45.0 + u * 185.0) as u32,
            (185.0 - u * 25.0) as u32,
            (210.0 - u * 165.0) as u32,
        )
    } else {
        let u = (t - 0.66) / 0.34;
        (
            (230.0 + u * 20.0) as u32,
            (160.0 - u * 95.0) as u32,
            (45.0 + u * 25.0) as u32,
        )
    };
    (r << 24) | (g << 16) | (b << 8) | u32::from(alpha)
}

fn fmt_strike_k(strike: f64) -> String {
    if strike >= 1_000.0 {
        let k = strike / 1_000.0;
        if (k - k.round()).abs() < 0.05 {
            format!("${:.0}k", k.round())
        } else {
            format!("${k:.1}k")
        }
    } else {
        format!("${strike:.0}")
    }
}

pub fn render_vol_tab(view: &LobPlayground, cx: &mut Context<LobPlayground>) -> impl IntoElement {
    let v = &view.state.vol_lab;
    let surf = &v.surface;
    let sel_idx = v.selected_expiry.min(surf.slices.len().saturating_sub(1));

    let no_arb_ok =
        surf.no_arb.butterfly_violations == 0 && surf.no_arb.calendar_violations == 0;
    let no_arb_lbl = if no_arb_ok {
        "Arb: OK".to_owned()
    } else {
        format!(
            "BF:{} CAL:{}",
            surf.no_arb.butterfly_violations, surf.no_arb.calendar_violations
        )
    };

    let regime_long = surf.gex.regime == GexRegime::LongGamma;
    let regime_lbl = if regime_long { "LONG GEX" } else { "SHORT GEX" };

    // 1D Expected Move (±1σ) from front-month ATM IV
    let atm_front = surf.slices.first().map(|s| s.atm_iv).unwrap_or(0.55);
    let em_pct = atm_front / 365.0_f64.sqrt();
    let em_usd = surf.spot * em_pct;
    let em_lbl = format!("1D ±${em_usd:.0} (±{:.1}%)", em_pct * 100.0);

    let t_min = surf.slices.first().map(|s| s.t_years).unwrap_or(7.0 / 365.0);
    let t_max = surf.slices.last().map(|s| s.t_years).unwrap_or(180.0 / 365.0);
    let t_span = (t_max - t_min).max(1e-4);

    // Compact single-line low-chrome top strip
    let mode_btn = |id: &'static str, label: &'static str, mode: VolMode, cx: &mut Context<LobPlayground>| {
        let active = v.mode == mode;
        div()
            .id(id)
            .px(px(8.0))
            .py(px(2.0))
            .rounded(px(3.0))
            .cursor_pointer()
            .bg(rgb(if active { ACCENT } else { CARD }))
            .text_size(px(10.0))
            .text_color(rgb(if active { 0x0b0f14 } else { MUTED }))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.select_vol_mode(mode, cx);
            }))
            .child(label)
    };

    let mut exp_row = div().flex().flex_row().items_center().gap(px(3.0));
    for (idx, sl) in surf.slices.iter().enumerate() {
        let active = idx == sel_idx;
        exp_row = exp_row.child(
            div()
                .id(("vol-exp", idx))
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(3.0))
                .cursor_pointer()
                .bg(rgb(if active { 0x1f3147 } else { CARD }))
                .border_1()
                .border_color(rgb(if active { ACCENT } else { BORDER }))
                .text_size(px(9.5))
                .text_color(rgb(if active { ACCENT } else { MUTED }))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.state.vol_lab.selected_expiry = idx;
                    cx.notify();
                }))
                .child(sl.label.clone()),
        );
    }

    let mut top_left = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(2.0))
                .p(px(2.0))
                .rounded(px(4.0))
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .child(mode_btn("vol-mode-mock", "Mock", VolMode::Mock, cx))
                .child(mode_btn("vol-mode-live", "Live", VolMode::DeribitLive, cx)),
        )
        .child(
            div()
                .text_size(px(10.5))
                .text_color(rgb(TEXT))
                .child(format!("Spot ${:.0}", surf.spot)),
        )
        .child(
            div()
                .px(px(6.0))
                .py(px(1.5))
                .rounded(px(3.0))
                .bg(rgb(AMBER_BG))
                .border_1()
                .border_color(rgb(AMBER))
                .text_size(px(9.5))
                .text_color(rgb(AMBER))
                .whitespace_nowrap()
                .child(em_lbl),
        )
        .child(
            div()
                .px(px(6.0))
                .py(px(1.5))
                .rounded(px(3.0))
                .bg(rgb(if regime_long { GREEN_BG } else { RED_BG }))
                .border_1()
                .border_color(rgb(if regime_long { GREEN } else { RED }))
                .text_size(px(9.5))
                .text_color(rgb(if regime_long { GREEN } else { RED }))
                .child(regime_lbl),
        )
        .child(
            div()
                .px(px(6.0))
                .py(px(1.5))
                .rounded(px(3.0))
                .bg(rgb(if no_arb_ok { GREEN_BG } else { AMBER_BG }))
                .border_1()
                .border_color(rgb(if no_arb_ok { GREEN } else { AMBER }))
                .text_size(px(9.5))
                .text_color(rgb(if no_arb_ok { GREEN } else { AMBER }))
                .child(no_arb_lbl),
        );
    if let Some(err) = &v.last_error {
        top_left = top_left.child(
            div()
                .text_size(px(9.5))
                .text_color(rgb(RED))
                .max_w(px(260.0))
                .truncate()
                .child(err.clone()),
        );
    }

    let top_bar = div()
        .w_full()
        .px(px(8.0))
        .py(px(4.0))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded(px(5.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(top_left)
        .child(exp_row);


    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(top_bar)
        .child(
            div()
                .w_full()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(heatmap::render_heatmap_panel(v, sel_idx, t_min, t_span, cx))
                .child(smile_term::render_smile_panel(v, sel_idx))
                .child(smile_term::render_term_panel(v, sel_idx, t_min, t_span, cx)),
        )
        .child(
            div()
                .w_full()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(surface_3d::render_surface_3d_panel(v, t_min, t_span, cx))
                .child(gex::render_gex_panel(v, cx)),
        )
}
