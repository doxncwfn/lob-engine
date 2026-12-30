use crate::LobPlayground;
use crate::state::run_in_browser_bench;
use crate::views::{
    ACCENT, AMBER, BORDER, CARD, GREEN, GREEN_BG, MUTED, TEXT, panel_card, pill,
};
use crate::web_io::browser_now_ns;
use gpui::{Context, IntoElement, div, prelude::*, px, relative, rgb};

pub fn render_bench_tab(
    view: &LobPlayground,
    cx: &mut Context<LobPlayground>,
) -> impl IntoElement {
    let bench_bar = |label: &'static str, bt_ns: u32, flat_ns: u32, speedup: &'static str| {
        let max_ns = bt_ns.max(flat_ns).max(1) as f32;
        let bt_frac = (bt_ns as f32 / max_ns).clamp(0.05, 1.0);
        let flat_frac = (flat_ns as f32 / max_ns).clamp(0.05, 1.0);
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .text_size(px(12.0))
                    .child(div().text_color(rgb(TEXT)).child(label))
                    .child(
                        div()
                            .text_color(rgb(GREEN))
                            .child(format!("FlatBook {speedup} faster")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(11.0))
                    .child(div().w(px(90.0)).text_color(rgb(MUTED)).child("BTreeBook"))
                    .child(
                        div()
                            .flex_1()
                            .h(px(12.0))
                            .bg(rgb(CARD))
                            .rounded(px(3.0))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(bt_frac))
                                    .bg(rgb(0x4f5b6b))
                                    .rounded(px(3.0)),
                            ),
                    )
                    .child(
                        div()
                            .w(px(76.0))
                            .text_color(rgb(MUTED))
                            .child(format!("{bt_ns} ns")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(11.0))
                    .child(div().w(px(90.0)).text_color(rgb(ACCENT)).child("FlatBook"))
                    .child(
                        div()
                            .flex_1()
                            .h(px(12.0))
                            .bg(rgb(CARD))
                            .rounded(px(3.0))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(flat_frac))
                                    .bg(rgb(ACCENT))
                                    .rounded(px(3.0)),
                            ),
                    )
                    .child(
                        div()
                            .w(px(76.0))
                            .text_color(rgb(TEXT))
                            .child(format!("{flat_ns} ns")),
                    ),
            )
    };

    let native_card = panel_card()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(px(14.0))
                        .text_color(rgb(TEXT))
                        .child("Native Benchmarks — Apple M1 Max (arm64, LTO fat, codegen-units=1)"),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(5.0))
                        .child(pill("dhat L2+OMS: 0B", rgb(GREEN), rgb(GREEN_BG), rgb(GREEN)))
                        .child(pill("dhat L3: 0B", rgb(GREEN), rgb(GREEN_BG), rgb(GREEN)))
                        .child(pill("dhat Parsers: 0B", rgb(GREEN), rgb(GREEN_BG), rgb(GREEN))),
                ),
        )
        .child(bench_bar("Criterion · apply_delta_hot (near-mid)", 30, 11, "2.74×"))
        .child(bench_bar("Criterion · apply_delta_churn (insert/delete)", 47, 18, "2.64×"))
        .child(bench_bar("Criterion · apply_batch_20 (10B + 10A)", 806, 179, "4.50×"))
        .child(
            div()
                .p(px(8.0))
                .rounded(px(5.0))
                .bg(rgb(CARD))
                .border_1()
                .border_color(rgb(BORDER))
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_between()
                .gap(px(8.0))
                .text_size(px(11.0))
                .child(div().text_color(rgb(GREEN)).child("Risk+OMS: 35 / 41 / 58 ns"))
                .child(div().text_color(rgb(ACCENT)).child("T2T Flat: 59 / 68 / 251 ns"))
                .child(div().text_color(rgb(TEXT)).child("L3: add+cxl 19.3ns · red 4.4ns · inc 7.0ns · repr 9.1ns · ahead 2.3ns"))
                .child(div().text_color(rgb(AMBER)).child("Parsers: depth20 683ns vs 3.20µs (4.69×) · aggTrade 218ns (2.62×) · ITCH 4.2ns (7.94 GiB/s)")),
        );

    let wasm_body = if let Some(res) = view.state.bench_result {
        let bt_ns = res.btree_ns_per_op();
        let flat_ns = res.flat_ns_per_op();
        let risk_ns = res.risk_oms_ns_per_op();
        let l3_ns = res.l3_ns_per_op();
        let scan_ns = res.fast_scan_ns_per_op();
        let itch_ns = res.itch_ns_per_op();
        let ratio_x10 = (bt_ns * 10) / flat_ns.max(1);
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .text_size(px(11.0))
            .child(
                div()
                    .p(px(8.0))
                    .rounded(px(5.0))
                    .bg(rgb(CARD))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .justify_between()
                    .gap(px(8.0))
                    .child(format!("ops={}", res.ops))
                    .child(format!("BTree {bt_ns}ns"))
                    .child(div().text_color(rgb(ACCENT)).child(format!("Flat {flat_ns}ns")))
                    .child(
                        div()
                            .text_color(rgb(GREEN))
                            .child(format!("{}.{}×", ratio_x10 / 10, ratio_x10 % 10)),
                    )
                    .child(format!("OMS {risk_ns}ns"))
                    .child(div().text_color(rgb(ACCENT)).child(format!("L3 {l3_ns}ns")))
                    .child(div().text_color(rgb(AMBER)).child(format!("Scan {scan_ns}ns")))
                    .child(div().text_color(rgb(GREEN)).child(format!("ITCH {itch_ns}ns"))),
            )
    } else {
        div()
            .text_size(px(12.0))
            .text_color(rgb(MUTED))
            .child("Click button above to benchmark BTreeBook vs FlatBook vs Risk+OMS live inside this browser WASM sandbox.")
    };

    let wasm_card = panel_card()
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
                        .text_size(px(14.0))
                        .text_color(rgb(AMBER))
                        .child("Interactive In-Browser WASM Microbenchmark (Playground Only)"),
                )
                .child(
                    div()
                        .id("btn-run-wasm-bench")
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(5.0))
                        .cursor_pointer()
                        .bg(rgb(ACCENT))
                        .text_size(px(12.0))
                        .text_color(rgb(0x0b0f14))
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            let res = run_in_browser_bench(25_000, || browser_now_ns() / 1_000);
                            this.state.bench_result = Some(res);
                            cx.notify();
                        }))
                        .child("Run 25k-op WASM Benchmark"),
                ),
        )
        .child(wasm_body);

    let strat_card = panel_card()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .text_size(px(12.0))
                .child(
                    div()
                        .text_color(rgb(TEXT))
                        .child("M10 Strategy Hot-Path vs Bottleneck Probes (Native M1 Max)"),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(AMBER))
                        .child("~13,000× slow-path separation"),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .child(pill("A-S 23.6 ns", rgb(GREEN), rgb(GREEN_BG), rgb(GREEN)))
                .child(pill("OFI 24.3 ns", rgb(GREEN), rgb(GREEN_BG), rgb(GREEN)))
                .child(pill("OU 25.3 ns", rgb(GREEN), rgb(GREEN_BG), rgb(GREEN)))
                .child(pill("B76G 48.4 ns", rgb(ACCENT), rgb(CARD), rgb(ACCENT)))
                .child(pill("ICHI 90.2 ns", rgb(ACCENT), rgb(CARD), rgb(ACCENT)))
                .child(pill("SVI Refit 310.2 µs", rgb(AMBER), rgb(CARD), rgb(AMBER)))
                .child(pill("MC 2k 317.7 µs", rgb(AMBER), rgb(CARD), rgb(AMBER))),
        );

    let arch_card = panel_card()
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(13.0))
                .text_color(rgb(TEXT))
                .child("Zero-Regression Engine Architecture (Native vs Browser WASM)"),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .text_size(px(12.0))
                .text_color(rgb(MUTED))
                .child("• Fixed-point only on hot path: Price(i64) ticks, Qty(i64) lots, i128 microprice/OBI/notional — zero f64 in core, book, oms, replay.")
                .child("• Lock-free single-writer: Tokio + sonic-rs I/O thread (µs–ms) pushes 64B #[repr(C, align(64))] NormalizedEvent over rtrb SPSC → dedicated engine thread.")
                .child("• Exact Binance USD-M Futures Sync FSM: buffer deltas → REST snapshot → discard u < lastUpdateId → align U <= id <= u → validate pu == prev_u.")
                .child("• Deterministic Replay: LOBE0001 (rkyv 0.8 + zstd / pure-Rust ruzstd in WASM), conservative FIFO qty_ahead queue tracker, d_md/d_ord latency injection, SHA-256 verification.")
                .child("• Correctness Gates: proptest (320 book cases + 256 OMS cases), feed_sync_e2e multi-thread tests, replay_determinism SHA-256 test, dhat 0-alloc release gate."),
        );

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(native_card)
        .child(strat_card)
        .child(wasm_card)
        .child(arch_card)
}
