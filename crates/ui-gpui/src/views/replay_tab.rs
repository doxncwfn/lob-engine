use crate::LobPlayground;
use crate::state::fmt_fixed;
use crate::views::{
    ACCENT, BORDER, CARD, GREEN, GREEN_BG, MUTED, RED, RED_BG, TEXT, order_flow_charts,
    panel_card, pill,
};
use crate::web_io::trigger_file_picker;
use gpui::{Context, IntoElement, div, prelude::*, px, rgb};
use lob_core::Side;
use std::rc::Rc;

pub fn render_replay_tab(
    view: &LobPlayground,
    cx: &mut Context<LobPlayground>,
) -> impl IntoElement {
    let r = &view.state.replay;

    let step_btn = |id: &'static str,
                    label: &'static str,
                    selected: bool,
                    on_hit: Box<dyn Fn(&mut LobPlayground)>| {
        div()
            .id(id)
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .bg(rgb(if selected { 0x1f3147 } else { CARD }))
            .border_1()
            .border_color(rgb(if selected { ACCENT } else { BORDER }))
            .text_size(px(11.0))
            .text_color(rgb(if selected { ACCENT } else { MUTED }))
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                on_hit(this);
                cx.notify();
            }))
            .child(label)
    };

    let mut md_row = div().flex().flex_row().items_center().gap(px(6.0)).child(
        div()
            .w(px(140.0))
            .text_size(px(12.0))
            .text_color(rgb(MUTED))
            .child("d_md feed latency:"),
    );
    for (id, label, us) in [
        ("md-0", "0 µs", 0u64),
        ("md-500", "500 µs", 500),
        ("md-2000", "2 ms", 2_000),
        ("md-10000", "10 ms", 10_000),
    ] {
        md_row = md_row.child(step_btn(
            id,
            label,
            r.md_latency_us == us,
            Box::new(move |this| this.state.replay.md_latency_us = us),
        ));
    }

    let mut ord_row = div().flex().flex_row().items_center().gap(px(6.0)).child(
        div()
            .w(px(140.0))
            .text_size(px(12.0))
            .text_color(rgb(MUTED))
            .child("d_ord order latency:"),
    );
    for (id, label, us) in [
        ("ord-0", "0 µs", 0u64),
        ("ord-200", "200 µs", 200),
        ("ord-1000", "1 ms", 1_000),
        ("ord-25000", "25 ms", 25_000),
    ] {
        ord_row = ord_row.child(step_btn(
            id,
            label,
            r.ord_latency_us == us,
            Box::new(move |this| this.state.replay.ord_latency_us = us),
        ));
    }

    let mut obi_row = div().flex().flex_row().items_center().gap(px(6.0)).child(
        div()
            .w(px(140.0))
            .text_size(px(12.0))
            .text_color(rgb(MUTED))
            .child("OBI threshold:"),
    );
    for (id, label, ppm) in [
        ("obi-20k", "20k ppm", 20_000i32),
        ("obi-50k", "50k ppm", 50_000),
        ("obi-150k", "150k ppm", 150_000),
        ("obi-300k", "300k ppm", 300_000),
    ] {
        obi_row = obi_row.child(step_btn(
            id,
            label,
            r.obi_threshold_ppm == ppm,
            Box::new(move |this| this.state.replay.obi_threshold_ppm = ppm),
        ));
    }

    let inbox_for_picker = Rc::clone(&view.inbox);
    let controls = panel_card()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(rgb(TEXT))
                                .child(format!("Capture: {}", r.capture_name)),
                        )
                        .child(pill(
                            "Drag & drop .lobe anywhere",
                            rgb(MUTED),
                            rgb(CARD),
                            rgb(BORDER),
                        )),
                )
                .child(
                    div()
                        .id("btn-load-lobe")
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(5.0))
                        .cursor_pointer()
                        .bg(rgb(CARD))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .text_size(px(11.0))
                        .text_color(rgb(TEXT))
                        .on_click(cx.listener(move |_this, _ev, _window, _cx| {
                            trigger_file_picker(Rc::clone(&inbox_for_picker));
                        }))
                        .child("Load .lobe file"),
                ),
        )
        .child(md_row)
        .child(ord_row)
        .child(obi_row)
        .child(
            div()
                .id("btn-run-replay")
                .w(px(260.0))
                .px(px(14.0))
                .py(px(8.0))
                .rounded(px(5.0))
                .cursor_pointer()
                .bg(rgb(ACCENT))
                .text_size(px(12.0))
                .text_color(rgb(0x0b0f14))
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.state.replay.run_and_verify();
                    cx.notify();
                }))
                .child("Run & Verify Determinism (2×)"),
        );

    let result_card = if let Some(err) = &r.error {
        panel_card().child(div().text_color(rgb(RED)).child(err.clone()))
    } else if let Some(v) = &r.last_run {
        let res = &v.result;
        let badge = if v.bit_exact_match {
            pill(
                "BIT-EXACT MATCH (Run 1 == Run 2)",
                rgb(GREEN),
                rgb(GREEN_BG),
                rgb(GREEN),
            )
        } else {
            pill("MISMATCH", rgb(RED), rgb(RED_BG), rgb(RED))
        };

        let mut fills_box = div().flex().flex_col().gap(px(2.0)).text_size(px(11.0));
        for f in res.fills.iter().take(18) {
            let side_color = if f.side == Side::Bid { GREEN } else { RED };
            let role = if f.is_maker { "MAKER" } else { "TAKER" };
            fills_box = fills_box.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(14.0))
                    .child(format!("#{:<4}", f.cl_ord_id.0))
                    .child(
                        div()
                            .w(px(40.0))
                            .text_color(rgb(side_color))
                            .child(format!("{:?}", f.side)),
                    )
                    .child(div().w(px(90.0)).child(fmt_fixed(f.price.0, 2)))
                    .child(div().w(px(70.0)).child(fmt_fixed(f.qty.0, 3)))
                    .child(div().w(px(55.0)).text_color(rgb(MUTED)).child(role))
                    .child(div().text_color(rgb(MUTED)).child(format!("t={} ns", f.ts_ns))),
            );
        }

        panel_card()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .child(badge)
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(MUTED))
                            .child(format!(
                                "events={}  orders={}  rejected={}  fills={}  net_pos={}  bought={}  sold={}",
                                res.events_processed,
                                res.orders_submitted,
                                res.orders_rejected,
                                res.fills.len(),
                                res.net_position,
                                res.total_bought_qty,
                                res.total_sold_qty,
                            )),
                    ),
            )
            .child(
                div()
                    .p(px(8.0))
                    .rounded(px(5.0))
                    .bg(rgb(CARD))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .child(format!("fills_hash (SHA-256) : {}", v.fills_hash_hex))
                    .child(format!("book_hash  (SHA-256) : {}", v.book_hash_hex)),
            )
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(rgb(MUTED))
                    .child(format!(
                        "Order-Flow Replay · bars={} · net CVD={:+}",
                        r.flow_candles.candles.len(),
                        r.flow_candles.candles.back().map(|c| c.cum_delta).unwrap_or(0)
                    )),
            )
            .child(order_flow_charts::render_cvd_panel(
                r.flow_candles.visible_cvd(),
                r.flow_candles.visible_count.max(1),
                1.0,
            ))
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(MUTED))
                    .pb(px(3.0))
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child("Conservative FIFO Queue Fill Tape (first 18 fills)"),
            )
            .child(fills_box)
    } else {
        panel_card().child(
            div()
                .text_color(rgb(MUTED))
                .child("Click 'Run & Verify Determinism (2×)' to execute replay."),
        )
    };

    div()
        .w_full()
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(controls)
        .child(result_card)
}
