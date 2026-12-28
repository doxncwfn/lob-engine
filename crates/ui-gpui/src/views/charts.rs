use crate::LobPlayground;
use crate::state::{
    CandleAggregator, CandleTimeframe, SparkSample, candle_change_bps, cumulative_depth, fmt_fixed,
    fmt_time_hms,
};
use crate::views::{
    ACCENT, AMBER, AMBER_BG, BORDER, CARD, GREEN, GREEN_BG, MUTED, RED, RED_BG, TEXT, panel_card,
};
use gpui::{
    Bounds, Context, IntoElement, PathBuilder, Pixels, ScrollDelta, ScrollEvent, Window, canvas,
    div, point, prelude::*, px, relative, rgb, rgba,
};
use lob_book::BookLevel;
use std::collections::VecDeque;

const GRID_COLOR: u32 = 0x1c232d;
const VWAP_COLOR: u32 = 0xbc8cff;
const SMA_COLOR: u32 = 0xe3b341;
const EMA_COLOR: u32 = 0x39c5cf;
const BB_COLOR: u32 = 0x58a6ff;
const ICHI_TENKAN_COLOR: u32 = 0x4ea8de;
const ICHI_KIJUN_COLOR: u32 = 0xf0883e;
const ICHI_CLOUD_BULL_A: u32 = 0x1e6b3a38;
const ICHI_CLOUD_BEAR_A: u32 = 0x8a2c3238;

/// Paint a connected polyline across a fixed-slot chart area.
fn paint_polyline(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    total_slots: usize,
    pts: &[(usize, f32)],
    color: u32,
    width: f32,
) {
    if pts.len() < 2 || total_slots == 0 {
        return;
    }
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let x0 = f32::from(bounds.origin.x);
    let y0 = f32::from(bounds.origin.y);
    let slot_w = w / total_slots as f32;

    let mut builder = PathBuilder::stroke(px(width));
    let mut prev_idx: Option<usize> = None;
    for &(idx, y_frac) in pts {
        let x = x0 + (idx as f32 + 0.5) * slot_w;
        let y = y0 + y_frac.clamp(0.0, 1.0) * h;
        let p = point(px(x), px(y));
        if prev_idx.map(|pi| idx == pi + 1).unwrap_or(false) {
            builder.line_to(p);
        } else {
            builder.move_to(p);
        }
        prev_idx = Some(idx);
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, rgb(color));
    }
}

/// 1. Stepped cumulative liquidity depth chart around mid, highlighting largest single-level
///    walls on each side.
pub fn render_cumulative_depth(
    asks: &[BookLevel],
    bids: &[BookLevel],
    pdec: u8,
    qdec: u8,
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

    let mut bid_bars = div()
        .w(relative(0.5))
        .h_full()
        .flex()
        .flex_row()
        .items_end()
        .gap(px(1.0));
    for &(px_val, cum_q) in bid_curve.iter().rev() {
        let h_frac = (cum_q as f32 / max_cum as f32).clamp(0.04, 1.0);
        let is_wall = bid_wall_px == Some(px_val);
        bid_bars = bid_bars.child(
            div()
                .flex_1()
                .h(relative(h_frac))
                .bg(rgb(if is_wall { GREEN } else { GREEN_BG }))
                .border_t_1()
                .border_color(rgb(GREEN)),
        );
    }

    let mut ask_bars = div()
        .w(relative(0.5))
        .h_full()
        .flex()
        .flex_row()
        .items_end()
        .gap(px(1.0));
    for &(px_val, cum_q) in &ask_curve {
        let h_frac = (cum_q as f32 / max_cum as f32).clamp(0.04, 1.0);
        let is_wall = ask_wall_px == Some(px_val);
        ask_bars = ask_bars.child(
            div()
                .flex_1()
                .h(relative(h_frac))
                .bg(rgb(if is_wall { RED } else { RED_BG }))
                .border_t_1()
                .border_color(rgb(RED)),
        );
    }

    let wall_summary = format!(
        "Walls: B@{} / A@{}",
        bid_wall_px
            .map(|p| fmt_fixed(p, pdec))
            .unwrap_or_else(|| "-".to_owned()),
        ask_wall_px
            .map(|p| fmt_fixed(p, pdec))
            .unwrap_or_else(|| "-".to_owned()),
    );

    panel_card()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .text_size(px(11.0))
                .child(div().text_color(rgb(TEXT)).child("Depth 15L"))
                .child(
                    div()
                        .text_color(rgb(MUTED))
                        .child(format!("max {}", fmt_fixed(max_cum, qdec))),
                ),
        )
        .child(
            div()
                .w_full()
                .flex_1()
                .min_h(px(120.0))
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded(px(4.0))
                .px(px(2.0))
                .pt(px(4.0))
                .flex()
                .flex_row()
                .gap(px(2.0))
                .child(bid_bars)
                .child(ask_bars),
        )
        .child(
            div()
                .text_size(px(10.0))
                .text_color(rgb(MUTED))
                .child(wall_summary),
        )
}

/// 2. Responsive sparkline plotting `mid` vs `microprice` (top) and signed `Top-5 OBI` bars (bottom).
pub fn render_sparkline(samples: &VecDeque<SparkSample>, pdec: u8) -> impl IntoElement {
    let mut min_p = i64::MAX;
    let mut max_p = i64::MIN;
    for s in samples {
        let mid_ppm = s.mid_x2.saturating_mul(500_000);
        min_p = min_p.min(mid_ppm).min(s.micro_ppm);
        max_p = max_p.max(mid_ppm).max(s.micro_ppm);
    }
    let span = (i128::from(max_p) - i128::from(min_p)).max(1) as f32;

    let mut line_plot = div()
        .w_full()
        .flex_1()
        .min_h(px(76.0))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded(px(4.0))
        .flex()
        .flex_row()
        .px(px(2.0));

    let mut obi_plot = div()
        .w_full()
        .h(px(48.0))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded(px(4.0))
        .flex()
        .flex_row()
        .items_center()
        .px(px(2.0));

    for s in samples {
        let mid_ppm = s.mid_x2.saturating_mul(500_000);
        let mid_norm = ((i128::from(mid_ppm) - i128::from(min_p)) as f32 / span).clamp(0.06, 0.94);
        let mic_norm =
            ((i128::from(s.micro_ppm) - i128::from(min_p)) as f32 / span).clamp(0.06, 0.94);

        line_plot = line_plot.child(
            div()
                .relative()
                .flex_1()
                .h_full()
                .child(
                    div()
                        .absolute()
                        .top(relative(1.0 - mid_norm))
                        .left_0()
                        .right_0()
                        .h(px(2.0))
                        .bg(rgb(ACCENT)),
                )
                .child(
                    div()
                        .absolute()
                        .top(relative(1.0 - mic_norm))
                        .left_0()
                        .right_0()
                        .h(px(2.0))
                        .bg(rgb(AMBER)),
                ),
        );

        let obi_abs = (s.obi_ppm.unsigned_abs() as f32 / 1_000_000.0).clamp(0.05, 1.0);
        let is_pos = s.obi_ppm >= 0;
        obi_plot = obi_plot.child(
            div()
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .child(
                    div().h(relative(0.5)).w_full().flex().items_end().child(
                        div()
                            .w_full()
                            .h(relative(if is_pos { obi_abs } else { 0.0 }))
                            .bg(rgb(GREEN)),
                    ),
                )
                .child(
                    div().h(relative(0.5)).w_full().flex().items_start().child(
                        div()
                            .w_full()
                            .h(relative(if is_pos { 0.0 } else { obi_abs }))
                            .bg(rgb(RED)),
                    ),
                ),
        );
    }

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
        .gap(px(6.0))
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
                        .child(div().text_color(rgb(AMBER)).child("Microprice"))
                        .child(div().text_color(rgb(MUTED)).child("+ OBI (60t)")),
                )
                .child(div().text_color(rgb(MUTED)).child(range_txt)),
        )
        .child(line_plot)
        .child(obi_plot)
}

/// 3. TradingView-style fixed-slot OHLC candlestick chart with subtle gridlines,
///    6-tick Y-axis + live last-price pill/line, VWAP overlay, X-axis time rail,
///    aligned Volume histogram, and pan/zoom/time-scrub controls.
pub fn render_mini_candles(
    agg: &CandleAggregator,
    pdec: u8,
    cx: &mut Context<LobPlayground>,
) -> impl IntoElement {
    let visible = agg.visible_candles();
    let ind = agg.indicators;
    let vwap = agg.visible_vwap_ticks();
    let sma7 = if ind.sma7 {
        agg.visible_sma_ticks(7)
    } else {
        Vec::new()
    };
    let ema14 = if ind.ema14 {
        agg.visible_ema_ticks(14)
    } else {
        Vec::new()
    };
    let bb20 = if ind.bb20 {
        agg.visible_bollinger_ticks(20)
    } else {
        Vec::new()
    };
    let ichi = if ind.ichimoku {
        agg.visible_ichimoku_ticks()
    } else {
        Vec::new()
    };
    let rsi14 = if ind.rsi14 {
        agg.visible_rsi(14)
    } else {
        Vec::new()
    };
    let total_slots = agg.visible_count.max(1);
    let empty_slots = total_slots.saturating_sub(visible.len());
    let has_data = !visible.is_empty();

    let mut min_p = i64::MAX;
    let mut max_p = i64::MIN;
    let mut max_vol = 1i64;
    for (idx, (c, &vw)) in visible.iter().zip(vwap.iter()).enumerate() {
        min_p = min_p.min(c.low);
        max_p = max_p.max(c.high);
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
        max_vol = max_vol.max(c.volume);
    }
    if !has_data {
        min_p = 0;
        max_p = 100;
    }
    let raw_span = i128::from(max_p) - i128::from(min_p);
    // Add ~8% top/bottom padding so extreme wicks & pills never clip.
    let pad = (raw_span / 12).max(1);
    let view_min = i128::from(min_p) - pad;
    let view_max = i128::from(max_p) + pad;
    let span = (view_max - view_min).max(1) as f32;

    // 6 evenly spaced grid fractions (0.0 = top / view_max, 1.0 = bottom / view_min).
    const GRID_STEPS: usize = 6;
    let vgrid_step = (total_slots / 6).max(5);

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
    let last_candle = agg.candles.last().copied();
    let last_line_info = last_candle.map(|c| {
        let frac = ((view_max - i128::from(c.close)) as f32 / span).clamp(0.02, 0.98);
        let bull = c.close >= c.open;
        (c.close, frac, if bull { GREEN } else { RED })
    });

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
    let mut cloud_segs: Vec<(usize, f32, f32, bool)> = Vec::new();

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

            let cell = div()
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
                );

            if ind.vwap {
                let vf = ((view_max - i128::from(vw)) as f32 / span).clamp(0.01, 0.99);
                vwap_pts.push((idx, vf));
            }
            if let Some(Some(s)) = sma7.get(idx) {
                let sf = ((view_max - i128::from(*s)) as f32 / span).clamp(0.01, 0.99);
                sma_pts.push((idx, sf));
            }
            if let Some(Some(e)) = ema14.get(idx) {
                let ef = ((view_max - i128::from(*e)) as f32 / span).clamp(0.01, 0.99);
                ema_pts.push((idx, ef));
            }
            if let Some(Some((u, l))) = bb20.get(idx) {
                let uf = ((view_max - i128::from(*u)) as f32 / span).clamp(0.01, 0.99);
                let lf = ((view_max - i128::from(*l)) as f32 / span).clamp(0.01, 0.99);
                bb_u_pts.push((idx, uf));
                bb_l_pts.push((idx, lf));
            }
            if let Some(pt) = ichi.get(idx) {
                if let (Some(sa), Some(sb)) = (pt.span_a, pt.span_b) {
                    let top_p = sa.max(sb);
                    let bot_p = sa.min(sb);
                    let tf = ((view_max - i128::from(top_p)) as f32 / span).clamp(0.0, 0.99);
                    let bf = ((view_max - i128::from(bot_p)) as f32 / span).clamp(0.01, 1.0);
                    cloud_segs.push((idx, tf, bf, sa >= sb));
                }
                if let Some(t) = pt.tenkan {
                    let tf = ((view_max - i128::from(t)) as f32 / span).clamp(0.01, 0.99);
                    tenkan_pts.push((idx, tf));
                }
                if let Some(k) = pt.kijun {
                    let kf = ((view_max - i128::from(k)) as f32 / span).clamp(0.01, 0.99);
                    kijun_pts.push((idx, kf));
                }
            }

            candle_row = candle_row.child(cell);

            let v_frac = (c.volume as f32 / max_vol as f32).clamp(0.06, 1.0);
            vol_row = vol_row.child(
                div()
                    .flex_1()
                    .h(relative(v_frac))
                    .bg(rgb(if bull { GREEN_BG } else { RED_BG }))
                    .border_t_1()
                    .border_color(rgb(color)),
            );

            let show_tick = idx % vgrid_step == 0 || (idx + 1 == visible.len() && idx >= 4);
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
                            .left(px(-14.0))
                            .top(px(2.0))
                            .text_size(px(9.0))
                            .text_color(rgb(MUTED))
                            .child(label),
                    ),
            );
        }

        // Fixed empty margin slots on the right so candles never stretch.
        for _ in 0..empty_slots {
            candle_row = candle_row.child(div().flex_1().h_full());
            vol_row = vol_row.child(div().flex_1().h_full());
            x_axis_row = x_axis_row.child(div().flex_1().h_full());
        }
    }

    // 6-tick Y-axis rail + highlighted live last-price pill.
    let mut y_axis = div()
        .relative()
        .w(px(74.0))
        .h_full()
        .pl(px(6.0))
        .border_l_1()
        .border_color(rgb(BORDER))
        .flex()
        .flex_col()
        .justify_between()
        .py(px(2.0))
        .text_size(px(10.0))
        .text_color(rgb(MUTED));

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
        ));

    let rsi_panel = if ind.rsi14 {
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
                        paint_polyline(window, bounds, total_slots, &rsi_pts, EMA_COLOR, 1.5);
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
                .h(px(40.0))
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
                .min_h_0()
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded(px(4.0))
                .flex()
                .flex_row()
                .on_scroll(on_scroll)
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
                                    if cloud_segs.is_empty() || total_slots == 0 {
                                        return;
                                    }
                                    let w = f32::from(bounds.size.width);
                                    let h = f32::from(bounds.size.height);
                                    let x0 = f32::from(bounds.origin.x);
                                    let y0 = f32::from(bounds.origin.y);
                                    let slot_w = w / total_slots as f32;
                                    for &(idx, tf, bf, is_bull) in &cloud_segs {
                                        let mut builder = PathBuilder::fill();
                                        let lx = x0 + idx as f32 * slot_w;
                                        let rx = lx + slot_w;
                                        let ty = y0 + tf * h;
                                        let by = y0 + bf * h;
                                        builder.move_to(point(px(lx), px(ty)));
                                        builder.line_to(point(px(rx), px(ty)));
                                        builder.line_to(point(px(rx), px(by)));
                                        builder.line_to(point(px(lx), px(by)));
                                        builder.close();
                                        if let Ok(path) = builder.build() {
                                            window.paint_path(
                                                path,
                                                rgba(if is_bull {
                                                    ICHI_CLOUD_BULL_A
                                                } else {
                                                    ICHI_CLOUD_BEAR_A
                                                }),
                                            );
                                        }
                                    }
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
                                    paint_polyline(
                                        window,
                                        bounds,
                                        total_slots,
                                        &bb_u_pts,
                                        BB_COLOR,
                                        1.2,
                                    );
                                    paint_polyline(
                                        window,
                                        bounds,
                                        total_slots,
                                        &bb_l_pts,
                                        BB_COLOR,
                                        1.2,
                                    );
                                    paint_polyline(
                                        window,
                                        bounds,
                                        total_slots,
                                        &vwap_pts,
                                        VWAP_COLOR,
                                        1.5,
                                    );
                                    paint_polyline(
                                        window,
                                        bounds,
                                        total_slots,
                                        &sma_pts,
                                        SMA_COLOR,
                                        1.5,
                                    );
                                    paint_polyline(
                                        window,
                                        bounds,
                                        total_slots,
                                        &ema_pts,
                                        EMA_COLOR,
                                        1.5,
                                    );
                                    paint_polyline(
                                        window,
                                        bounds,
                                        total_slots,
                                        &tenkan_pts,
                                        ICHI_TENKAN_COLOR,
                                        1.4,
                                    );
                                    paint_polyline(
                                        window,
                                        bounds,
                                        total_slots,
                                        &kijun_pts,
                                        ICHI_KIJUN_COLOR,
                                        1.4,
                                    );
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
                .h(px(46.0))
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded(px(4.0))
                .flex()
                .flex_row()
                .child(vol_row)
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
                        .text_color(rgb(MUTED))
                        .child(format!("{max_vol}")),
                ),
        );
    if let Some(panel) = rsi_panel {
        card = card.child(panel);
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
                    .w(px(74.0))
                    .pl(px(6.0))
                    .text_size(px(9.0))
                    .text_color(rgb(MUTED))
                    .child(if agg.auto_follow { "AUTO" } else { "PAUSED" }),
            ),
    )
}
