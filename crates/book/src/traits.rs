use lob_core::{BookError, Price, Qty, Side};

/// Single aggregated price level.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct BookLevel {
    pub price: Price,
    pub qty: Qty,
}

/// Zero-allocation L2 order book interface shared by `BTreeBook` and `FlatBook`.
pub trait L2Book {
    fn clear(&mut self);

    fn apply_snapshot(
        &mut self,
        bids: &[(Price, Qty)],
        asks: &[(Price, Qty)],
        last_update_id: u64,
    ) -> Result<(), BookError>;

    fn apply_delta(&mut self, side: Side, price: Price, qty: Qty) -> Result<(), BookError>;

    fn apply_batch(
        &mut self,
        bids: &[(Price, Qty)],
        asks: &[(Price, Qty)],
    ) -> Result<(), BookError>;

    fn best_bid(&self) -> Option<BookLevel>;
    fn best_ask(&self) -> Option<BookLevel>;
    fn qty_at(&self, side: Side, price: Price) -> Qty;
    fn bid_depth(&self) -> usize;
    fn ask_depth(&self) -> usize;

    /// Exact `best_bid + best_ask` in half-ticks (no rounding loss).
    fn mid_price_x2(&self) -> Option<i64>;

    /// Exact `best_ask - best_bid` in ticks.
    fn spread_ticks(&self) -> Option<i64>;

    /// Volume-weighted microprice scaled by `SCALE_PPM` (`ticks * 1_000_000`).
    fn microprice_scaled(&self) -> Option<i64>;

    /// Top-K order book imbalance in parts per million (`[-1_000_000, +1_000_000]`).
    fn top_k_obi_ppm(&self) -> i32;

    /// Writes up to `out.len()` best-to-worst cached top-K levels into caller-supplied slice.
    fn top_k_levels(&self, side: Side, out: &mut [BookLevel]) -> usize;

    /// Writes up to `out.len()` best-to-worst levels into caller-supplied slice (zero alloc).
    /// May return more than `K` levels for depth ladder displays.
    fn depth_levels(&self, side: Side, out: &mut [BookLevel]) -> usize;

    fn last_update_id(&self) -> u64;
    fn set_last_update_id(&mut self, id: u64);
}
