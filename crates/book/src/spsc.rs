use lob_core::{BookError, NormalizedEvent};
use rtrb::{Consumer, Producer, RingBuffer};

/// Lock-free single-producer handle for normalized market data events.
pub struct EventProducer {
    inner: Producer<NormalizedEvent>,
}

/// Lock-free single-consumer handle for normalized market data events.
pub struct EventConsumer {
    inner: Consumer<NormalizedEvent>,
}

/// Creates a bounded lock-free SPSC ring buffer carrying `NormalizedEvent`.
pub fn event_channel(capacity: usize) -> (EventProducer, EventConsumer) {
    let (prod, cons) = RingBuffer::new(capacity);
    (EventProducer { inner: prod }, EventConsumer { inner: cons })
}

impl EventProducer {
    #[inline]
    pub fn try_push(&mut self, event: NormalizedEvent) -> Result<(), BookError> {
        self.inner.push(event).map_err(|_| BookError::RingBufferFull)
    }

    #[inline]
    pub fn slots(&self) -> usize {
        self.inner.slots()
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.inner.is_full()
    }
}

impl EventConsumer {
    #[inline]
    pub fn try_pop(&mut self) -> Option<NormalizedEvent> {
        self.inner.pop().ok()
    }

    /// Drains up to `dst.len()` events into `dst` without allocating.
    #[inline]
    pub fn pop_batch(&mut self, dst: &mut [NormalizedEvent]) -> usize {
        let avail = self.inner.slots().min(dst.len());
        if avail == 0 {
            return 0;
        }
        let Ok(chunk) = self.inner.read_chunk(avail) else {
            return 0;
        };
        let (first, second) = chunk.as_slices();
        let n1 = first.len();
        dst[..n1].copy_from_slice(first);
        let n2 = second.len();
        if n2 > 0 {
            dst[n1..(n1 + n2)].copy_from_slice(second);
        }
        let total = n1 + n2;
        chunk.commit_all();
        total
    }

    #[inline]
    pub fn slots(&self) -> usize {
        self.inner.slots()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lob_core::{Price, Qty, Side, SymbolId, Venue};

    fn make_ev(seq: u64) -> NormalizedEvent {
        NormalizedEvent::book_delta(
            seq,
            seq,
            seq,
            seq.saturating_sub(1),
            SymbolId(1),
            Venue::BinanceUsdm,
            Side::Bid,
            Price(100_000 + seq as i64),
            Qty(10),
            0,
        )
    }

    #[test]
    fn fifo_full_empty_and_batch_drain() {
        let (mut tx, mut rx) = event_channel(4);
        assert!(rx.is_empty());
        assert_eq!(rx.try_pop(), None);

        for i in 1..=4 {
            tx.try_push(make_ev(i)).unwrap();
        }
        assert!(tx.is_full());
        assert_eq!(tx.try_push(make_ev(5)), Err(BookError::RingBufferFull));

        assert_eq!(rx.try_pop().unwrap().seq, 1);
        tx.try_push(make_ev(5)).unwrap();

        // Now ring buffer wraps around: [2, 3, 4, 5].
        let mut out = [make_ev(0); 8];
        let n = rx.pop_batch(&mut out);
        assert_eq!(n, 4);
        let seqs: Vec<u64> = out[..n].iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![2, 3, 4, 5]);
        assert!(rx.is_empty());
    }
}
