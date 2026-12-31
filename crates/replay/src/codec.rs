use crate::error::ReplayError;
use lob_core::{EventKind, NormalizedEvent, Price, Qty, Side, SymbolId, Venue};
#[cfg(feature = "zstd-codec")]
use lob_feed::EventRecorder;
use rkyv::{Archive, Deserialize, Serialize};
#[cfg(all(feature = "zstd-codec", feature = "wasm-codec"))]
use ruzstd as _;
#[cfg(any(feature = "zstd-codec", feature = "wasm-codec"))]
use std::fs::File;
#[cfg(any(feature = "zstd-codec", feature = "wasm-codec"))]
use std::io::{BufReader, Read};
#[cfg(feature = "zstd-codec")]
use std::io::{BufWriter, Write};
#[cfg(any(feature = "zstd-codec", feature = "wasm-codec"))]
use std::path::Path;

/// 8-byte format header for `lob-engine` `rkyv + zstd` binary tick logs.
pub const MAGIC_HEADER: &[u8; 8] = b"LOBE0001";
#[cfg(feature = "zstd-codec")]
const DEFAULT_CHUNK_SIZE: usize = 4_096;
#[cfg(feature = "zstd-codec")]
const DEFAULT_ZSTD_LEVEL: i32 = 3;

/// Primitive-only `rkyv`-serializable representation of `NormalizedEvent`.
#[derive(Archive, Serialize, Deserialize, Copy, Clone, Debug, Eq, PartialEq)]
pub struct ArchivedEventRecord {
    pub ts_exchange_ns: u64,
    pub ts_recv_ns: u64,
    pub seq: u64,
    pub prev_seq: u64,
    pub price: i64,
    pub qty: i64,
    pub symbol_id: u32,
    pub kind: u8,
    pub side: u8,
    pub venue: u8,
    pub flags: u8,
}

impl From<NormalizedEvent> for ArchivedEventRecord {
    #[inline]
    fn from(ev: NormalizedEvent) -> Self {
        Self {
            ts_exchange_ns: ev.ts_exchange_ns,
            ts_recv_ns: ev.ts_recv_ns,
            seq: ev.seq,
            prev_seq: ev.prev_seq,
            price: ev.price.0,
            qty: ev.qty.0,
            symbol_id: ev.symbol_id.0,
            kind: ev.kind as u8,
            side: ev.side as u8,
            venue: ev.venue as u8,
            flags: ev.flags,
        }
    }
}

impl TryFrom<ArchivedEventRecord> for NormalizedEvent {
    type Error = ReplayError;

    #[inline]
    fn try_from(rec: ArchivedEventRecord) -> Result<Self, Self::Error> {
        let kind = match rec.kind {
            0 => EventKind::BookDelta,
            1 => EventKind::SnapshotLevel,
            2 => EventKind::SnapshotEnd,
            3 => EventKind::Trade,
            4 => EventKind::BookReset,
            5 => EventKind::Heartbeat,
            other => {
                return Err(ReplayError::InvalidDiscriminant {
                    field: "kind",
                    value: other,
                });
            }
        };
        let side = match rec.side {
            0 => Side::Bid,
            1 => Side::Ask,
            other => {
                return Err(ReplayError::InvalidDiscriminant {
                    field: "side",
                    value: other,
                });
            }
        };
        let venue = match rec.venue {
            0 => Venue::BinanceUsdm,
            1 => Venue::Hyperliquid,
            2 => Venue::Replay,
            3 => Venue::Alpaca,
            other => {
                return Err(ReplayError::InvalidDiscriminant {
                    field: "venue",
                    value: other,
                });
            }
        };
        Ok(NormalizedEvent {
            ts_exchange_ns: rec.ts_exchange_ns,
            ts_recv_ns: rec.ts_recv_ns,
            seq: rec.seq,
            prev_seq: rec.prev_seq,
            price: Price(rec.price),
            qty: Qty(rec.qty),
            symbol_id: SymbolId(rec.symbol_id),
            kind,
            side,
            venue,
            flags: rec.flags,
            _pad: [0u8; 8],
        })
    }
}

/// Chunked `rkyv + zstd` binary tick recorder implementing `lob_feed::EventRecorder`.
#[cfg(feature = "zstd-codec")]
pub struct RkyvZstdRecorder<W: Write + Send> {
    writer: BufWriter<W>,
    buffer: Vec<ArchivedEventRecord>,
    chunk_size: usize,
    zstd_level: i32,
    events_written: u64,
    finished: bool,
}

#[cfg(feature = "zstd-codec")]
impl RkyvZstdRecorder<File> {
    pub fn create(path: impl AsRef<Path>) -> Result<Self, ReplayError> {
        let file = File::create(path)?;
        Self::new(file, DEFAULT_CHUNK_SIZE, DEFAULT_ZSTD_LEVEL)
    }
}

#[cfg(feature = "zstd-codec")]
impl<W: Write + Send> RkyvZstdRecorder<W> {
    pub fn new(writer: W, chunk_size: usize, zstd_level: i32) -> Result<Self, ReplayError> {
        let mut bw = BufWriter::new(writer);
        bw.write_all(MAGIC_HEADER)?;
        let chunk = chunk_size.max(1);
        Ok(Self {
            writer: bw,
            buffer: Vec::with_capacity(chunk),
            chunk_size: chunk,
            zstd_level,
            events_written: 0,
            finished: false,
        })
    }

    #[inline]
    pub fn events_written(&self) -> u64 {
        self.events_written
    }

    pub fn push(&mut self, event: &NormalizedEvent) -> Result<(), ReplayError> {
        self.buffer.push(ArchivedEventRecord::from(*event));
        self.events_written += 1;
        if self.buffer.len() >= self.chunk_size {
            self.flush_chunk()?;
        }
        Ok(())
    }

    pub fn flush_chunk(&mut self) -> Result<(), ReplayError> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let raw = rkyv::to_bytes::<rkyv::rancor::Error>(&self.buffer)
            .map_err(|e| ReplayError::CorruptPayload(e.to_string()))?;
        let compressed = zstd::encode_all(raw.as_slice(), self.zstd_level)?;
        let len = u32::try_from(compressed.len())
            .map_err(|_| ReplayError::CorruptPayload("compressed frame exceeds u32".to_owned()))?;
        self.writer.write_all(&len.to_le_bytes())?;
        self.writer.write_all(&compressed)?;
        self.buffer.clear();
        Ok(())
    }

    pub fn finish(mut self) -> Result<u64, ReplayError> {
        self.flush_chunk()?;
        self.writer.flush()?;
        self.finished = true;
        Ok(self.events_written)
    }
}

#[cfg(feature = "zstd-codec")]
impl<W: Write + Send> Drop for RkyvZstdRecorder<W> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.flush_chunk();
            let _ = self.writer.flush();
        }
    }
}

#[cfg(feature = "zstd-codec")]
impl<W: Write + Send> EventRecorder for RkyvZstdRecorder<W> {
    fn record(&mut self, event: &NormalizedEvent) {
        let _ = self.push(event);
    }
}

#[cfg(any(feature = "zstd-codec", feature = "wasm-codec"))]
fn decode_zstd(bytes: &[u8]) -> Result<Vec<u8>, ReplayError> {
    #[cfg(feature = "zstd-codec")]
    {
        zstd::decode_all(bytes).map_err(ReplayError::Io)
    }
    #[cfg(all(not(feature = "zstd-codec"), feature = "wasm-codec"))]
    {
        let mut decoder = ruzstd::decoding::StreamingDecoder::new(bytes)
            .map_err(|e| ReplayError::CorruptPayload(e.to_string()))?;
        let mut out = Vec::new();
        decoder.read_to_end(&mut out)?;
        Ok(out)
    }
}

/// Streaming reader for chunked `rkyv + zstd` binary tick logs.
/// Uses native `zstd` when `zstd-codec` is enabled, or pure-Rust `ruzstd` under `wasm-codec`.
#[cfg(any(feature = "zstd-codec", feature = "wasm-codec"))]
pub struct RkyvZstdReader<R: Read> {
    reader: BufReader<R>,
    chunk: Vec<ArchivedEventRecord>,
    pos: usize,
    done: bool,
}

#[cfg(any(feature = "zstd-codec", feature = "wasm-codec"))]
impl RkyvZstdReader<File> {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ReplayError> {
        let file = File::open(path)?;
        Self::new(file)
    }
}

#[cfg(any(feature = "zstd-codec", feature = "wasm-codec"))]
impl<R: Read> RkyvZstdReader<R> {
    pub fn new(reader: R) -> Result<Self, ReplayError> {
        let mut br = BufReader::new(reader);
        let mut magic = [0u8; 8];
        br.read_exact(&mut magic).map_err(|_| ReplayError::BadMagic)?;
        if &magic != MAGIC_HEADER {
            return Err(ReplayError::BadMagic);
        }
        Ok(Self {
            reader: br,
            chunk: Vec::new(),
            pos: 0,
            done: false,
        })
    }

    fn read_next_chunk(&mut self) -> Result<bool, ReplayError> {
        let mut len_buf = [0u8; 4];
        match self.reader.read_exact(&mut len_buf) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                self.done = true;
                return Ok(false);
            }
            Err(e) => return Err(ReplayError::Io(e)),
        }
        let len = u32::from_le_bytes(len_buf) as usize;
        let mut compressed = vec![0u8; len];
        self.reader.read_exact(&mut compressed)?;
        let raw = decode_zstd(&compressed)?;
        let records = rkyv::from_bytes::<Vec<ArchivedEventRecord>, rkyv::rancor::Error>(&raw)
            .map_err(|e| ReplayError::CorruptPayload(e.to_string()))?;
        self.chunk = records;
        self.pos = 0;
        Ok(!self.chunk.is_empty())
    }
}

#[cfg(any(feature = "zstd-codec", feature = "wasm-codec"))]
impl<R: Read> Iterator for RkyvZstdReader<R> {
    type Item = Result<NormalizedEvent, ReplayError>;

    fn next(&mut self) -> Option<Self::Item> {
        while !self.done {
            if self.pos < self.chunk.len() {
                let rec = self.chunk[self.pos];
                self.pos += 1;
                return Some(NormalizedEvent::try_from(rec));
            }
            match self.read_next_chunk() {
                Ok(true) => continue,
                Ok(false) => return None,
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
            }
        }
        None
    }
}
