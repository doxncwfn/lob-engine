pub mod bench_tab;
pub mod charts;
pub mod header;
pub mod l3_tab;
pub mod live;
pub use live as live_tab;
pub mod order_flow_charts;
pub mod replay_tab;
pub mod strategy_tab;
pub mod vol;
pub use vol as vol_tab;

use gpui::{Div, Rgba, div, prelude::*, px, rgb};

pub const BG: u32 = 0x0b0f14;
pub const PANEL: u32 = 0x11161d;
pub const CARD: u32 = 0x161b22;
pub const BORDER: u32 = 0x252d38;
pub const TEXT: u32 = 0xe6edf3;
pub const MUTED: u32 = 0x9ca7b4;
pub const ACCENT: u32 = 0x58a6ff;
pub const GREEN: u32 = 0x3fb950;
pub const GREEN_BG: u32 = 0x12301a;
pub const RED: u32 = 0xf85149;
pub const RED_BG: u32 = 0x38161a;
pub const AMBER: u32 = 0xd29922;
pub const AMBER_BG: u32 = 0x2c2210;

pub fn pill(label: impl Into<String>, fg: Rgba, bg: Rgba, border: Rgba) -> Div {
    div()
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(4.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(11.0))
        .text_color(fg)
        .child(label.into())
}

pub fn panel_card() -> Div {
    div()
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded(px(8.0))
        .p(px(12.0))
}
