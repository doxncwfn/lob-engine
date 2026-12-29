use crate::LobPlayground;
use crate::views::{
    ACCENT, AMBER, AMBER_BG, BORDER, CARD, GREEN, GREEN_BG, MUTED, RED, RED_BG, TEXT, charts,
    panel_card,
};
use gpui::{Context, IntoElement, PathBuilder, canvas, div, point, prelude::*, px, rgb, rgba};
use lob_strategy::{BottleneckProbe, StrategyId};

const LANE_COLORS: [u32; 5] = [
    0x58a6ff, // OFI - cyan/blue
    0x3fb950, // Avellaneda-Stoikov - green
    0xf0883e, // Ichimoku + GEX - orange
    0xbc8cff, // Black-76 Gamma Scalp - purple
    0x39c5cf, // Kalman / OU - teal
];

fn fmt_usd_signed(v: f64) -> String {
    if v.abs() >= 1_000.0 {
        format!("{:+.1}k", v / 1_000.0)
    } else {
        format!("{v:+.2}")
    }
}

pub fn render_strategy_tab(
    view: &LobPlayground,
    cx: &mut Context<LobPlayground>,
) -> impl IntoElement {
    let sl = &view.state.strat_lab;
    let snap = &sl.last_snapshot;
    let sel_idx = sl.selected_lane.min(snap.lanes.len().saturating_sub(1));

    type ActionFn = Box<dyn Fn(&mut LobPlayground, &mut Context<LobPlayground>)>;
    let ctrl_btn = |id: &'static str,
                    label: &'static str,
                    active: bool,
                    fg: u32,
                    bg: u32,
                    on_hit: ActionFn| {
        div()
            .id(id)
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .bg(rgb(if active { bg } else { CARD }))
            .border_1()
            .border_color(rgb(if active { fg } else { BORDER }))
            .text_size(px(10.5))
            .text_color(rgb(if active { fg } else { MUTED }))
            .on_click(cx.listener(move |this, _ev, _w, cx| {
                on_hit(this, cx);
                cx.notify();
            }))
            .child(label)
    };

    let top_bar = div()
        .w_full()
        .px(px(8.0))
        .py(px(5.0))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded(px(5.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(ctrl_btn(
                    "strat-live-toggle",
                    if sl.live_running { "● Live" } else { "❚❚ Paused" },
                    sl.live_running,
                    GREEN,
                    GREEN_BG,
                    Box::new(|this, _| {
                        this.state.strat_lab.live_running = !this.state.strat_lab.live_running;
                        this.state.strat_lab.last_status = if this.state.strat_lab.live_running {
                            "Live".to_owned()
                        } else {
                            "Paused".to_owned()
                        };
                    }),
                ))
                .child(ctrl_btn(
                    "strat-replay-btn",
                    "Run .lobe Replay",
                    false,
                    ACCENT,
                    0x1f3147,
                    Box::new(|this, _| {
                        let vol = this.state.vol_lab.surface.clone();
                        this.state.strat_lab.run_embedded_replay(&vol);
                    }),
                ))
                .child(ctrl_btn(
                    "strat-reset-btn",
                    "Reset",
                    false,
                    AMBER,
                    AMBER_BG,
                    Box::new(|this, _| {
                        this.state.strat_lab.reset();
                    }),
                ))
                .child(
                    div()
                        .pl(px(4.0))
                        .text_size(px(10.0))
                        .text_color(rgb(MUTED))
                        .child("Fee"),
                )
                .child(ctrl_btn(
                    "strat-fee-0",
                    "0/4bp",
                    sl.fee_preset == 0,
                    ACCENT,
                    0x1f3147,
                    Box::new(|this, _| this.state.strat_lab.set_fee_preset(0)),
                ))
                .child(ctrl_btn(
                    "strat-fee-1",
                    "-1/4bp",
                    sl.fee_preset == 1,
                    ACCENT,
                    0x1f3147,
                    Box::new(|this, _| this.state.strat_lab.set_fee_preset(1)),
                ))
                .child(ctrl_btn(
                    "strat-fee-2",
                    "2/5bp",
                    sl.fee_preset == 2,
                    ACCENT,
                    0x1f3147,
                    Box::new(|this, _| this.state.strat_lab.set_fee_preset(2)),
                ))
                .child(
                    div()
                        .pl(px(4.0))
                        .text_size(px(10.0))
                        .text_color(rgb(MUTED))
                        .child("h"),
                )
                .child(ctrl_btn(
                    "strat-h-5",
                    "5b",
                    sl.horizon_bars == 5,
                    ACCENT,
                    0x1f3147,
                    Box::new(|this, _| this.state.strat_lab.set_horizon(5)),
                ))
                .child(ctrl_btn(
                    "strat-h-10",
                    "10b",
                    sl.horizon_bars == 10,
                    ACCENT,
                    0x1f3147,
                    Box::new(|this, _| this.state.strat_lab.set_horizon(10)),
                ))
                .child(ctrl_btn(
                    "strat-h-30",
                    "30b",
                    sl.horizon_bars == 30,
                    ACCENT,
                    0x1f3147,
                    Box::new(|this, _| this.state.strat_lab.set_horizon(30)),
                ))
                .child(
                    div()
                        .pl(px(4.0))
                        .text_size(px(10.0))
                        .text_color(rgb(MUTED))
                        .child("View"),
                )
                .child(ctrl_btn(
                    "strat-mode-mtm",
                    "MTM",
                    !sl.alpha_view,
                    ACCENT,
                    0x1f3147,
                    Box::new(|this, _| this.state.strat_lab.alpha_view = false),
                ))
                .child(ctrl_btn(
                    "strat-mode-alpha",
                    "Alpha",
                    sl.alpha_view,
                    AMBER,
                    AMBER_BG,
                    Box::new(|this, _| this.state.strat_lab.alpha_view = true),
                ))
                .child(ctrl_btn(
                    "strat-port-toggle",
                    "Port",
                    sl.show_portfolio,
                    0xf0f6fc,
                    0x2b3340,
                    Box::new(|this, _| {
                        this.state.strat_lab.show_portfolio = !this.state.strat_lab.show_portfolio;
                    }),
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(rgb(MUTED))
                        .child("Probe"),
                )
                .child(ctrl_btn(
                    "strat-probe-off",
                    "Off",
                    snap.probe == BottleneckProbe::Off,
                    GREEN,
                    GREEN_BG,
                    Box::new(|this, _| this.state.strat_lab.set_probe(BottleneckProbe::Off)),
                ))
                .child(ctrl_btn(
                    "strat-probe-svi",
                    "SVI",
                    snap.probe == BottleneckProbe::InlineSviRefit,
                    RED,
                    RED_BG,
                    Box::new(|this, _| {
                        this.state
                            .strat_lab
                            .set_probe(BottleneckProbe::InlineSviRefit);
                    }),
                ))
                .child(ctrl_btn(
                    "strat-probe-mc",
                    "MC 2k",
                    matches!(snap.probe, BottleneckProbe::MonteCarlo(_)),
                    RED,
                    RED_BG,
                    Box::new(|this, _| {
                        this.state
                            .strat_lab
                            .set_probe(BottleneckProbe::MonteCarlo(2_000));
                    }),
                ))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(rgb(if snap.probe_last_ns > 500_000 {
                            RED
                        } else {
                            MUTED
                        }))
                        .whitespace_nowrap()
                        .child(if snap.probe == BottleneckProbe::Off {
                            sl.last_status.clone()
                        } else {
                            format!("probe {:.1}ms", snap.probe_last_ns as f64 / 1e6)
                        }),
                ),
        );

    // Leaderboard Table
    let hdr_cell = |w: f32, lbl: &'static str| {
        div()
            .w(px(w))
            .text_size(px(10.0))
            .text_color(rgb(MUTED))
            .whitespace_nowrap()
            .child(lbl)
    };

    let mut table = panel_card()
        .w_full()
        .p(px(8.0))
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .pb(px(4.0))
                .border_b_1()
                .border_color(rgb(BORDER))
                .child(hdr_cell(172.0, "STRATEGY"))
                .child(hdr_cell(64.0, "POS"))
                .child(hdr_cell(
                    82.0,
                    if sl.alpha_view { "ALPHA $" } else { "NET PNL $" },
                ))
                .child(hdr_cell(70.0, "FEES $"))
                .child(hdr_cell(70.0, "MDD $"))
                .child(hdr_cell(62.0, "MKR %"))
                .child(hdr_cell(76.0, "NW t"))
                .child(hdr_cell(102.0, "IC / ICIR"))
                .child(hdr_cell(72.0, "SR (1D)"))
                .child(hdr_cell(68.0, "DSR"))
                .child(hdr_cell(76.0, "µs/tick")),
        );

    for (idx, lane) in snap.lanes.iter().enumerate() {
        let color = LANE_COLORS[idx % LANE_COLORS.len()];
        let is_sel = idx == sel_idx;
        let st = &lane.stats;
        let display_pnl = if sl.alpha_view {
            st.alpha_pnl_usd
        } else {
            st.net_pnl_usd
        };
        let pnl_col = if display_pnl >= 0.0 { GREEN } else { RED };
        let nw_txt = match st.nw_t_stat {
            Some(t) => format!("{t:+.2}"),
            None => format!("T{}/60", st.bars),
        };
        let ic_txt = match (st.ic, st.icir) {
            (Some(ic), Some(ir)) => format!("{ic:+.2}/{ir:+.1}"),
            (Some(ic), None) => format!("{ic:+.2}/-"),
            _ if st.ic_samples >= 30 => "flat".to_owned(),
            _ => format!("n{}/30", st.ic_samples),
        };
        let sr_txt = st
            .sr_1d
            .map(|s| format!("{s:+.2}"))
            .unwrap_or_else(|| "-".to_owned());
        let dsr_txt = match st.dsr_prob {
            Some(p) => format!("{:.1}%", p * 100.0),
            None => format!("T{}/120", st.bars),
        };
        let compute_us = lane.ewma_compute_ns / 1_000.0;
        let hot_col = if compute_us > 500.0 {
            RED
        } else if compute_us > 50.0 {
            AMBER
        } else {
            MUTED
        };

        table = table.child(
            div()
                .id(("strat-row", idx))
                .w_full()
                .px(px(4.0))
                .py(px(4.5))
                .rounded(px(4.0))
                .cursor_pointer()
                .bg(rgb(if is_sel { 0x1b2636 } else { CARD }))
                .border_1()
                .border_color(rgb(if is_sel { color } else { 0x000000 }))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .text_size(px(10.5))
                .on_click(cx.listener(move |this, _ev, _w, cx| {
                    this.state.strat_lab.selected_lane = idx;
                    cx.notify();
                }))
                .child(
                    div()
                        .w(px(172.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id(("strat-tog", idx))
                                .w(px(14.0))
                                .h(px(14.0))
                                .rounded(px(3.0))
                                .bg(rgb(if lane.enabled { color } else { 0x252d38 }))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _ev, _w, cx| {
                                    this.state.strat_lab.toggle_lane(idx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .text_color(rgb(if lane.enabled { TEXT } else { MUTED }))
                                .whitespace_nowrap()
                                .child(lane.id.label()),
                        ),
                )
                .child(
                    div()
                        .w(px(64.0))
                        .text_color(rgb(TEXT))
                        .whitespace_nowrap()
                        .child(format!("{:+.3}", st.position_btc)),
                )
                .child(
                    div()
                        .w(px(82.0))
                        .text_color(rgb(pnl_col))
                        .whitespace_nowrap()
                        .child(fmt_usd_signed(display_pnl)),
                )
                .child(
                    div()
                        .w(px(70.0))
                        .text_color(rgb(MUTED))
                        .whitespace_nowrap()
                        .child(format!("{:.2}", st.fees_usd)),
                )
                .child(
                    div()
                        .w(px(70.0))
                        .text_color(rgb(if st.max_drawdown_usd > 0.0 { RED } else { MUTED }))
                        .whitespace_nowrap()
                        .child(format!("{:.2}", st.max_drawdown_usd)),
                )
                .child(
                    div()
                        .w(px(62.0))
                        .text_color(rgb(TEXT))
                        .whitespace_nowrap()
                        .child(format!("{:.0}%", st.maker_pct)),
                )
                .child(
                    div()
                        .w(px(76.0))
                        .text_color(rgb(match st.nw_t_stat {
                            Some(t) if t >= 2.0 => GREEN,
                            Some(t) if t <= -2.0 => RED,
                            Some(_) => TEXT,
                            None => MUTED,
                        }))
                        .whitespace_nowrap()
                        .child(nw_txt),
                )
                .child(
                    div()
                        .w(px(102.0))
                        .text_color(rgb(if st.ic.is_some() { ACCENT } else { MUTED }))
                        .whitespace_nowrap()
                        .child(ic_txt),
                )
                .child(
                    div()
                        .w(px(72.0))
                        .text_color(rgb(match st.sr_1d {
                            Some(s) if s > 0.0 => GREEN,
                            Some(_) => RED,
                            None => MUTED,
                        }))
                        .whitespace_nowrap()
                        .child(sr_txt),
                )
                .child(
                    div()
                        .w(px(68.0))
                        .text_color(rgb(match st.dsr_prob {
                            Some(p) if p >= 0.95 => GREEN,
                            Some(p) if p >= 0.50 => AMBER,
                            Some(_) => RED,
                            None => MUTED,
                        }))
                        .whitespace_nowrap()
                        .child(dsr_txt),
                )
                .child(
                    div()
                        .w(px(76.0))
                        .text_color(rgb(hot_col))
                        .whitespace_nowrap()
                        .child(format!("{compute_us:.1}")),
                ),
        );
    }

    // Multi-line Equity Curve Canvas
    let alpha_view = sl.alpha_view;
    let show_portfolio = sl.show_portfolio;
    let mut eq_min = 0.0f64;
    let mut eq_max = 0.0f64;
    let mut max_pts = 0usize;
    let mut series_raw: Vec<(usize, u32, Vec<f64>)> = Vec::with_capacity(snap.lanes.len());
    for (idx, lane) in snap.lanes.iter().enumerate() {
        if !lane.enabled {
            continue;
        }
        let curve = if alpha_view {
            &lane.stats.alpha_curve
        } else {
            &lane.stats.equity_curve
        };
        max_pts = max_pts.max(curve.len());
        for &v in curve {
            eq_min = eq_min.min(v);
            eq_max = eq_max.max(v);
        }
        series_raw.push((
            idx,
            LANE_COLORS[idx % LANE_COLORS.len()],
            curve.clone(),
        ));
    }

    let port_curve: Option<Vec<f64>> = if show_portfolio && series_raw.len() >= 2 && max_pts > 0 {
        let mut p = Vec::with_capacity(max_pts);
        for i in 0..max_pts {
            let mut sum = 0.0f64;
            let mut cnt = 0usize;
            for (_, _, vals) in &series_raw {
                if let Some(&v) = vals.get(i) {
                    sum += v;
                    cnt += 1;
                }
            }
            if cnt > 0 {
                let avg = sum / cnt as f64;
                eq_min = eq_min.min(avg);
                eq_max = eq_max.max(avg);
                p.push(avg);
            }
        }
        Some(p)
    } else {
        None
    };

    let pad = ((eq_max - eq_min) * 0.12).max(1.0);
    let vmin = eq_min - pad;
    let vmax = eq_max + pad;
    let vspan = (vmax - vmin).max(1e-3);
    let total_slots = max_pts.max(2);
    let zero_frac = ((vmax - 0.0) / vspan).clamp(0.02, 0.98) as f32;

    let mut legend = div().flex().flex_row().items_center().gap(px(10.0)).text_size(px(10.0));
    if let Some(ref p) = port_curve
        && let Some(&last_p) = p.last()
    {
        legend = legend.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(div().w(px(10.0)).h(px(3.0)).bg(rgb(0xf0f6fc)))
                .child(
                    div()
                        .text_color(rgb(0xf0f6fc))
                        .child(format!("PORT {}", fmt_usd_signed(last_p))),
                ),
        );
    }
    for (idx, lane) in snap.lanes.iter().enumerate() {
        if !lane.enabled {
            continue;
        }
        let col = LANE_COLORS[idx % LANE_COLORS.len()];
        legend = legend.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(div().w(px(8.0)).h(px(3.0)).bg(rgb(col)))
                .child(div().text_color(rgb(col)).child(lane.id.short_label())),
        );
    }

    let eq_canvas = canvas(
        move |_b, _w, _cx| (),
        move |bounds, _s, window, _cx| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);

            for i in 0..5 {
                let gy = y0 + (i as f32 / 4.0) * h;
                let mut gb = PathBuilder::stroke(px(1.0));
                gb.move_to(point(px(x0), px(gy)));
                gb.line_to(point(px(x0 + w), px(gy)));
                if let Ok(path) = gb.build() {
                    window.paint_path(path, rgba(0x252d3888));
                }
            }
            let zy = y0 + zero_frac * h;
            let mut zb = PathBuilder::stroke(px(1.0));
            zb.move_to(point(px(x0), px(zy)));
            zb.line_to(point(px(x0 + w), px(zy)));
            if let Ok(path) = zb.build() {
                window.paint_path(path, rgba(0x9ca7b4aa));
            }

            for (idx, col, vals) in &series_raw {
                if vals.len() < 2 {
                    continue;
                }
                let pts: Vec<(usize, f32)> = vals
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| {
                        let yf = ((vmax - v) / vspan).clamp(0.02, 0.98) as f32;
                        (i, yf)
                    })
                    .collect();
                let width = if *idx == sel_idx { 2.2 } else { 1.4 };
                charts::paint_polyline(window, bounds, total_slots, &pts, *col, width, 0.95);
            }

            if let Some(ref vals) = port_curve
                && vals.len() >= 2
            {
                let pts: Vec<(usize, f32)> = vals
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| {
                        let yf = ((vmax - v) / vspan).clamp(0.02, 0.98) as f32;
                        (i, yf)
                    })
                    .collect();
                charts::paint_polyline(window, bounds, total_slots, &pts, 0xf0f6fc, 2.4, 0.95);
            }
        },
    )
    .size_full();

    let eq_panel = panel_card()
        .w_full()
        .flex_1()
        .min_h(px(200.0))
        .p(px(8.0))
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .text_size(px(11.0))
                .child(div().text_color(rgb(TEXT)).child(if alpha_view {
                    "Alpha / Beta-Adjusted Curves ($)"
                } else {
                    "Net Equity Curves ($)"
                }))
                .child(legend),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .rounded(px(4.0))
                .flex()
                .flex_row()
                .child(div().flex_1().min_w_0().h_full().child(eq_canvas))
                .child(
                    div()
                        .w(px(74.0))
                        .h_full()
                        .pl(px(6.0))
                        .py(px(4.0))
                        .border_l_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .flex_col()
                        .justify_between()
                        .text_size(px(10.0))
                        .text_color(rgb(MUTED))
                        .children((0..5).map(|i| {
                            let val = vmax - vspan * (i as f64 / 4.0);
                            div().whitespace_nowrap().child(fmt_usd_signed(val))
                        })),
                ),
        );

    // Selected Strategy Inspector
    let sel_lane = &snap.lanes[sel_idx];
    let st = &sel_lane.stats;
    let mut inspector = panel_card()
        .w_full()
        .p(px(8.0))
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .text_size(px(10.5))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(12.0))
                        .child(
                            div()
                                .text_color(rgb(LANE_COLORS[sel_idx % LANE_COLORS.len()]))
                                .child(sel_lane.id.label()),
                        )
                        .child(div().text_color(rgb(TEXT)).child(format!("sig {:+.3}", sel_lane.last_signal)))
                        .child(div().text_color(rgb(MUTED)).child(format!("bars {}", st.bars)))
                        .child(div().text_color(rgb(MUTED)).child(format!("fills {} (hit {:.0}%)", st.fills, st.hit_pct)))
                        .child(div().text_color(rgb(MUTED)).child(format!("turn ${:.0}", st.turnover_usd)))
                        .child(div().text_color(rgb(MUTED)).child(format!("skew {:+.2} kurt {:+.2}", st.skew, st.excess_kurt)))
                        .child(div().text_color(rgb(MUTED)).child(format!("SR0 {:.3}", snap.sr_benchmark))),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(rgb(AMBER))
                        .child("WASM timing ~µs-ms; native M1 bench via cargo bench --bench strategy_bench"),
                ),
        );

    if sel_lane.id == StrategyId::Black76GammaScalp
        && let Some(ito) = sel_lane.ito
    {
        inspector = inspector.child(
            div()
                .pt(px(4.0))
                .border_t_1()
                .border_color(rgb(BORDER))
                .flex()
                .flex_row()
                .gap(px(14.0))
                .text_size(px(10.5))
                .child(div().text_color(rgb(MUTED)).child("Ito Attribution:"))
                .child(div().text_color(rgb(ACCENT)).child(format!("D*dS {:+.2}", ito.delta_pnl)))
                .child(div().text_color(rgb(GREEN)).child(format!("0.5*G*dS2 {:+.2}", ito.gamma_pnl)))
                .child(div().text_color(rgb(RED)).child(format!("Th*dt {:+.2}", ito.theta_pnl)))
                .child(div().text_color(rgb(ACCENT)).child(format!("V*dIV {:+.2}", ito.vega_pnl)))
                .child(div().text_color(rgb(TEXT)).child(format!("Hedge {:+.2}", ito.hedge_pnl)))
                .child(div().text_color(rgb(AMBER)).child(format!("Net D {:+.3}", ito.net_delta)))
                .child(div().text_color(rgb(MUTED)).child(format!("Opt MTM {:+.2}", ito.option_mtm))),
        );
    }

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(top_bar)
        .child(table)
        .child(eq_panel)
        .child(inspector)
}
