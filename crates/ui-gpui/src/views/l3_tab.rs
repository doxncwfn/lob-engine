use crate::LobPlayground;
use crate::state::{L3_ASK_PRICES, L3_BID_PRICES, L3Mode, fmt_fixed};
use crate::views::{
    ACCENT, AMBER, AMBER_BG, BORDER, CARD, GREEN, GREEN_BG, MUTED, RED, RED_BG, TEXT, panel_card,
    pill,
};
use gpui::{Context, IntoElement, div, prelude::*, px, rgb};
use lob_core::{Price, Qty, Side};
use lob_oms::ReconcileState;

pub fn render_l3_tab(view: &LobPlayground, cx: &mut Context<LobPlayground>) -> impl IntoElement {
    let l3 = &view.state.l3_lab;
    let rec = &view.state.rec_lab;

    type ActionFn = Box<dyn Fn(&mut LobPlayground)>;
    let btn = |id: &'static str,
               label: &'static str,
               fg: u32,
               bg: u32,
               on_hit: ActionFn,
               cx: &mut Context<LobPlayground>| {
        div()
            .id(id)
            .px(px(7.0))
            .py(px(4.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .bg(rgb(bg))
            .border_1()
            .border_color(rgb(fg))
            .text_size(px(10.0))
            .text_color(rgb(fg))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                on_hit(this);
                cx.notify();
            }))
            .child(label)
    };

    // --- Left panel: L3Book FIFO Queues + ITCH 5.0 Wire Stepper ---
    let mut levels_box = div().flex().flex_col().gap(px(4.0));
    let mut chip_seq = 0usize;
    let render_side = |levels_box: gpui::Div,
                       side: Side,
                       prices: &[i64],
                       chip_seq: &mut usize,
                       cx: &mut Context<LobPlayground>| {
        let mut out = levels_box;
        let is_ask = side == Side::Ask;
        let side_fg = if is_ask { RED } else { GREEN };
        let side_bg = if is_ask { RED_BG } else { GREEN_BG };
        for &px_val in prices {
            let orders = l3.level_orders_vec(side, px_val);
            let total_q = l3.book.qty_at(side, lob_core::Price(px_val)).0;
            let mut row = div()
                .w_full()
                .p(px(5.0))
                .rounded(px(4.0))
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .w(px(66.0))
                        .text_size(px(11.0))
                        .text_color(rgb(side_fg))
                        .child(format!("{px_val}")),
                )
                .child(
                    div()
                        .w(px(44.0))
                        .text_size(px(10.0))
                        .text_color(rgb(MUTED))
                        .child(format!("S:{total_q}")),
                );
            let mut q_chips = div().flex_1().flex().flex_row().flex_wrap().gap(px(4.0));
            for (idx, &(oid, qty)) in orders.iter().enumerate() {
                *chip_seq += 1;
                let selected = l3.selected_id == Some(oid);
                let head_mark = if idx == 0 { "H·" } else { "" };
                q_chips = q_chips.child(
                    div()
                        .id(("l3-ord", *chip_seq))
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(3.0))
                        .cursor_pointer()
                        .bg(rgb(if selected { 0x1f3147 } else { side_bg }))
                        .border_1()
                        .border_color(rgb(if selected { ACCENT } else { side_fg }))
                        .text_size(px(10.0))
                        .text_color(rgb(if selected { ACCENT } else { TEXT }))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            this.state.l3_lab.selected_id = Some(oid);
                            cx.notify();
                        }))
                        .child(format!("{head_mark}#{}:{}", oid.0, qty.0)),
                );
            }
            if orders.is_empty() {
                q_chips = q_chips.child(div().text_size(px(10.0)).text_color(rgb(MUTED)).child("-"));
            }
            row = row.child(q_chips);
            out = out.child(row);
        }
        out
    };

    levels_box = render_side(levels_box, Side::Ask, &L3_ASK_PRICES, &mut chip_seq, cx);
    let bb_txt = l3
        .book
        .best_bid()
        .map(|l| format!("B {}×{}", l.price.0, l.qty.0))
        .unwrap_or_else(|| "B -".to_owned());
    let ba_txt = l3
        .book
        .best_ask()
        .map(|l| format!("A {}×{}", l.price.0, l.qty.0))
        .unwrap_or_else(|| "A -".to_owned());
    let sel_txt = l3
        .selected_id
        .map(|id| {
            let ahead = l3
                .book
                .qty_ahead(id)
                .map(|q| q.0.to_string())
                .unwrap_or_else(|| "-".to_owned());
            format!("Sel #{} · ahead={ahead}", id.0)
        })
        .unwrap_or_else(|| "Sel -".to_owned());

    levels_box = levels_box.child(
        div()
            .my(px(2.0))
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(4.0))
            .bg(rgb(0x141b24))
            .border_1()
            .border_color(rgb(BORDER))
            .flex()
            .flex_row()
            .justify_between()
            .text_size(px(10.0))
            .child(div().text_color(rgb(GREEN)).child(bb_txt))
            .child(div().text_color(rgb(RED)).child(ba_txt))
            .child(
                div()
                    .text_color(rgb(ACCENT))
                    .child(format!("{sel_txt} · act={}", l3.book.active_orders())),
            ),
    );
    levels_box = render_side(levels_box, Side::Bid, &L3_BID_PRICES, &mut chip_seq, cx);

    let l3_actions = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap(px(5.0))
        .child(btn(
            "l3-add-b",
            "+Bid",
            GREEN,
            GREEN_BG,
            Box::new(|t| t.state.l3_lab.add_order(Side::Bid)),
            cx,
        ))
        .child(btn(
            "l3-add-a",
            "+Ask",
            RED,
            RED_BG,
            Box::new(|t| t.state.l3_lab.add_order(Side::Ask)),
            cx,
        ))
        .child(btn(
            "l3-cxl",
            "Cancel",
            RED,
            CARD,
            Box::new(|t| t.state.l3_lab.cancel_selected()),
            cx,
        ))
        .child(btn(
            "l3-red",
            "Reduce (Keep)",
            ACCENT,
            CARD,
            Box::new(|t| t.state.l3_lab.reduce_selected()),
            cx,
        ))
        .child(btn(
            "l3-inc",
            "Inc (Tail)",
            AMBER,
            CARD,
            Box::new(|t| t.state.l3_lab.increase_selected()),
            cx,
        ))
        .child(btn(
            "l3-repr",
            "Reprice",
            AMBER,
            CARD,
            Box::new(|t| t.state.l3_lab.reprice_selected()),
            cx,
        ))
        .child(btn(
            "l3-exec",
            "Exec Head",
            GREEN,
            CARD,
            Box::new(|t| t.state.l3_lab.exec_head_best_bid()),
            cx,
        ))
        .child(btn(
            "l3-rst",
            "Reset",
            MUTED,
            CARD,
            Box::new(|t| t.state.l3_lab.reset()),
            cx,
        ));

    let itch_bar = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(5.0))
        .child(div().text_size(px(10.0)).text_color(rgb(MUTED)).child("ITCH 5.0:"))
        .child(btn(
            "itch-a",
            "A Add",
            GREEN,
            CARD,
            Box::new(|t| t.state.l3_lab.itch_step(b'A')),
            cx,
        ))
        .child(btn(
            "itch-e",
            "E Exec",
            ACCENT,
            CARD,
            Box::new(|t| t.state.l3_lab.itch_step(b'E')),
            cx,
        ))
        .child(btn(
            "itch-x",
            "X Cxl",
            AMBER,
            CARD,
            Box::new(|t| t.state.l3_lab.itch_step(b'X')),
            cx,
        ))
        .child(btn(
            "itch-u",
            "U Rep",
            AMBER,
            CARD,
            Box::new(|t| t.state.l3_lab.itch_step(b'U')),
            cx,
        ))
        .child(btn(
            "itch-d",
            "D Del",
            RED,
            CARD,
            Box::new(|t| t.state.l3_lab.itch_step(b'D')),
            cx,
        ));

    let mode_btn = |id: &'static str, label: &'static str, mode: L3Mode, cx: &mut Context<LobPlayground>| {
        let sel = l3.mode == mode;
        div()
            .id(id)
            .px(px(7.0))
            .py(px(3.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .bg(rgb(if sel { 0x1f3147 } else { CARD }))
            .border_1()
            .border_color(rgb(if sel { ACCENT } else { BORDER }))
            .text_size(px(10.0))
            .text_color(rgb(if sel { ACCENT } else { MUTED }))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.select_l3_mode(mode, cx);
            }))
            .child(label)
    };

    let mode_bar = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .child(mode_btn("l3-mode-sbx", "Sandbox", L3Mode::Sandbox, cx))
        .child(mode_btn(
            "l3-mode-cb",
            "Live CB BTC-USD",
            L3Mode::LiveCoinbase,
            cx,
        ));

    let left_panel = if l3.mode == L3Mode::LiveCoinbase {
        let mut ask_pxs = [Price(0); 5];
        let na = l3.live_book.top_prices(Side::Ask, &mut ask_pxs);
        let mut bid_pxs = [Price(0); 5];
        let nb = l3.live_book.top_prices(Side::Bid, &mut bid_pxs);

        let mut live_rows = div().flex().flex_col().gap(px(4.0));
        let render_live_side = |out: gpui::Div, side: Side, prices: &[Price]| {
            let mut acc = out;
            let is_ask = side == Side::Ask;
            let fg = if is_ask { RED } else { GREEN };
            let bg = if is_ask { RED_BG } else { GREEN_BG };
            let mut buf = [(lob_book::OrderId(0), Qty::ZERO); 6];
            for &px_val in prices {
                let total_q = l3.live_book.qty_at(side, px_val).0;
                let total_cnt = l3.live_book.order_count_at(side, px_val) as usize;
                let shown = l3.live_book.level_orders(side, px_val, &mut buf);
                let mut chips = div().flex_1().flex().flex_row().flex_wrap().gap(px(4.0));
                for &(oid, qty) in &buf[..shown] {
                    chips = chips.child(
                        div()
                            .px(px(5.0))
                            .py(px(2.0))
                            .rounded(px(3.0))
                            .bg(rgb(bg))
                            .border_1()
                            .border_color(rgb(fg))
                            .text_size(px(9.5))
                            .text_color(rgb(TEXT))
                            .child(format!("{:04x}:{}", oid.0 & 0xFFFF, fmt_fixed(qty.0, 8))),
                    );
                }
                if total_cnt > shown {
                    chips = chips.child(
                        div()
                            .px(px(4.0))
                            .py(px(2.0))
                            .text_size(px(9.5))
                            .text_color(rgb(MUTED))
                            .child(format!("+{}", total_cnt - shown)),
                    );
                }
                acc = acc.child(
                    div()
                        .w_full()
                        .p(px(5.0))
                        .rounded(px(4.0))
                        .bg(rgb(CARD))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .w(px(74.0))
                                .text_size(px(10.5))
                                .text_color(rgb(fg))
                                .child(fmt_fixed(px_val.0, 2)),
                        )
                        .child(
                            div()
                                .w(px(76.0))
                                .text_size(px(9.5))
                                .text_color(rgb(MUTED))
                                .child(fmt_fixed(total_q, 8)),
                        )
                        .child(chips),
                );
            }
            acc
        };

        let mut ask_desc = ask_pxs[..na].to_vec();
        ask_desc.reverse();
        live_rows = render_live_side(live_rows, Side::Ask, &ask_desc);

        let bb_s = l3
            .live_book
            .best_bid()
            .map(|l| fmt_fixed(l.price.0, 2))
            .unwrap_or_else(|| "-".to_owned());
        let ba_s = l3
            .live_book
            .best_ask()
            .map(|l| fmt_fixed(l.price.0, 2))
            .unwrap_or_else(|| "-".to_owned());

        live_rows = live_rows.child(
            div()
                .my(px(2.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(4.0))
                .bg(rgb(0x141b24))
                .border_1()
                .border_color(rgb(BORDER))
                .flex()
                .flex_row()
                .justify_between()
                .text_size(px(10.0))
                .child(div().text_color(rgb(GREEN)).child(format!("B {bb_s}")))
                .child(div().text_color(rgb(RED)).child(format!("A {ba_s}")))
                .child(div().text_color(rgb(ACCENT)).child(format!(
                    "act={} · f={} · ok={}",
                    l3.live_book.active_orders(),
                    l3.live_frames,
                    l3.live_applied
                ))),
        );

        live_rows = render_live_side(live_rows, Side::Bid, &bid_pxs[..nb]);

        let err_line = l3
            .live_last_err
            .as_ref()
            .map(|e| div().text_size(px(9.5)).text_color(rgb(RED)).child(format!("ERR: {e}")))
            .unwrap_or_else(|| {
                div()
                    .text_size(px(9.5))
                    .text_color(rgb(MUTED))
                    .child("wss://ws-feed.exchange.coinbase.com · full (mid-stream join)")
            });

        panel_card()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .child(mode_bar)
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(rgb(GREEN))
                            .child("CB full L3"),
                    ),
            )
            .child(live_rows)
            .child(err_line)
    } else {
        panel_card()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .child(mode_bar)
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(rgb(AMBER))
                            .child(l3.last_status.clone()),
                    ),
            )
            .child(l3_actions)
            .child(levels_box)
            .child(itch_bar)
            .child(
                div()
                    .p(px(7.0))
                    .rounded(px(4.0))
                    .bg(rgb(CARD))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .text_size(px(9.5))
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .child(format!("HEX: {}", l3.last_itch_hex)),
                    )
                    .child(
                        div()
                            .text_color(rgb(ACCENT))
                            .child(format!("EV:  {}", l3.last_itch_decoded)),
                    ),
            )
    };

    // --- Right panel: ExecutionReconciler FSM Lab ---
    let (st_fg, st_bg) = match rec.reconciler.state() {
        ReconcileState::Synced => (GREEN, GREEN_BG),
        ReconcileState::Disconnected | ReconcileState::Reconciling => (AMBER, AMBER_BG),
        ReconcileState::DriftHalted => (RED, RED_BG),
    };
    let ks_tripped = rec.kill_switch.is_tripped();

    let rec_actions = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap(px(5.0))
        .child(btn(
            "rec-disc",
            "Disconnect",
            AMBER,
            CARD,
            Box::new(|t| t.state.rec_lab.disconnect()),
            cx,
        ))
        .child(btn(
            "rec-fill",
            "+Missed Fill",
            GREEN,
            CARD,
            Box::new(|t| t.state.rec_lab.inject_missed_fill()),
            cx,
        ))
        .child(btn(
            "rec-zmb",
            "+Zombie",
            AMBER,
            CARD,
            Box::new(|t| t.state.rec_lab.inject_zombie()),
            cx,
        ))
        .child(btn(
            "rec-drift",
            "+Drift",
            RED,
            CARD,
            Box::new(|t| t.state.rec_lab.inject_drift()),
            cx,
        ))
        .child(btn(
            "rec-run1",
            "Reconcile 1×",
            ACCENT,
            0x1f3147,
            Box::new(|t| t.state.rec_lab.reconcile_once()),
            cx,
        ))
        .child(btn(
            "rec-run2",
            "Reconcile 2×",
            ACCENT,
            CARD,
            Box::new(|t| t.state.rec_lab.reconcile_once()),
            cx,
        ))
        .child(btn(
            "rec-rst",
            "Reset",
            MUTED,
            CARD,
            Box::new(|t| t.state.rec_lab.reset()),
            cx,
        ));

    let rep_strip = if let Some(rep) = rec.last_report {
        div()
            .p(px(7.0))
            .rounded(px(4.0))
            .bg(rgb(CARD))
            .border_1()
            .border_color(rgb(BORDER))
            .flex()
            .flex_row()
            .flex_wrap()
            .justify_between()
            .gap(px(6.0))
            .text_size(px(10.0))
            .child(format!("fills {}", rep.applied_fills))
            .child(format!("dupF {}", rep.duplicate_fills_ignored))
            .child(format!("acks {}", rep.acked_orders))
            .child(format!("dupA {}", rep.duplicate_acks_ignored))
            .child(format!("zmb {}", rep.canceled_zombies))
            .child(format!("unk {}", rep.unknown_exchange_orders))
            .child(
                div()
                    .text_color(rgb(if rep.position_drift == 0 { GREEN } else { RED }))
                    .child(format!("drift {}", rep.position_drift)),
            )
            .child(
                div()
                    .text_color(rgb(if rep.kill_switch_tripped { RED } else { GREEN }))
                    .child(if rep.kill_switch_tripped { "KS:TRIP" } else { "KS:OK" }),
            )
    } else {
        div()
            .p(px(7.0))
            .rounded(px(4.0))
            .bg(rgb(CARD))
            .border_1()
            .border_color(rgb(BORDER))
            .text_size(px(10.0))
            .text_color(rgb(MUTED))
            .child("no reconcile pass yet")
    };

    let mut local_list = div()
        .flex_1()
        .p(px(7.0))
        .rounded(px(4.0))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
        .flex()
        .flex_col()
        .gap(px(3.0))
        .text_size(px(10.0))
        .child(
            div()
                .text_color(rgb(ACCENT))
                .child(format!("Local OMS (pos={})", rec.oms.net_position())),
        );
    let mut locals: Vec<_> = rec.oms.iter_active().copied().collect();
    locals.sort_by_key(|o| o.cl_ord_id.0);
    if locals.is_empty() {
        local_list = local_list.child(div().text_color(rgb(MUTED)).child("-"));
    } else {
        for o in locals {
            local_list = local_list.child(format!(
                "#{} {:?} {}/{}@{} {:?}",
                o.cl_ord_id.0, o.side, o.filled_qty.0, o.qty.0, o.price.0, o.state
            ));
        }
    }

    let mut venue_list = div()
        .flex_1()
        .p(px(7.0))
        .rounded(px(4.0))
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
        .flex()
        .flex_col()
        .gap(px(3.0))
        .text_size(px(10.0))
        .child(
            div()
                .text_color(rgb(AMBER))
                .child(format!("Venue Snap (pos={})", rec.venue_net_pos)),
        );
    if rec.venue_open.is_empty() {
        venue_list = venue_list.child(div().text_color(rgb(MUTED)).child("-"));
    } else {
        for eo in &rec.venue_open {
            venue_list = venue_list.child(format!(
                "#{} {:?} {}/{}@{}",
                eo.cl_ord_id.0, eo.side, eo.filled_qty.0, eo.qty.0, eo.price.0
            ));
        }
    }

    let right_panel = panel_card()
        .w(px(460.0))
        .h_full()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(TEXT))
                        .child("ExecutionReconciler FSM"),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(5.0))
                        .child(pill(
                            format!("{:?}", rec.reconciler.state()),
                            rgb(st_fg),
                            rgb(st_bg),
                            rgb(st_fg),
                        ))
                        .child(pill(
                            if ks_tripped { "KS:HALT" } else { "KS:ARMED" },
                            rgb(if ks_tripped { RED } else { GREEN }),
                            rgb(if ks_tripped { RED_BG } else { GREEN_BG }),
                            rgb(if ks_tripped { RED } else { GREEN }),
                        )),
                ),
        )
        .child(rec_actions)
        .child(rep_strip)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(local_list)
                .child(venue_list),
        )
        .child(
            div()
                .text_size(px(10.0))
                .text_color(rgb(MUTED))
                .child(rec.last_status.clone()),
        );

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_row()
        .gap(px(10.0))
        .child(left_panel)
        .child(right_panel)
}
