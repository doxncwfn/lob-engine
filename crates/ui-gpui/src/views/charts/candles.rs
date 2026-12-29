use super::{
    BB_COLOR, EMA_COLOR, GRID_COLOR, ICHI_CLOUD_BEAR_A, ICHI_CLOUD_BULL_A, ICHI_KIJUN_COLOR,
    ICHI_SPAN_A_STROKE, ICHI_SPAN_B_STROKE, ICHI_TENKAN_COLOR, SMA_COLOR, VWAP_COLOR,
    lerp_toward, paint_polyline, scale_rgba_alpha,
};
use crate::state::{
    ActiveBracket, CandleAggregator, CandleTimeframe, ChartMode, candle_change_bps, fmt_fixed,
    fmt_time_hms,
};
use crate::views::{
    ACCENT, AMBER, AMBER_BG, BORDER, CARD, GREEN, GREEN_BG, MUTED, RED, RED_BG, TEXT,
    order_flow_charts, panel_card,
};
use crate::{ChartAnimState, LobPlayground};
use gpui::{
    Context, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder,
    ScrollDelta, ScrollEvent, Window, canvas, div, point, prelude::*, px, relative, rgb, rgba,
};

///    aligned Volume histogram, and pan/zoom/time-scrub controls.
pub fn render_mini_candles(
    agg: &CandleAggregator,
    pdec: u8,
    bracket: Option<ActiveBracket>,
    anim: &mut ChartAnimState,
    window: &mut Window,
    cx: &mut Context<LobPlayground>,
) -> impl IntoElement {
    let visible = agg.visible_candles();
    let ind = agg.indicators;

    let mut needs_anim = false;
    needs_anim |= lerp_toward(&mut anim.vwap_alpha, if ind.vwap { 1.0 } else { 0.0 }, 0.18, 0.005);
    needs_anim |= lerp_toward(&mut anim.sma7_alpha, if ind.sma7 { 1.0 } else { 0.0 }, 0.18, 0.005);
    needs_anim |= lerp_toward(&mut anim.ema14_alpha, if ind.ema14 { 1.0 } else { 0.0 }, 0.18, 0.005);
    needs_anim |= lerp_toward(&mut anim.bb20_alpha, if ind.bb20 { 1.0 } else { 0.0 }, 0.18, 0.005);
    needs_anim |= lerp_toward(&mut anim.ichi_alpha, if ind.ichimoku { 1.0 } else { 0.0 }, 0.18, 0.005);
    needs_anim |= lerp_toward(&mut anim.rsi14_alpha, if ind.rsi14 { 1.0 } else { 0.0 }, 0.18, 0.005);
    needs_anim |= lerp_toward(&mut anim.cvd_alpha, if ind.cvd { 1.0 } else { 0.0 }, 0.18, 0.005);

    let vwap_alpha = anim.vwap_alpha;
    let sma7_alpha = anim.sma7_alpha;
    let ema14_alpha = anim.ema14_alpha;
    let bb20_alpha = anim.bb20_alpha;
    let ichi_alpha = anim.ichi_alpha;
    let rsi14_alpha = anim.rsi14_alpha;
    let cvd_alpha = anim.cvd_alpha;

    let vwap = agg.visible_vwap_ticks();
    let sma7 = if sma7_alpha > 0.01 {
        agg.visible_sma_ticks(7)
    } else {
        Vec::new()
    };
    let ema14 = if ema14_alpha > 0.01 {
        agg.visible_ema_ticks(14)
    } else {
        Vec::new()
    };
    let bb20 = if bb20_alpha > 0.01 {
        agg.visible_bollinger_ticks(20)
    } else {
        Vec::new()
    };
    let ichi = if ichi_alpha > 0.01 {
        agg.visible_ichimoku_ticks()
    } else {
        Vec::new()
    };
    let rsi14 = if rsi14_alpha > 0.01 {
        agg.visible_rsi(14)
    } else {
        Vec::new()
    };
    let bubbles = if ind.bubbles {
        agg.visible_bubbles()
    } else {
        Vec::new()
    };
    let cvd_series = if cvd_alpha > 0.01 {
        agg.visible_cvd()
    } else {
        Vec::new()
    };
    let is_fp = agg.chart_mode == ChartMode::Footprint;
    let fp_bin = agg.footprint_bin_ticks;
    let fp_bars = if is_fp {
        agg.visible_footprints()
    } else {
        Vec::new()
    };
    let fp_bars_for_strip = if is_fp { fp_bars.clone() } else { Vec::new() };
    const RIGHT_MARGIN_SLOTS: usize = 26;
    let min_total_slots = if agg.auto_follow {
        visible.len().saturating_add(RIGHT_MARGIN_SLOTS)
    } else {
        visible.len()
    };
    let total_slots = agg.visible_count.max(min_total_slots).max(1);
    let empty_slots = total_slots.saturating_sub(visible.len());
    let has_data = !visible.is_empty();

    let mut min_p = i64::MAX;
    let mut max_p = i64::MIN;
    let mut max_vol = 1i64;
    let fit_ind = agg.fit_indicators;
    for (idx, (c, &vw)) in visible.iter().zip(vwap.iter()).enumerate() {
        min_p = min_p.min(c.low);
        max_p = max_p.max(c.high);
        if fit_ind {
            if ind.vwap {
                min_p = min_p.min(vw);
                max_p = max_p.max(vw);
            }
            if let Some(Some(s)) = sma7.get(idx) {
                min_p = min_p.min(*s);
                max_p = max_p.max(*s);
            }
            if let Some(Some(e)) = ema14.get(idx) {
                min_p = min_p.min(*e);
                max_p = max_p.max(*e);
            }
            if let Some(Some((u, l))) = bb20.get(idx) {
                min_p = min_p.min(*l);
                max_p = max_p.max(*u);
            }
            if let Some(pt) = ichi.get(idx) {
                for v in [pt.tenkan, pt.kijun, pt.span_a, pt.span_b]
                    .into_iter()
                    .flatten()
                {
                    min_p = min_p.min(v);
                    max_p = max_p.max(v);
                }
            }
        }
        max_vol = max_vol.max(c.volume);
    }
    if !has_data {
        min_p = 0;
        max_p = 100;
    } else if let Some(b) = bracket {
        min_p = min_p.min(b.sl_price).min(b.tp_price).min(b.entry_price);
        max_p = max_p.max(b.sl_price).max(b.tp_price).max(b.entry_price);
    }
    let last_close_f = agg.candles.back().map(|c| c.close as f32);
    if let Some(lc) = last_close_f {
        anim.y_last_close = lc;
    }
    if !anim.y_auto
        && let Some(lc) = last_close_f
    {
        let span_m = (anim.y_manual_max - anim.y_manual_min).max(2.0);
        let margin = span_m * 0.12;
        if lc < anim.y_manual_min + margin {
            let shift = (anim.y_manual_min + margin) - lc;
            anim.y_manual_min -= shift;
            anim.y_manual_max -= shift;
        } else if lc > anim.y_manual_max - margin {
            let shift = lc - (anim.y_manual_max - margin);
            anim.y_manual_min += shift;
            anim.y_manual_max += shift;
        }
    }
    let raw_span = i128::from(max_p) - i128::from(min_p);
    // Add ~8% top/bottom padding so extreme wicks & pills never clip.
    let pad = (raw_span / 12).max(1);
    let target_view_min = if anim.y_auto {
        (i128::from(min_p) - pad) as f32
    } else {
        anim.y_manual_min
    };
    let target_view_max = if anim.y_auto {
        (i128::from(max_p) + pad) as f32
    } else {
        anim.y_manual_max
    };
    if !anim.initialized || !has_data {
        anim.view_min = target_view_min;
        anim.view_max = target_view_max;
        anim.initialized = has_data;
    } else {
        let eps = ((target_view_max - target_view_min) * 0.002).max(1.5);
        needs_anim |= lerp_toward(&mut anim.view_min, target_view_min, 0.18, eps);
        needs_anim |= lerp_toward(&mut anim.view_max, target_view_max, 0.18, eps);
    }
    let disp_min = anim.view_min;
    let disp_max = anim.view_max;
    let view_min = disp_min as i128;
    let view_max = disp_max as i128;
    let span = (disp_max - disp_min).max(1.0);

    // 6 evenly spaced grid fractions (0.0 = top / view_max, 1.0 = bottom / view_min).
    const GRID_STEPS: usize = 6;
    let vgrid_step = (total_slots / 6).max(6);
    let mut last_labeled_idx: Option<usize> = None;

    let mut grid_layer = div().absolute().top_0().bottom_0().left_0().right_0();
    for i in 0..GRID_STEPS {
        let frac = i as f32 / (GRID_STEPS - 1) as f32;
        grid_layer = grid_layer.child(
            div()
                .absolute()
                .top(relative(frac))
                .left_0()
                .right_0()
                .h(px(1.0))
                .bg(rgb(GRID_COLOR)),
        );
    }
    for slot in (vgrid_step..total_slots).step_by(vgrid_step) {
        let x_frac = slot as f32 / total_slots as f32;
        grid_layer = grid_layer.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(x_frac))
                .w(px(1.0))
                .bg(rgb(GRID_COLOR)),
        );
    }

    // Optional horizontal last-price guide line.
    let last_candle = agg.candles.back().copied();
    let last_line_info = last_candle.map(|c| {
        let target_frac = ((disp_max - c.close as f32) / span).clamp(0.02, 0.98);
        if !anim.has_last_frac {
            anim.last_frac = target_frac;
            anim.has_last_frac = true;
        } else {
            needs_anim |= lerp_toward(&mut anim.last_frac, target_frac, 0.18, 0.0008);
        }
        let bull = c.close >= c.open;
        (c.close, anim.last_frac, if bull { GREEN } else { RED })
    });
    if last_candle.is_none() {
        anim.has_last_frac = false;
    }

    if let Some((_, last_frac, last_color)) = last_line_info {
        grid_layer = grid_layer.child(
            div()
                .absolute()
                .top(relative(last_frac))
                .left_0()
                .right_0()
                .h(px(1.0))
                .bg(rgb(if last_color == GREEN {
                    0x1f5f2e
                } else {
                    0x6b2626
                })),
        );
    }

    // Fixed-width candle slot row + aligned volume slot row + aligned X-axis time rail.
    let mut candle_row = div()
        .relative()
        .w_full()
        .h_full()
        .flex()
        .flex_row()
        .gap(px(1.0))
        .px(px(2.0));
    let mut vol_row = div()
        .w_full()
        .h_full()
        .flex()
        .flex_row()
        .items_end()
        .gap(px(1.0))
        .px(px(2.0));
    let mut x_axis_row = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(1.0))
        .px(px(2.0));

    let mut vwap_pts: Vec<(usize, f32)> = Vec::new();
    let mut sma_pts: Vec<(usize, f32)> = Vec::new();
    let mut ema_pts: Vec<(usize, f32)> = Vec::new();
    let mut bb_u_pts: Vec<(usize, f32)> = Vec::new();
    let mut bb_l_pts: Vec<(usize, f32)> = Vec::new();
    let mut tenkan_pts: Vec<(usize, f32)> = Vec::new();
    let mut kijun_pts: Vec<(usize, f32)> = Vec::new();
    let mut cloud_pts: Vec<(usize, f32, f32)> = Vec::new();

    if !has_data {
        candle_row = candle_row.items_center().justify_center().child(
            div()
                .text_size(px(11.0))
                .text_color(rgb(MUTED))
                .child("..."),
        );
        for _ in 0..total_slots {
            vol_row = vol_row.child(div().flex_1().h_full());
            x_axis_row = x_axis_row.child(div().flex_1().h_full());
        }
    } else {
        for (idx, (c, &vw)) in visible.iter().zip(vwap.iter()).enumerate() {
            let bull = c.close >= c.open;
            let color = if bull { GREEN } else { RED };
            let hi_frac = ((view_max - i128::from(c.high)) as f32 / span).clamp(0.0, 0.99);
            let lo_frac = ((view_max - i128::from(c.low)) as f32 / span).clamp(0.01, 1.0);
            let wick_frac = (lo_frac - hi_frac).max(0.012);

            let body_top_p = c.open.max(c.close);
            let body_bot_p = c.open.min(c.close);
            let bt_frac = ((view_max - i128::from(body_top_p)) as f32 / span).clamp(0.0, 0.985);
            let bb_frac = ((view_max - i128::from(body_bot_p)) as f32 / span).clamp(0.015, 1.0);
            let body_frac = (bb_frac - bt_frac).max(0.018);

            let cell = if is_fp {
                div().relative().flex_1().h_full()
            } else {
                div()
                    .relative()
                    .flex_1()
                    .h_full()
                    .child(
                        div()
                            .absolute()
                            .top(relative(hi_frac))
                            .left(relative(0.44))
                            .w(px(1.5))
                            .h(relative(wick_frac))
                            .bg(rgb(color)),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(relative(bt_frac))
                            .left(px(0.5))
                            .right(px(0.5))
                            .h(relative(body_frac))
                            .bg(rgb(color)),
                    )
            };
            let cell = if is_fp && agg.visible_count <= 24 {
                if let Some(bar) = fp_bars.get(idx) {
                    let mut c_out = cell;
                    for cl in bar.cells.iter().take(10) {
                        let cf = ((view_max - i128::from(cl.price_bin + fp_bin / 2)) as f32 / span)
                            .clamp(0.02, 0.94);
                        c_out = c_out.child(
                            div()
                                .absolute()
                                .top(relative(cf))
                                .left_0()
                                .right_0()
                                .flex()
                                .justify_center()
                                .text_size(px(7.5))
                                .text_color(rgb(TEXT))
                                .child(format!("{}×{}", cl.bid_vol, cl.ask_vol)),
                        );
                    }
                    c_out
                } else {
                    cell
                }
            } else {
                cell
            };

            if vwap_alpha > 0.01 {
                let vf = ((disp_max - vw as f32) / span).clamp(0.01, 0.99);
                vwap_pts.push((idx, vf));
            }
            if let Some(Some(s)) = sma7.get(idx) {
                let sf = ((disp_max - *s as f32) / span).clamp(0.01, 0.99);
                sma_pts.push((idx, sf));
            }
            if let Some(Some(e)) = ema14.get(idx) {
                let ef = ((disp_max - *e as f32) / span).clamp(0.01, 0.99);
                ema_pts.push((idx, ef));
            }
            if let Some(Some((u, l))) = bb20.get(idx) {
                let uf = ((disp_max - *u as f32) / span).clamp(0.01, 0.99);
                let lf = ((disp_max - *l as f32) / span).clamp(0.01, 0.99);
                bb_u_pts.push((idx, uf));
                bb_l_pts.push((idx, lf));
            }
            if let Some(pt) = ichi.get(idx) {
                if let (Some(sa), Some(sb)) = (pt.span_a, pt.span_b) {
                    let af = ((disp_max - sa as f32) / span).clamp(0.0, 1.0);
                    let bf = ((disp_max - sb as f32) / span).clamp(0.0, 1.0);
                    cloud_pts.push((idx, af, bf));
                }
                if let Some(t) = pt.tenkan {
                    let tf = ((disp_max - t as f32) / span).clamp(0.01, 0.99);
                    tenkan_pts.push((idx, tf));
                }
                if let Some(k) = pt.kijun {
                    let kf = ((disp_max - k as f32) / span).clamp(0.01, 0.99);
                    kijun_pts.push((idx, kf));
                }
            }

            candle_row = candle_row.child(cell);

            let v_frac = if agg.vol_sqrt_scale {
                ((c.volume as f32).sqrt() / (max_vol as f32).sqrt()).clamp(0.06, 1.0)
            } else {
                (c.volume as f32 / max_vol as f32).clamp(0.06, 1.0)
            };
            vol_row = vol_row.child(
                div()
                    .flex_1()
                    .h(relative(v_frac))
                    .bg(rgb(if bull { GREEN_BG } else { RED_BG }))
                    .border_t_1()
                    .border_color(rgb(color)),
            );

            let min_gap = (vgrid_step / 2).max(4);
            let is_grid = idx % vgrid_step == 0;
            let is_last = idx + 1 == visible.len() && idx >= min_gap;
            let far_enough = last_labeled_idx
                .map(|prev| idx.saturating_sub(prev) >= min_gap)
                .unwrap_or(true);
            let show_tick = is_grid || (is_last && far_enough);
            if show_tick {
                last_labeled_idx = Some(idx);
            }
            let label = if show_tick {
                fmt_time_hms(c.bucket_start_ns)
            } else {
                String::new()
            };
            x_axis_row = x_axis_row.child(
                div()
                    .relative()
                    .flex_1()
                    .h_full()
                    .child(
                        div()
                            .absolute()
                            .left(px(-18.0))
                            .top(px(2.0))
                            .whitespace_nowrap()
                            .text_size(px(10.0))
                            .text_color(rgb(MUTED))
                            .child(label),
                    ),
            );
        }

        if ichi_alpha > 0.01 && empty_slots > 0 {
            for (k, (sa, sb)) in agg.future_ichimoku_cloud(empty_slots).into_iter().enumerate() {
                let af = ((disp_max - sa.clamp(min_p, max_p) as f32) / span).clamp(0.0, 1.0);
                let bf = ((disp_max - sb.clamp(min_p, max_p) as f32) / span).clamp(0.0, 1.0);
                cloud_pts.push((visible.len() + k, af, bf));
            }
        }

        // Fixed empty margin slots on the right so candles never stretch.
        for _ in 0..empty_slots {
            candle_row = candle_row.child(div().flex_1().h_full());
            vol_row = vol_row.child(div().flex_1().h_full());
            x_axis_row = x_axis_row.child(div().flex_1().h_full());
        }
    }

    // 6-tick Y-axis rail (drag vertically to scale around last close, double-click to reset auto-fit).
    let y_auto_seed_min = disp_min;
    let y_auto_seed_max = disp_max;
    let mut y_axis = div()
        .id("candle-y-axis")
        .relative()
        .w(px(82.0))
        .h_full()
        .pl(px(12.0))
        .border_l_2()
        .border_color(rgb(if anim.y_auto { BORDER } else { AMBER }))
        .cursor_ns_resize()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                if ev.click_count >= 2 {
                    this.chart_anim.y_auto = true;
                    this.chart_anim.y_dragging = false;
                } else {
                    if this.chart_anim.y_auto {
                        this.chart_anim.y_manual_min = y_auto_seed_min;
                        this.chart_anim.y_manual_max = y_auto_seed_max;
                    }
                    this.chart_anim.y_dragging = true;
                    this.chart_anim.y_drag_last_y = f32::from(ev.position.y);
                }
                cx.notify();
            }),
        )
        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _w, cx| {
            if this.chart_anim.y_dragging {
                let ny = f32::from(ev.position.y);
                let dy = ny - this.chart_anim.y_drag_last_y;
                this.chart_anim.y_drag_last_y = ny;
                let center = 0.5 * (this.chart_anim.y_manual_min + this.chart_anim.y_manual_max);
                let anchor = if this.chart_anim.y_last_close > 0.0 {
                    this.chart_anim.y_last_close
                } else {
                    center
                };
                let half = (0.5 * (this.chart_anim.y_manual_max - this.chart_anim.y_manual_min))
                    .max(1.0);
                let factor = (1.0 + dy * 0.008).clamp(0.6, 1.5);
                let new_half = (half * factor).max(1.0);
                this.chart_anim.y_manual_min = anchor - new_half;
                this.chart_anim.y_manual_max = anchor + new_half;
                this.chart_anim.y_auto = false;
                cx.notify();
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _ev: &MouseUpEvent, _w, cx| {
                this.chart_anim.y_dragging = false;
                cx.notify();
            }),
        )
        .flex()
        .flex_col()
        .justify_between()
        .py(px(2.0))
        .text_size(px(10.5))
        .text_color(rgb(MUTED));

    let thumb_frac = if anim.y_auto {
        0.5
    } else {
        let auto_span = (i128::from(max_p) - i128::from(min_p) + 2 * pad).max(1) as f32;
        let cur_span = (anim.y_manual_max - anim.y_manual_min).max(1.0);
        // cur_span smaller (zoomed in / taller candles) => thumb closer to top (0.08).
        (cur_span / (auto_span * 2.0)).clamp(0.08, 0.88)
    };
    let slider_col = if anim.y_dragging {
        ACCENT
    } else if !anim.y_auto {
        AMBER
    } else {
        0x485666
    };
    y_axis = y_axis.child(
        div()
            .id("y-slider-track")
            .absolute()
            .top(px(4.0))
            .bottom(px(4.0))
            .left(px(1.0))
            .w(px(8.0))
            .rounded(px(3.0))
            .bg(rgb(0x1c232d))
            .cursor_ns_resize()
            .child(
                div()
                    .absolute()
                    .top(relative(thumb_frac))
                    .left(px(1.0))
                    .w(px(6.0))
                    .h(px(20.0))
                    .rounded(px(2.5))
                    .bg(rgb(slider_col)),
            ),
    );

    for i in 0..GRID_STEPS {
        let price_at = if has_data {
            let num = (view_max - view_min) * (GRID_STEPS - 1 - i) as i128;
            (view_min + num / (GRID_STEPS - 1) as i128) as i64
        } else {
            0
        };
        y_axis = y_axis.child(if has_data {
            fmt_fixed(price_at, pdec)
        } else {
            "-".to_owned()
        });
    }

    if let Some((last_px, last_frac, last_color)) = last_line_info {
        y_axis = y_axis.child(
            div()
                .absolute()
                .top(relative((last_frac - 0.04).clamp(0.0, 0.90)))
                .left(px(2.0))
                .right(px(2.0))
                .px(px(4.0))
                .py(px(1.0))
                .rounded(px(3.0))
                .bg(rgb(last_color))
                .text_size(px(9.0))
                .text_color(rgb(0x0b0f14))
                .child(fmt_fixed(last_px, pdec)),
        );
    }

    let tf_btn = |id: &'static str, tf: CandleTimeframe, cx: &mut Context<LobPlayground>| {
        let sel = agg.timeframe == tf;
        div()
            .id(id)
            .px(px(6.0))
            .py(px(2.0))
            .rounded(px(3.0))
            .cursor_pointer()
            .bg(rgb(if sel { 0x1f3147 } else { CARD }))
            .border_1()
            .border_color(rgb(if sel { ACCENT } else { BORDER }))
            .text_size(px(10.0))
            .text_color(rgb(if sel { ACCENT } else { MUTED }))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.state.live.candles.set_timeframe(tf);
                cx.notify();
            }))
            .child(tf.label())
    };

    type NavFn = Box<dyn Fn(&mut LobPlayground)>;
    let nav_btn = |id: &'static str,
                   label: String,
                   highlight: bool,
                   on_hit: NavFn,
                   cx: &mut Context<LobPlayground>| {
        div()
            .id(id)
            .px(px(6.0))
            .py(px(2.0))
            .rounded(px(3.0))
            .cursor_pointer()
            .bg(rgb(if highlight { AMBER_BG } else { CARD }))
            .border_1()
            .border_color(rgb(if highlight { AMBER } else { BORDER }))
            .text_size(px(10.0))
            .text_color(rgb(if highlight { AMBER } else { MUTED }))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                on_hit(this);
                cx.notify();
            }))
            .child(label)
    };

    let inspected = visible.last();
    let header_ohlc = inspected
        .map(|c| {
            let bps = candle_change_bps(c);
            let sign = if bps >= 0 { "+" } else { "" };
            let vwap_last = vwap.last().copied().unwrap_or(c.close);
            let bull = c.close >= c.open;
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_size(px(10.0))
                .child(div().text_color(rgb(MUTED)).child(format!(
                    "{} {} {} {}",
                    fmt_fixed(c.open, pdec),
                    fmt_fixed(c.high, pdec),
                    fmt_fixed(c.low, pdec),
                    fmt_fixed(c.close, pdec),
                )))
                .child(div().text_color(rgb(if bull { GREEN } else { RED })).child(
                    format!("{sign}{}.{:02}%", bps / 100, bps.unsigned_abs() % 100),
                ))
                .child(
                    div()
                        .text_color(rgb(VWAP_COLOR))
                        .child(fmt_fixed(vwap_last, pdec)),
                )
                .child(
                    div()
                        .text_color(rgb(MUTED))
                        .child(format!("{}·{}t", c.volume, c.trades)),
                )
        })
        .unwrap_or_else(|| {
            div()
                .text_size(px(10.0))
                .text_color(rgb(MUTED))
                .child("-")
        });

    let live_btn_label = if agg.pan_offset > 0 {
        format!("-{}", agg.pan_offset)
    } else {
        "LIVE".to_owned()
    };

    // Scroll handler: vertical wheel zooms `visible_count`; horizontal wheel pans `pan_offset`.
    let on_scroll = cx.listener(|this, ev: &ScrollEvent, _window, cx| {
        let (dx, dy) = match ev.delta {
            ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
            ScrollDelta::Lines(p) => (p.x * 16.0, p.y * 16.0),
        };
        if dx.abs() > dy.abs() && dx.abs() > 1.0 {
            if dx > 0.0 {
                this.state.live.candles.pan_older(3);
            } else {
                this.state.live.candles.pan_newer(3);
            }
            cx.notify();
        } else if dy.abs() > 1.0 {
            if dy > 0.0 {
                this.state.live.candles.zoom_in(6);
            } else {
                this.state.live.candles.zoom_out(6);
            }
            cx.notify();
        }
    });

    let ind_btn = |id: &'static str,
                   label: &'static str,
                   active: bool,
                   color: u32,
                   on_hit: NavFn,
                   cx: &mut Context<LobPlayground>| {
        div()
            .id(id)
            .px(px(5.0))
            .py(px(2.0))
            .rounded(px(3.0))
            .cursor_pointer()
            .bg(rgb(if active { 0x1a2230 } else { CARD }))
            .border_1()
            .border_color(rgb(if active { color } else { BORDER }))
            .text_size(px(9.0))
            .text_color(rgb(if active { color } else { MUTED }))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                on_hit(this);
                cx.notify();
            }))
            .child(label)
    };

    let ind_bar = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .child(ind_btn(
            "ind-vwap",
            "VWAP",
            ind.vwap,
            VWAP_COLOR,
            Box::new(|this| this.state.live.candles.indicators.vwap = !this.state.live.candles.indicators.vwap),
            cx,
        ))
        .child(ind_btn(
            "ind-sma7",
            "SMA7",
            ind.sma7,
            SMA_COLOR,
            Box::new(|this| this.state.live.candles.indicators.sma7 = !this.state.live.candles.indicators.sma7),
            cx,
        ))
        .child(ind_btn(
            "ind-ema14",
            "EMA14",
            ind.ema14,
            EMA_COLOR,
            Box::new(|this| this.state.live.candles.indicators.ema14 = !this.state.live.candles.indicators.ema14),
            cx,
        ))
        .child(ind_btn(
            "ind-bb20",
            "BB20",
            ind.bb20,
            BB_COLOR,
            Box::new(|this| this.state.live.candles.indicators.bb20 = !this.state.live.candles.indicators.bb20),
            cx,
        ))
        .child(ind_btn(
            "ind-ichi",
            "ICHI",
            ind.ichimoku,
            ICHI_KIJUN_COLOR,
            Box::new(|this| {
                this.state.live.candles.indicators.ichimoku =
                    !this.state.live.candles.indicators.ichimoku
            }),
            cx,
        ))
        .child(ind_btn(
            "ind-rsi14",
            "RSI14",
            ind.rsi14,
            ACCENT,
            Box::new(|this| this.state.live.candles.indicators.rsi14 = !this.state.live.candles.indicators.rsi14),
            cx,
        ))
        .child(ind_btn(
            "ind-bub",
            "BUB",
            ind.bubbles,
            GREEN,
            Box::new(|this| {
                this.state.live.candles.indicators.bubbles =
                    !this.state.live.candles.indicators.bubbles
            }),
            cx,
        ))
        .child(ind_btn(
            "ind-cvd",
            "CVD",
            ind.cvd,
            ACCENT,
            Box::new(|this| {
                this.state.live.candles.indicators.cvd = !this.state.live.candles.indicators.cvd
            }),
            cx,
        ))
        .child(ind_btn(
            "ind-fit",
            "Fit",
            agg.fit_indicators,
            AMBER,
            Box::new(|this| {
                this.state.live.candles.fit_indicators = !this.state.live.candles.fit_indicators
            }),
            cx,
        ));

    let rsi_panel = if rsi14_alpha > 0.01 {
        let mut rsi_pts: Vec<(usize, f32)> = Vec::new();
        for (idx, val_opt) in rsi14.iter().enumerate() {
            if let Some(v) = val_opt {
                let frac = (1.0 - (*v as f32 / 100.0)).clamp(0.04, 0.96);
                rsi_pts.push((idx, frac));
            }
        }
        let rsi_row = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                div()
                    .absolute()
                    .top(relative(0.30))
                    .left_0()
                    .right_0()
                    .h(px(1.0))
                    .bg(rgb(0x4d2a2e)),
            )
            .child(
                div()
                    .absolute()
                    .top(relative(0.70))
                    .left_0()
                    .right_0()
                    .h(px(1.0))
                    .bg(rgb(0x1f472c)),
            )
            .child(
                canvas(
                    move |_bounds, _window, _cx| (),
                    move |bounds, _state, window, _cx| {
                        paint_polyline(
                            window,
                            bounds,
                            total_slots,
                            &rsi_pts,
                            EMA_COLOR,
                            1.5,
                            rsi14_alpha,
                        );
                    },
                )
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .right_0(),
            );
        let rsi_last = rsi14
            .iter()
            .rev()
            .find_map(|v| *v)
            .map(|v| format!("{v}"))
            .unwrap_or_else(|| "-".to_owned());
        Some(
            div()
                .w_full()
                .h(px(64.0))
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded(px(4.0))
                .flex()
                .flex_row()
                .child(rsi_row)
                .child(
                    div()
                        .w(px(74.0))
                        .h_full()
                        .pl(px(6.0))
                        .border_l_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .items_center()
                        .text_size(px(10.0))
                        .text_color(rgb(EMA_COLOR))
                        .child(rsi_last),
                ),
        )
    } else {
        None
    };

    let mut mode_bar = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(3.0))
        .child(ind_btn(
            "mode-cnd",
            "CND",
            !is_fp,
            ACCENT,
            Box::new(|this| this.state.live.candles.chart_mode = ChartMode::Candles),
            cx,
        ))
        .child(ind_btn(
            "mode-fp",
            "FP",
            is_fp,
            AMBER,
            Box::new(|this| this.state.live.candles.chart_mode = ChartMode::Footprint),
            cx,
        ));
    if is_fp {
        for (id, lbl, ticks) in [
            ("fp-1", "1t", 1i64),
            ("fp-5", "5t", 5),
            ("fp-10", "10t", 10),
            ("fp-50", "50t", 50),
        ] {
            mode_bar = mode_bar.child(ind_btn(
                id,
                lbl,
                fp_bin == ticks,
                AMBER,
                Box::new(move |this| this.state.live.candles.footprint_bin_ticks = ticks),
                cx,
            ));
        }
    }

    let mut card = panel_card()
        .w_full()
        .flex_1()
        .min_h(px(280.0))
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(div().text_size(px(11.0)).text_color(rgb(TEXT)).child(format!(
                            "{}/{} v{}",
                            agg.candles.len(),
                            crate::state::MAX_CANDLES,
                            agg.visible_count
                        )))
                        .child(header_ohlc),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(mode_bar)
                        .child(ind_bar)
                        .child(nav_btn(
                            "c-older",
                            "←".to_owned(),
                            false,
                            Box::new(|this| this.state.live.candles.pan_older(10)),
                            cx,
                        ))
                        .child(nav_btn(
                            "c-newer",
                            "→".to_owned(),
                            false,
                            Box::new(|this| this.state.live.candles.pan_newer(10)),
                            cx,
                        ))
                        .child(nav_btn(
                            "c-live",
                            live_btn_label,
                            agg.pan_offset > 0,
                            Box::new(|this| this.state.live.candles.jump_to_live()),
                            cx,
                        ))
                        .child(nav_btn(
                            "c-zin",
                            "-".to_owned(),
                            false,
                            Box::new(|this| this.state.live.candles.zoom_out(10)),
                            cx,
                        ))
                        .child(nav_btn(
                            "c-zout",
                            "+".to_owned(),
                            false,
                            Box::new(|this| this.state.live.candles.zoom_in(10)),
                            cx,
                        ))
                        .child(nav_btn(
                            "y-zoom-out",
                            "↕-".to_owned(),
                            false,
                            Box::new(move |this| {
                                if this.chart_anim.y_auto {
                                    this.chart_anim.y_manual_min = y_auto_seed_min;
                                    this.chart_anim.y_manual_max = y_auto_seed_max;
                                }
                                let center = 0.5
                                    * (this.chart_anim.y_manual_min
                                        + this.chart_anim.y_manual_max);
                                let anchor = if this.chart_anim.y_last_close > 0.0 {
                                    this.chart_anim.y_last_close
                                } else {
                                    center
                                };
                                let half = (0.5
                                    * (this.chart_anim.y_manual_max
                                        - this.chart_anim.y_manual_min))
                                    .max(1.0)
                                    * 1.25;
                                this.chart_anim.y_manual_min = anchor - half;
                                this.chart_anim.y_manual_max = anchor + half;
                                this.chart_anim.y_auto = false;
                            }),
                            cx,
                        ))
                        .child(nav_btn(
                            "y-zoom-in",
                            "↕+".to_owned(),
                            false,
                            Box::new(move |this| {
                                if this.chart_anim.y_auto {
                                    this.chart_anim.y_manual_min = y_auto_seed_min;
                                    this.chart_anim.y_manual_max = y_auto_seed_max;
                                }
                                let center = 0.5
                                    * (this.chart_anim.y_manual_min
                                        + this.chart_anim.y_manual_max);
                                let anchor = if this.chart_anim.y_last_close > 0.0 {
                                    this.chart_anim.y_last_close
                                } else {
                                    center
                                };
                                let half = ((0.5
                                    * (this.chart_anim.y_manual_max
                                        - this.chart_anim.y_manual_min))
                                    .max(1.0)
                                    * 0.80)
                                    .max(1.0);
                                this.chart_anim.y_manual_min = anchor - half;
                                this.chart_anim.y_manual_max = anchor + half;
                                this.chart_anim.y_auto = false;
                            }),
                            cx,
                        ))
                        .child(nav_btn(
                            "y-rst",
                            "Rst Y".to_owned(),
                            !anim.y_auto,
                            Box::new(|this| {
                                this.chart_anim.y_auto = true;
                                this.chart_anim.y_dragging = false;
                            }),
                            cx,
                        ))
                        .child(tf_btn("tf-1s", CandleTimeframe::S1, cx))
                        .child(tf_btn("tf-5s", CandleTimeframe::S5, cx))
                        .child(tf_btn("tf-1m", CandleTimeframe::M1, cx)),
                ),
        )
        .child(
            div()
                .id("candle-plot-area")
                .w_full()
                .flex_1()
                .min_h(px(220.0))
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded(px(4.0))
                .flex()
                .flex_row()
                .cursor_grab()
                .on_scroll(on_scroll)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _w, cx| {
                        this.chart_anim.x_dragging = true;
                        this.chart_anim.x_drag_last_x = f32::from(ev.position.x);
                        this.chart_anim.x_drag_last_y = f32::from(ev.position.y);
                        this.chart_anim.x_drag_accum = 0.0;
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _w, cx| {
                    if this.chart_anim.y_dragging {
                        let ny = f32::from(ev.position.y);
                        let dy = ny - this.chart_anim.y_drag_last_y;
                        this.chart_anim.y_drag_last_y = ny;
                        let center =
                            0.5 * (this.chart_anim.y_manual_min + this.chart_anim.y_manual_max);
                        let anchor = if this.chart_anim.y_last_close > 0.0 {
                            this.chart_anim.y_last_close
                        } else {
                            center
                        };
                        let half = (0.5
                            * (this.chart_anim.y_manual_max - this.chart_anim.y_manual_min))
                            .max(1.0);
                        let factor = (1.0 + dy * 0.008).clamp(0.6, 1.5);
                        let new_half = (half * factor).max(1.0);
                        this.chart_anim.y_manual_min = anchor - new_half;
                        this.chart_anim.y_manual_max = anchor + new_half;
                        this.chart_anim.y_auto = false;
                        cx.notify();
                    } else if this.chart_anim.x_dragging {
                        let nx = f32::from(ev.position.x);
                        let ny = f32::from(ev.position.y);
                        let dx = nx - this.chart_anim.x_drag_last_x;
                        let dy = ny - this.chart_anim.x_drag_last_y;
                        this.chart_anim.x_drag_last_x = nx;
                        this.chart_anim.x_drag_last_y = ny;
                        this.chart_anim.x_drag_accum += dx;
                        let step = 7.0;
                        let mut changed = false;
                        if this.chart_anim.x_drag_accum >= step {
                            let n = (this.chart_anim.x_drag_accum / step) as usize;
                            this.chart_anim.x_drag_accum -= n as f32 * step;
                            this.state.live.candles.pan_older(n);
                            changed = true;
                        } else if this.chart_anim.x_drag_accum <= -step {
                            let n = (-this.chart_anim.x_drag_accum / step) as usize;
                            this.chart_anim.x_drag_accum += n as f32 * step;
                            this.state.live.candles.pan_newer(n);
                            changed = true;
                        }
                        if !this.chart_anim.y_auto && dy.abs() > 0.5 {
                            let sp = (this.chart_anim.y_manual_max - this.chart_anim.y_manual_min)
                                .max(2.0);
                            let shift = (dy / 260.0) * sp;
                            this.chart_anim.y_manual_min += shift;
                            this.chart_anim.y_manual_max += shift;
                            changed = true;
                        }
                        if changed {
                            cx.notify();
                        }
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _ev: &MouseUpEvent, _w, cx| {
                        this.chart_anim.x_dragging = false;
                        this.chart_anim.x_drag_accum = 0.0;
                        this.chart_anim.y_dragging = false;
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(grid_layer)
                        .child(
                            canvas(
                                move |_bounds, _window, _cx| (),
                                move |bounds, _state, window, _cx| {
                                    if cloud_pts.len() < 2 || total_slots == 0 || ichi_alpha <= 0.01
                                    {
                                        return;
                                    }
                                    let w = f32::from(bounds.size.width);
                                    let h = f32::from(bounds.size.height);
                                    let x0 = f32::from(bounds.origin.x);
                                    let y0 = f32::from(bounds.origin.y);
                                    let slot_w = w / total_slots as f32;
                                    let bull_fill = scale_rgba_alpha(ICHI_CLOUD_BULL_A, ichi_alpha);
                                    let bear_fill = scale_rgba_alpha(ICHI_CLOUD_BEAR_A, ichi_alpha);

                                    for pair in cloud_pts.windows(2) {
                                        let (i0, a0, b0) = pair[0];
                                        let (i1, a1, b1) = pair[1];
                                        if i1 != i0 + 1 {
                                            continue;
                                        }
                                        let px0 = x0 + (i0 as f32 + 0.5) * slot_w;
                                        let px1 = x0 + (i1 as f32 + 0.5) * slot_w;
                                        let ya0 = y0 + a0 * h;
                                        let yb0 = y0 + b0 * h;
                                        let ya1 = y0 + a1 * h;
                                        let yb1 = y0 + b1 * h;
                                        let d0 = yb0 - ya0;
                                        let d1 = yb1 - ya1;

                                        if d0 * d1 < 0.0 {
                                            let t = d0.abs() / (d0.abs() + d1.abs());
                                            let xm = px0 + (px1 - px0) * t;
                                            let ym = ya0 + (ya1 - ya0) * t;

                                            let mut b1 = PathBuilder::fill();
                                            b1.move_to(point(px(px0), px(ya0)));
                                            b1.line_to(point(px(xm), px(ym)));
                                            b1.line_to(point(px(px0), px(yb0)));
                                            b1.close();
                                            if let Ok(path) = b1.build() {
                                                window.paint_path(
                                                    path,
                                                    rgba(if d0 >= 0.0 { bull_fill } else { bear_fill }),
                                                );
                                            }

                                            let mut b2 = PathBuilder::fill();
                                            b2.move_to(point(px(xm), px(ym)));
                                            b2.line_to(point(px(px1), px(ya1)));
                                            b2.line_to(point(px(px1), px(yb1)));
                                            b2.close();
                                            if let Ok(path) = b2.build() {
                                                window.paint_path(
                                                    path,
                                                    rgba(if d1 >= 0.0 { bull_fill } else { bear_fill }),
                                                );
                                            }
                                        } else {
                                            let mut b = PathBuilder::fill();
                                            b.move_to(point(px(px0), px(ya0)));
                                            b.line_to(point(px(px1), px(ya1)));
                                            b.line_to(point(px(px1), px(yb1)));
                                            b.line_to(point(px(px0), px(yb0)));
                                            b.close();
                                            if let Ok(path) = b.build() {
                                                window.paint_path(
                                                    path,
                                                    rgba(if d0 + d1 >= 0.0 {
                                                        bull_fill
                                                    } else {
                                                        bear_fill
                                                    }),
                                                );
                                            }
                                        }
                                    }

                                    let span_a_pts: Vec<(usize, f32)> =
                                        cloud_pts.iter().map(|&(i, a, _)| (i, a)).collect();
                                    let span_b_pts: Vec<(usize, f32)> =
                                        cloud_pts.iter().map(|&(i, _, b)| (i, b)).collect();
                                    let edge_alpha = 0.56 * ichi_alpha;
                                    paint_polyline(
                                        window,
                                        bounds,
                                        total_slots,
                                        &span_a_pts,
                                        ICHI_SPAN_A_STROKE,
                                        1.0,
                                        edge_alpha,
                                    );
                                    paint_polyline(
                                        window,
                                        bounds,
                                        total_slots,
                                        &span_b_pts,
                                        ICHI_SPAN_B_STROKE,
                                        1.0,
                                        edge_alpha,
                                    );
                                },
                            )
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .right_0(),
                        )
                        .child(candle_row)
                        .child(
                            canvas(
                                move |_bounds, _window, _cx| (),
                                move |bounds, _state, window, _cx| {
                                    if is_fp {
                                        order_flow_charts::paint_footprint_bars(
                                            window,
                                            bounds,
                                            total_slots,
                                            view_max,
                                            span,
                                            fp_bin,
                                            &fp_bars,
                                        );
                                    } else {
                                        if bb20_alpha > 0.01
                                            && bb_u_pts.len() >= 2
                                            && bb_u_pts.len() == bb_l_pts.len()
                                            && total_slots > 0
                                        {
                                            let w = f32::from(bounds.size.width);
                                            let h = f32::from(bounds.size.height);
                                            let x0 = f32::from(bounds.origin.x);
                                            let y0 = f32::from(bounds.origin.y);
                                            let slot_w = w / total_slots as f32;
                                            let fill_col = scale_rgba_alpha(
                                                (BB_COLOR << 8) | 0x14,
                                                bb20_alpha,
                                            );
                                            for i in 0..(bb_u_pts.len() - 1) {
                                                let (i0, u0) = bb_u_pts[i];
                                                let (i1, u1) = bb_u_pts[i + 1];
                                                if i1 != i0 + 1 {
                                                    continue;
                                                }
                                                let l0 = bb_l_pts[i].1;
                                                let l1 = bb_l_pts[i + 1].1;
                                                let px0 = x0 + (i0 as f32 + 0.5) * slot_w;
                                                let px1 = x0 + (i1 as f32 + 0.5) * slot_w;
                                                let mut fb = PathBuilder::fill();
                                                fb.move_to(point(px(px0), px(y0 + u0 * h)));
                                                fb.line_to(point(px(px1), px(y0 + u1 * h)));
                                                fb.line_to(point(px(px1), px(y0 + l1 * h)));
                                                fb.line_to(point(px(px0), px(y0 + l0 * h)));
                                                fb.close();
                                                if let Ok(path) = fb.build() {
                                                    window.paint_path(path, rgba(fill_col));
                                                }
                                            }
                                        }
                                        paint_polyline(
                                            window,
                                            bounds,
                                            total_slots,
                                            &bb_u_pts,
                                            BB_COLOR,
                                            1.2,
                                            bb20_alpha,
                                        );
                                        paint_polyline(
                                            window,
                                            bounds,
                                            total_slots,
                                            &bb_l_pts,
                                            BB_COLOR,
                                            1.2,
                                            bb20_alpha,
                                        );
                                        paint_polyline(
                                            window,
                                            bounds,
                                            total_slots,
                                            &vwap_pts,
                                            VWAP_COLOR,
                                            1.5,
                                            vwap_alpha,
                                        );
                                        paint_polyline(
                                            window,
                                            bounds,
                                            total_slots,
                                            &sma_pts,
                                            SMA_COLOR,
                                            1.5,
                                            sma7_alpha,
                                        );
                                        paint_polyline(
                                            window,
                                            bounds,
                                            total_slots,
                                            &ema_pts,
                                            EMA_COLOR,
                                            1.5,
                                            ema14_alpha,
                                        );
                                        paint_polyline(
                                            window,
                                            bounds,
                                            total_slots,
                                            &tenkan_pts,
                                            ICHI_TENKAN_COLOR,
                                            1.4,
                                            ichi_alpha,
                                        );
                                        paint_polyline(
                                            window,
                                            bounds,
                                            total_slots,
                                            &kijun_pts,
                                            ICHI_KIJUN_COLOR,
                                            1.4,
                                            ichi_alpha,
                                        );
                                    }
                                    if !bubbles.is_empty() {
                                        order_flow_charts::paint_bubbles(
                                            window,
                                            bounds,
                                            total_slots,
                                            view_min,
                                            span,
                                            view_max,
                                            &bubbles,
                                        );
                                    }
                                    if let Some(b) = bracket {
                                        let w = f32::from(bounds.size.width);
                                        let h = f32::from(bounds.size.height);
                                        let x0 = f32::from(bounds.origin.x);
                                        let y0 = f32::from(bounds.origin.y);
                                        let lx = x0 + w * 0.45;
                                        let rx = x0 + w;
                                        let y_of = |p: i64| {
                                            y0 + ((disp_max - p as f32) / span).clamp(0.01, 0.99)
                                                * h
                                        };
                                        let ye = y_of(b.entry_price);
                                        let ytp = y_of(b.tp_price);
                                        let ysl = y_of(b.sl_price);
                                        let (tp_fill, sl_fill) = if b.is_preview {
                                            (0x3fb95018u32, 0xf8514918u32)
                                        } else {
                                            (0x3fb9502au32, 0xf851492au32)
                                        };
                                        let mut paint_zone =
                                            |ya: f32, yb: f32, fill_c: u32, stroke_c: u32| {
                                                let ty = ya.min(yb);
                                                let by = ya.max(yb);
                                                let mut fb = PathBuilder::fill();
                                                fb.move_to(point(px(lx), px(ty)));
                                                fb.line_to(point(px(rx), px(ty)));
                                                fb.line_to(point(px(rx), px(by)));
                                                fb.line_to(point(px(lx), px(by)));
                                                fb.close();
                                                if let Ok(path) = fb.build() {
                                                    window.paint_path(path, rgba(fill_c));
                                                }
                                                let mut sb = PathBuilder::stroke(px(1.0));
                                                sb.move_to(point(px(lx), px(ya)));
                                                sb.line_to(point(px(rx), px(ya)));
                                                sb.move_to(point(px(lx), px(yb)));
                                                sb.line_to(point(px(rx), px(yb)));
                                                if let Ok(path) = sb.build() {
                                                    window.paint_path(path, rgba(stroke_c));
                                                }
                                            };
                                        paint_zone(ye, ytp, tp_fill, 0x3fb950aa);
                                        paint_zone(ye, ysl, sl_fill, 0xf85149aa);
                                        let mut eb = PathBuilder::stroke(px(1.5));
                                        eb.move_to(point(px(lx), px(ye)));
                                        eb.line_to(point(px(rx), px(ye)));
                                        if let Ok(path) = eb.build() {
                                            window.paint_path(path, rgba(0x58a6ffcc));
                                        }
                                    }
                                },
                            )
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .right_0(),
                        ),
                )
                .child(y_axis),
        )
        .child(
            div()
                .w_full()
                .h(px(58.0))
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded(px(4.0))
                .flex()
                .flex_row()
                .child(vol_row)
                .child(
                    div()
                        .id("vol-scale-toggle")
                        .w(px(76.0))
                        .h_full()
                        .pl(px(6.0))
                        .border_l_1()
                        .border_color(rgb(BORDER))
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap(px(2.0))
                        .text_size(px(10.0))
                        .on_click(cx.listener(|this, _ev, _w, cx| {
                            this.state.live.candles.vol_sqrt_scale =
                                !this.state.live.candles.vol_sqrt_scale;
                            cx.notify();
                        }))
                        .child(div().text_color(rgb(MUTED)).child(format!("{max_vol}")))
                        .child(
                            div()
                                .text_color(rgb(if agg.vol_sqrt_scale { ACCENT } else { MUTED }))
                                .child(if agg.vol_sqrt_scale { "√ SCALE" } else { "LIN" }),
                        ),
                ),
        );
    if is_fp {
        card = card.child(order_flow_charts::render_footprint_delta_strip(
            &fp_bars_for_strip,
            total_slots,
        ));
    }
    if cvd_alpha > 0.01 {
        card = card.child(order_flow_charts::render_cvd_panel(
            cvd_series,
            total_slots,
            cvd_alpha,
        ));
    }
    if let Some(panel) = rsi_panel {
        card = card.child(panel);
    }
    if needs_anim {
        window.request_animation_frame();
    }
    card.child(
        div()
            .w_full()
            .h(px(16.0))
            .flex()
            .flex_row()
            .child(x_axis_row)
            .child(
                div()
                    .id("y-auto-badge")
                    .w(px(76.0))
                    .pl(px(6.0))
                    .cursor_pointer()
                    .text_size(px(10.0))
                    .text_color(rgb(if anim.y_auto && agg.auto_follow {
                        MUTED
                    } else {
                        AMBER
                    }))
                    .on_click(cx.listener(|this, _ev, _w, cx| {
                        this.chart_anim.y_auto = true;
                        this.state.live.candles.jump_to_live();
                        cx.notify();
                    }))
                    .child(if !anim.y_auto {
                        "MAN"
                    } else if agg.auto_follow {
                        "AUTO"
                    } else {
                        "PAUSED"
                    }),
            ),
    )
}
