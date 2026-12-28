use lob_book::{EventConsumer, L2Book};
use lob_core::{EventKind, NormalizedEvent, Price, Qty, Side, SymbolId, Venue};

const POLL_CHUNK: usize = 64;
const PENDING_INIT_CAP: usize = 2_048;

/// Counters maintained on the single-writer engine thread.
#[derive(Copy, Clone, Default, Debug, Eq, PartialEq)]
pub struct EngineStats {
    pub events_processed: u64,
    pub snapshots_applied: u64,
    pub batches_applied: u64,
    pub trades_seen: u64,
    pub resets_seen: u64,
    pub cross_resets: u64,
}

/// Lock-free single-writer engine consumer owning both the `L2Book` and the `rtrb`
/// `EventConsumer`. Zero `Mutex`/`RwLock`/`Arc`, zero heap allocations in `poll_batch`
/// for snapshots/batches within pre-allocated capacity (`2048` levels/side).
pub struct FeedEngineConsumer<B: L2Book> {
    book: B,
    rx: EventConsumer,
    pending_bids: Vec<(Price, Qty)>,
    pending_asks: Vec<(Price, Qty)>,
    stats: EngineStats,
}

impl<B: L2Book> FeedEngineConsumer<B> {
    pub fn new(book: B, rx: EventConsumer) -> Self {
        Self {
            book,
            rx,
            pending_bids: Vec::with_capacity(PENDING_INIT_CAP),
            pending_asks: Vec::with_capacity(PENDING_INIT_CAP),
            stats: EngineStats::default(),
        }
    }

    #[inline]
    pub fn book(&self) -> &B {
        &self.book
    }

    #[inline]
    pub fn book_mut(&mut self) -> &mut B {
        &mut self.book
    }

    #[inline]
    pub fn stats(&self) -> EngineStats {
        self.stats
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rx.is_empty()
    }

    /// Drains up to `64` events from the SPSC ring buffer into a stack buffer and applies
    /// them sequentially to the owned order book.
    pub fn poll_batch(&mut self) -> usize {
        let dummy = NormalizedEvent::book_delta(
            0,
            0,
            0,
            0,
            SymbolId(0),
            Venue::BinanceUsdm,
            Side::Bid,
            Price(0),
            Qty::ZERO,
            0,
        );
        let mut buf = [dummy; POLL_CHUNK];
        let n = self.rx.pop_batch(&mut buf);
        for ev in &buf[..n] {
            self.apply_event(ev);
        }
        n
    }

    #[inline]
    pub fn apply_event(&mut self, ev: &NormalizedEvent) {
        self.stats.events_processed += 1;
        match ev.kind {
            EventKind::BookReset => {
                self.pending_bids.clear();
                self.pending_asks.clear();
                self.book.clear();
                self.stats.resets_seen += 1;
            }
            EventKind::SnapshotLevel => match ev.side {
                Side::Bid => self.pending_bids.push((ev.price, ev.qty)),
                Side::Ask => self.pending_asks.push((ev.price, ev.qty)),
            },
            EventKind::SnapshotEnd => {
                if self
                    .book
                    .apply_snapshot(&self.pending_bids, &self.pending_asks, ev.seq)
                    .is_ok()
                {
                    self.stats.snapshots_applied += 1;
                } else {
                    self.book.clear();
                    self.stats.cross_resets += 1;
                }
                self.pending_bids.clear();
                self.pending_asks.clear();
            }
            EventKind::BookDelta => {
                match ev.side {
                    Side::Bid => self.pending_bids.push((ev.price, ev.qty)),
                    Side::Ask => self.pending_asks.push((ev.price, ev.qty)),
                }
                if ev.is_last_in_batch() {
                    if self
                        .book
                        .apply_batch(&self.pending_bids, &self.pending_asks)
                        .is_ok()
                    {
                        self.book.set_last_update_id(ev.seq);
                        self.stats.batches_applied += 1;
                    } else {
                        self.book.clear();
                        self.stats.cross_resets += 1;
                    }
                    self.pending_bids.clear();
                    self.pending_asks.clear();
                }
            }
            EventKind::Trade => {
                self.stats.trades_seen += 1;
            }
            EventKind::Heartbeat => {}
        }
    }
}
