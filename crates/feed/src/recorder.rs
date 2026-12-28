use lob_core::NormalizedEvent;

/// Sink interface for persisting normalized market events (implemented by `rkyv + zstd`
/// recorder in Milestone 3).
pub trait EventRecorder: Send {
    fn record(&mut self, event: &NormalizedEvent);
}

/// Zero-cost recorder that discards all events.
#[derive(Default)]
pub struct NoopRecorder;

impl EventRecorder for NoopRecorder {
    #[inline]
    fn record(&mut self, _event: &NormalizedEvent) {}
}

/// In-memory recorder useful for deterministic tests and capture inspection.
#[derive(Default)]
pub struct VecRecorder {
    pub events: Vec<NormalizedEvent>,
}

impl VecRecorder {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            events: Vec::with_capacity(cap),
        }
    }
}

impl EventRecorder for VecRecorder {
    fn record(&mut self, event: &NormalizedEvent) {
        self.events.push(*event);
    }
}
