mod dom;
mod ticket;

use crate::LobPlayground;
use crate::views::charts;
use gpui::{Context, IntoElement, Window, div, prelude::*, px};
use lob_book::L2Book;

pub fn render_live_tab(
    view: &mut LobPlayground,
    window: &mut Window,
    cx: &mut Context<LobPlayground>,
) -> impl IntoElement {
    let pdec = view.state.live.venue.price_decimals();
    let qdec = view.state.live.venue.qty_decimals();
    let mid_x2_opt = view.state.live.book.mid_price_x2();
    let effective_bracket = view.state.live.effective_bracket();
    let (asks_for_chart, bids_for_chart) = view.state.ladder_snapshot();

    let mid_col = dom::render_dom_col(view, cx);
    let right_col = ticket::render_right_col(view, pdec, qdec, cx);

    let left_col = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(charts::render_mini_candles(
            &view.state.live.candles,
            pdec,
            effective_bracket,
            &mut view.chart_anim,
            window,
            cx,
        ))
        .child(
            div()
                .w_full()
                .h(px(240.0))
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(charts::render_cumulative_depth(
                    &asks_for_chart,
                    &bids_for_chart,
                    mid_x2_opt,
                    pdec,
                    qdec,
                    &mut view.chart_anim,
                    window,
                    cx,
                ))
                .child(charts::render_sparkline(
                    &view.state.live.sparkline,
                    pdec,
                    &mut view.chart_anim,
                    window,
                )),
        );

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_row()
        .gap(px(8.0))
        .child(left_col)
        .child(mid_col)
        .child(right_col)
}
