use crate::LobPlayground;
use crate::state::{RightBottomTab, TapeKind, VenueChoice, fmt_bps_x100, fmt_fixed};
use crate::views::{
    ACCENT, AMBER, AMBER_BG, BORDER, CARD, GREEN, GREEN_BG, MUTED, RED, RED_BG, TEXT, panel_card,
    pill,
};
use crate::web_io::browser_now_ns;
use gpui::{Context, IntoElement, div, prelude::*, px, rgb};
use lob_book::L2Book;
use lob_core::Side;

pub(super) fn render_right_col(
    view: &LobPlayground,
    pdec: u8,
    qdec: u8,
    cx: &mut Context<LobPlayground>,
) -> impl IntoElement + use<> {
    let live = &view.state.live;
    let mid_x2_opt = live.book.mid_price_x2();
    let micro_diff_bps = live.micro_minus_mid_bps_x100().unwrap_or(0);
    let p95_qty = live.p95_recent_trade_qty();
    // Right column: Compact Paper OMS Ticket + Collapsible Risk Drawer + Telemetry + Tape/Orders.
    let ks_tripped = live.kill_switch.is_tripped();
    let risk_open = live.risk_drawer_open;
    let br_tab = live.bottom_right_tab;

    type ActionFn = Box<dyn Fn(&mut LobPlayground, &mut Context<LobPlayground>)>;
    let action_btn = |id: &'static str,
                      label: &'static str,
                      bg_hex: u32,
                      fg_hex: u32,
                      on_hit: ActionFn| {
        div()
            .id(id)
            .px(px(9.0))
            .py(px(5.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .bg(rgb(bg_hex))
            .border_1()
            .border_color(rgb(fg_hex))
            .text_size(px(11.0))
            .text_color(rgb(fg_hex))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                on_hit(this, cx);
                cx.notify();
            }))
            .child(label)
    };

    let mut qty_row = div().flex().flex_row().items_center().gap(px(5.0)).child(
        div()
            .text_size(px(10.5))
            .text_color(rgb(MUTED))
            .child("Qty"),
    );
    for (id, qty) in [("q-100", 100i64), ("q-500", 500), ("q-1000", 1_000), ("q-2500", 2_500)] {
        let sel = live.order_qty_lots == qty;
        qty_row = qty_row.child(
            div()
                .id(id)
                .px(px(6.0))
                .py(px(2.5))
                .rounded(px(3.5))
                .cursor_pointer()
                .bg(rgb(if sel { 0x1f3147 } else { CARD }))
                .border_1()
                .border_color(rgb(if sel { ACCENT } else { BORDER }))
                .text_size(px(10.5))
                .text_color(rgb(if sel { ACCENT } else { MUTED }))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.state.live.order_qty_lots = qty;
                    cx.notify();
                }))
                .child(fmt_fixed(qty, qdec)),
        );
    }

    let mut off_row = div().flex().flex_row().items_center().gap(px(5.0)).child(
        div()
            .text_size(px(10.5))
            .text_color(rgb(MUTED))
            .child("Off"),
    );
    for (id, off) in [("o-m2", -2i64), ("o-m1", -1), ("o-0", 0), ("o-p1", 1), ("o-p2", 2)] {
        let sel = live.price_offset_ticks == off;
        off_row = off_row.child(
            div()
                .id(id)
                .px(px(6.0))
                .py(px(2.5))
                .rounded(px(3.5))
                .cursor_pointer()
                .bg(rgb(if sel { 0x1f3147 } else { CARD }))
                .border_1()
                .border_color(rgb(if sel { ACCENT } else { BORDER }))
                .text_size(px(10.5))
                .text_color(rgb(if sel { ACCENT } else { MUTED }))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.state.live.price_offset_ticks = off;
                    cx.notify();
                }))
                .child(format!("{off:+}")),
        );
    }
    if let Some(pinned) = live.selected_limit_price {
        off_row = off_row.child(
            div()
                .id("pin-clear")
                .px(px(6.0))
                .py(px(2.5))
                .rounded(px(3.5))
                .cursor_pointer()
                .bg(rgb(0x1f3147))
                .border_1()
                .border_color(rgb(ACCENT))
                .text_size(px(10.0))
                .text_color(rgb(ACCENT))
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.state.live.select_dom_price(None);
                    cx.notify();
                }))
                .child(format!("@{} ×", fmt_fixed(pinned.0, pdec))),
        );
    }

    let brk_on = live.bracket_enabled;
    let brk_sl = live.sl_ticks;
    let brk_tp = live.tp_ticks;
    let rr_txt = if brk_sl > 0 {
        format!("1:{:.1}", brk_tp as f32 / brk_sl as f32)
    } else {
        "-".to_owned()
    };
    let mut bracket_row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .child(
            div()
                .id("brk-toggle")
                .px(px(6.0))
                .py(px(2.5))
                .rounded(px(3.5))
                .cursor_pointer()
                .bg(rgb(if brk_on { 0x1f3147 } else { CARD }))
                .border_1()
                .border_color(rgb(if brk_on { ACCENT } else { BORDER }))
                .text_size(px(10.0))
                .text_color(rgb(if brk_on { ACCENT } else { MUTED }))
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.state.live.bracket_enabled = !this.state.live.bracket_enabled;
                    if !this.state.live.bracket_enabled {
                        this.state.live.active_bracket = None;
                    }
                    cx.notify();
                }))
                .child("SL/TP"),
        );
    for (id, sl, tp, lbl) in [
        ("brk-25", 25i64, 50i64, "25/50"),
        ("brk-50", 50, 100, "50/100"),
        ("brk-100", 100, 200, "100/200"),
    ] {
        let sel = brk_on && brk_sl == sl && brk_tp == tp;
        bracket_row = bracket_row.child(
            div()
                .id(id)
                .px(px(5.5))
                .py(px(2.5))
                .rounded(px(3.5))
                .cursor_pointer()
                .bg(rgb(if sel { 0x1f3147 } else { CARD }))
                .border_1()
                .border_color(rgb(if sel { ACCENT } else { BORDER }))
                .text_size(px(10.0))
                .text_color(rgb(if sel { ACCENT } else { MUTED }))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.state.live.bracket_enabled = true;
                    this.state.live.sl_ticks = sl;
                    this.state.live.tp_ticks = tp;
                    cx.notify();
                }))
                .child(lbl),
        );
    }
    bracket_row = bracket_row.child(
        div()
            .text_size(px(10.0))
            .text_color(rgb(if brk_on { GREEN } else { MUTED }))
            .child(rr_txt),
    );

    let mut order_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(5.0))
        .child(action_btn(
            "btn-bid",
            "Buy",
            GREEN_BG,
            GREEN,
            Box::new(|this, _| this.state.live.submit_paper_order(Side::Bid, browser_now_ns())),
        ))
        .child(action_btn(
            "btn-ask",
            "Sell",
            RED_BG,
            RED,
            Box::new(|this, _| this.state.live.submit_paper_order(Side::Ask, browser_now_ns())),
        ))
        .child(action_btn(
            "btn-flatten",
            "Flatten",
            AMBER_BG,
            AMBER,
            Box::new(|this, _| this.state.live.flatten_position(browser_now_ns())),
        ))
        .child(action_btn(
            "btn-cancel-all",
            "Cancel",
            CARD,
            TEXT,
            Box::new(|this, _| this.state.live.cancel_all_active()),
        ));
    if live.venue == VenueChoice::OfflineDemo && risk_open {
        order_row = order_row.child(action_btn(
            "btn-gap",
            "pu Gap",
            AMBER_BG,
            AMBER,
            Box::new(|this, _| this.state.live.inject_demo_gap()),
        ));
    }

    let r_pnl = live.pnl.realized_pnl();
    let u_pnl = live.pnl.unrealized_pnl(mid_x2_opt);
    let pnl_dec = pdec + qdec;
    let r_txt = fmt_fixed(r_pnl.clamp(i64::MIN as i128, i64::MAX as i128) as i64, pnl_dec);
    let u_txt = fmt_fixed(u_pnl.clamp(i64::MIN as i128, i64::MAX as i128) as i64, pnl_dec);

    let metrics_strip = div()
        .flex()
        .flex_row()
        .justify_between()
        .gap(px(4.0))
        .p(px(6.0))
        .rounded(px(4.0))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
        .text_size(px(10.0))
        .child(format!("Pos {}", live.oms.net_position()))
        .child(
            div()
                .text_color(rgb(if r_pnl >= 0 { GREEN } else { RED }))
                .child(format!("R {r_txt}")),
        )
        .child(
            div()
                .text_color(rgb(if u_pnl >= 0 { GREEN } else { RED }))
                .child(format!("U {u_txt}")),
        )
        .child(format!("Act {}", live.oms.active_count()))
        .child(format!("Fill {}", live.fills_count));

    let mut ticket_card = panel_card()
        .flex()
        .flex_col()
        .p(px(10.0))
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgb(TEXT))
                        .child("Paper OMS"),
                )
                .child(
                    div()
                        .id("risk-drawer-toggle")
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(3.5))
                        .cursor_pointer()
                        .bg(rgb(if ks_tripped {
                            RED
                        } else if risk_open {
                            0x1f3147
                        } else {
                            CARD
                        }))
                        .border_1()
                        .border_color(rgb(if ks_tripped {
                            RED
                        } else if risk_open {
                            ACCENT
                        } else {
                            BORDER
                        }))
                        .text_size(px(10.0))
                        .text_color(rgb(if ks_tripped {
                            0x0b0f14
                        } else if risk_open {
                            ACCENT
                        } else {
                            MUTED
                        }))
                        .on_click(cx.listener(|this, _ev, _w, cx| {
                            this.state.live.risk_drawer_open = !this.state.live.risk_drawer_open;
                            cx.notify();
                        }))
                        .child(if ks_tripped {
                            "KS TRIPPED ▾"
                        } else if risk_open {
                            "Risk ▾"
                        } else {
                            "Risk ▸"
                        }),
                ),
        )
        .child(qty_row)
        .child(off_row)
        .child(bracket_row)
        .child(order_row)
        .child(metrics_strip);

    if risk_open {
        let stress_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(5.0))
            .child(action_btn(
                "s-ff",
                "FatFinger",
                CARD,
                AMBER,
                Box::new(|this, _| this.state.live.stress_fat_finger(browser_now_ns())),
            ))
            .child(action_btn(
                "s-stp",
                "SelfTrade",
                CARD,
                AMBER,
                Box::new(|this, _| this.state.live.stress_self_trade(browser_now_ns())),
            ))
            .child(action_btn(
                "s-pos",
                "MaxPos",
                CARD,
                AMBER,
                Box::new(|this, _| this.state.live.stress_max_position(browser_now_ns())),
            ))
            .child(action_btn(
                "s-rl",
                "RateLim",
                CARD,
                AMBER,
                Box::new(|this, _| this.state.live.stress_rate_limit(browser_now_ns())),
            ));
        let ks_btn = div()
            .id("btn-ks")
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .bg(rgb(if ks_tripped { RED } else { CARD }))
            .border_1()
            .border_color(rgb(RED))
            .text_size(px(10.5))
            .text_color(rgb(if ks_tripped { 0x0b0f14 } else { RED }))
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.state.live.toggle_kill_switch();
                cx.notify();
            }))
            .child(if ks_tripped {
                "KillSwitch: TRIPPED (Reset)"
            } else {
                "KillSwitch: ARMED (Halt)"
            });

        ticket_card = ticket_card
            .child(
                div()
                    .pt(px(4.0))
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(pill(
                        "max_pos=10k · collar=100bps · rl=10/s b5",
                        rgb(MUTED),
                        rgb(CARD),
                        rgb(BORDER),
                    )),
            )
            .child(stress_row)
            .child(ks_btn);
    }

    // Compact Microstructure Telemetry card (pure integer ring buffer in state.rs).
    let now_tel = live.telemetry.last_ts_ns();
    let msg_r = live.telemetry.msg_per_sec_x10(now_tel);
    let trd_r = live.telemetry.trades_per_sec_x10(now_tel);
    let (sp_now, sp_p50, sp_p99) = live.telemetry.spread_stats_bps_x100();
    let telemetry_card = panel_card()
        .p(px(8.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .text_size(px(10.5))
                .child(div().text_color(rgb(TEXT)).child("Telemetry"))
                .child(
                    div()
                        .text_color(rgb(if micro_diff_bps >= 0 { GREEN } else { RED }))
                        .child(format!("Mic-Mid {}", fmt_bps_x100(micro_diff_bps))),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .text_size(px(10.0))
                .text_color(rgb(MUTED))
                .child(format!("Msg {}.{}", msg_r / 10, msg_r % 10))
                .child(format!("Trd {}.{}", trd_r / 10, trd_r % 10))
                .child(format!("p95Q {}", fmt_fixed(if p95_qty == i64::MAX { 0 } else { p95_qty }, qdec))),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .text_size(px(10.0))
                .text_color(rgb(MUTED))
                .child(format!("Spr {}", fmt_bps_x100(sp_now).trim_start_matches('+')))
                .child(format!("p50 {}", fmt_bps_x100(sp_p50).trim_start_matches('+')))
                .child(format!("p99 {}", fmt_bps_x100(sp_p99).trim_start_matches('+'))),
        );

    // Bottom-right Tape | Orders tabbed panel filling 100% of remaining vertical height.
    let mut br_content = div()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .text_size(px(10.5));
    match br_tab {
        RightBottomTab::Tape => {
            if let Some(err) = &live.last_error {
                br_content =
                    br_content.child(div().text_color(rgb(RED)).child(format!("NET: {err}")));
            }
            for entry in live.tape.iter().take(24) {
                let color = match entry.kind {
                    TapeKind::Info => MUTED,
                    TapeKind::Order => ACCENT,
                    TapeKind::Fill => GREEN,
                    TapeKind::RiskReject => RED,
                    TapeKind::Resync => AMBER,
                };
                br_content =
                    br_content.child(div().text_color(rgb(color)).child(entry.text.clone()));
            }
        }
        RightBottomTab::Orders => {
            let active: Vec<_> = live.oms.iter_active().copied().collect();
            if active.is_empty() {
                br_content =
                    br_content.child(div().text_color(rgb(MUTED)).child("no active orders"));
            } else {
                for ord in active {
                    let id = ord.cl_ord_id;
                    let fg = if ord.side == Side::Bid { GREEN } else { RED };
                    let s_lbl = if ord.side == Side::Bid { "BUY" } else { "SELL" };
                    br_content = br_content.child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px(px(4.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .bg(rgb(CARD))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(6.0))
                                    .child(div().text_color(rgb(MUTED)).child(format!("#{}", id.0)))
                                    .child(div().text_color(rgb(fg)).child(s_lbl))
                                    .child(div().text_color(rgb(TEXT)).child(fmt_fixed(ord.leaves_qty().0, qdec)))
                                    .child(div().text_color(rgb(ACCENT)).child(fmt_fixed(ord.price.0, pdec))),
                            )
                            .child(
                                div()
                                    .id(("cxl-ord", id.0 as usize))
                                    .px(px(5.0))
                                    .rounded(px(2.5))
                                    .cursor_pointer()
                                    .bg(rgb(RED_BG))
                                    .text_color(rgb(RED))
                                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                                        this.state.live.cancel_single_order(id);
                                        cx.notify();
                                    }))
                                    .child("×"),
                            ),
                    );
                }
            }
        }
    }

    let br_tab_btn = |id: &'static str, lbl: &'static str, tab: RightBottomTab| {
        let sel = br_tab == tab;
        div()
            .id(id)
            .px(px(7.0))
            .py(px(2.0))
            .rounded(px(3.0))
            .cursor_pointer()
            .bg(rgb(if sel { 0x1f3147 } else { CARD }))
            .border_1()
            .border_color(rgb(if sel { ACCENT } else { BORDER }))
            .text_size(px(10.0))
            .text_color(rgb(if sel { ACCENT } else { MUTED }))
            .on_click(cx.listener(move |this, _ev, _w, cx| {
                this.state.live.bottom_right_tab = tab;
                cx.notify();
            }))
            .child(lbl)
    };

    div()
        .w(px(330.0))
        .h_full()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(ticket_card)
        .child(telemetry_card)
        .child(
            panel_card()
                .flex_1()
                .min_h_0()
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
                        .pb(px(4.0))
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(5.0))
                                .child(br_tab_btn("br-tape", "Tape", RightBottomTab::Tape))
                                .child(br_tab_btn("br-orders", "Orders", RightBottomTab::Orders)),
                        )
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(rgb(MUTED))
                                .child(if br_tab == RightBottomTab::Tape {
                                    format!("{}", live.tape.len())
                                } else {
                                    format!("{}", live.oms.active_count())
                                }),
                        ),
                )
                .child(br_content),
        )
}
