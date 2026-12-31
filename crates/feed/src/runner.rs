use crate::alpaca::{AlpacaAdapter, AlpacaBookEmitter, AlpacaWsMessage};
use crate::binance::{BinanceSyncFsm, BinanceUsdmAdapter, FsmAction};
use crate::error::FeedError;
use crate::hyperliquid::{HyperliquidAdapter, emit_snapshot_events, trade_to_event};
use crate::recorder::EventRecorder;
use crate::traits::{ParsedWsMessage, VenueAdapter};
use futures_util::{SinkExt, StreamExt};
use lob_book::EventProducer;
use lob_core::NormalizedEvent;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, warn};

/// Counters tracked on the async I/O thread (`µs–ms` external domain).
#[derive(Copy, Clone, Default, Debug, Eq, PartialEq)]
pub struct FeedIoStats {
    pub ws_frames: u64,
    pub events_emitted: u64,
    pub parse_errors: u64,
    pub resyncs: u64,
    pub backpressure_yields: u64,
}

#[inline]
fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

async fn push_events(
    events: &[NormalizedEvent],
    tx: &mut EventProducer,
    recorder: &mut impl EventRecorder,
    stats: &mut FeedIoStats,
    stop: &AtomicBool,
) {
    for ev in events {
        recorder.record(ev);
        loop {
            match tx.try_push(*ev) {
                Ok(()) => {
                    stats.events_emitted += 1;
                    break;
                }
                Err(_) => {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    stats.backpressure_yields += 1;
                    tokio::task::yield_now().await;
                }
            }
        }
    }
}

/// Runs the live Binance USD-M Futures WS + REST snapshot sync loop on the I/O thread,
/// forwarding normalized events over `rtrb` to the engine thread.
pub async fn run_binance_feed(
    adapter: &BinanceUsdmAdapter,
    tx: &mut EventProducer,
    recorder: &mut impl EventRecorder,
    stop: Arc<AtomicBool>,
) -> Result<FeedIoStats, FeedError> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| FeedError::Http(e.to_string()))?;
    let snapshot_url = adapter
        .rest_snapshot_url()
        .ok_or_else(|| FeedError::Protocol("missing Binance REST snapshot URL".to_owned()))?;
    let depth_ws_url = adapter.depth_ws_url();
    let trades_ws_url = adapter.trades_ws_url();

    let mut stats = FeedIoStats::default();
    let mut fsm = BinanceSyncFsm::new(adapter.spec().symbol_id);
    let mut out = Vec::with_capacity(2_048);

    while !stop.load(Ordering::Relaxed) {
        let (ws_stream, _) = match connect_async(&depth_ws_url).await {
            Ok(pair) => pair,
            Err(e) => {
                warn!("binance depth ws connect error: {e}");
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
        };
        let (mut depth_write, mut depth_read) = ws_stream.split();
        let (mut trades_write, mut trades_read) = match connect_async(&trades_ws_url).await {
            Ok((stream, _)) => {
                let (w, r) = stream.split();
                (Some(w), Some(r))
            }
            Err(e) => {
                warn!("binance market trades ws connect error: {e}");
                (None, None)
            }
        };
        out.clear();
        fsm.reset(now_ns(), 0, &mut out);
        push_events(&out, tx, recorder, &mut stats, &stop).await;

        let mut need_snapshot = true;
        let mut buffered_before_snap = 0usize;

        while !stop.load(Ordering::Relaxed) {
            if need_snapshot && buffered_before_snap >= 1 {
                match fetch_snapshot(&client, &snapshot_url, adapter).await {
                    Ok(snap) => {
                        out.clear();
                        let action = fsm.on_snapshot(snap, &mut out);
                        push_events(&out, tx, recorder, &mut stats, &stop).await;
                        if action == FsmAction::NeedResync {
                            stats.resyncs += 1;
                            buffered_before_snap = 0;
                            need_snapshot = true;
                        } else {
                            need_snapshot = false;
                        }
                    }
                    Err(e) => {
                        warn!("binance snapshot fetch failed: {e}");
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                }
            }

            let msg = tokio::select! {
                res = tokio::time::timeout(Duration::from_secs(5), depth_read.next()) => {
                    match res {
                        Ok(Some(Ok(m))) => (false, m),
                        Ok(Some(Err(e))) => {
                            warn!("binance depth ws read error: {e}");
                            stats.resyncs += 1;
                            break;
                        }
                        Ok(None) => {
                            debug!("binance depth ws closed");
                            stats.resyncs += 1;
                            break;
                        }
                        Err(_) => continue,
                    }
                }
                res = async {
                    match trades_read.as_mut() {
                        Some(r) => r.next().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match res {
                        Some(Ok(m)) => (true, m),
                        Some(Err(e)) => {
                            warn!("binance trades ws read error: {e}");
                            trades_read = None;
                            trades_write = None;
                            continue;
                        }
                        None => {
                            debug!("binance trades ws closed");
                            trades_read = None;
                            trades_write = None;
                            continue;
                        }
                    }
                }
            };
            let (from_trades, msg) = msg;

            let text = match msg {
                Message::Text(t) => t,
                Message::Ping(payload) => {
                    if from_trades {
                        if let Some(tw) = trades_write.as_mut()
                            && let Err(e) = tw.send(Message::Pong(payload)).await
                        {
                            warn!("binance trades pong send error: {e}");
                            trades_read = None;
                            trades_write = None;
                        }
                    } else if let Err(e) = depth_write.send(Message::Pong(payload)).await {
                        warn!("binance depth pong send error: {e}");
                        stats.resyncs += 1;
                        break;
                    }
                    continue;
                }
                _ => continue,
            };
            stats.ws_frames += 1;
            let ts_recv = now_ns();
            let parsed = match adapter.parse_ws_frame(&text, ts_recv) {
                Ok(p) => p,
                Err(e) => {
                    stats.parse_errors += 1;
                    warn!("binance parse error: {e}");
                    continue;
                }
            };

            out.clear();
            for item in parsed {
                match item {
                    ParsedWsMessage::DepthDelta(delta) => {
                        if need_snapshot {
                            buffered_before_snap += 1;
                        }
                        if fsm.on_delta(delta, &mut out) == FsmAction::NeedResync {
                            stats.resyncs += 1;
                            need_snapshot = true;
                            buffered_before_snap = 0;
                        }
                    }
                    ParsedWsMessage::Trade(trade) => {
                        fsm.on_trade(&trade, &mut out);
                    }
                    ParsedWsMessage::DepthSnapshot(snap) => {
                        if fsm.on_snapshot(snap, &mut out) == FsmAction::NeedResync {
                            stats.resyncs += 1;
                            need_snapshot = true;
                            buffered_before_snap = 0;
                        } else {
                            need_snapshot = false;
                        }
                    }
                    ParsedWsMessage::Ignored => {}
                }
            }
            if !out.is_empty() {
                push_events(&out, tx, recorder, &mut stats, &stop).await;
            }
        }
    }

    Ok(stats)
}

async fn fetch_snapshot(
    client: &reqwest::Client,
    url: &str,
    adapter: &BinanceUsdmAdapter,
) -> Result<crate::traits::RawDepthSnapshot, FeedError> {
    let body = client
        .get(url)
        .send()
        .await
        .map_err(|e| FeedError::Http(e.to_string()))?
        .error_for_status()
        .map_err(|e| FeedError::Http(e.to_string()))?
        .text()
        .await
        .map_err(|e| FeedError::Http(e.to_string()))?;
    adapter.parse_rest_snapshot(&body, now_ns())
}

/// Runs the live Hyperliquid WebSocket (`l2Book` + `trades`) feed loop.
pub async fn run_hyperliquid_feed(
    adapter: &HyperliquidAdapter,
    tx: &mut EventProducer,
    recorder: &mut impl EventRecorder,
    stop: Arc<AtomicBool>,
) -> Result<FeedIoStats, FeedError> {
    let ws_url = adapter.ws_url();
    let subs = adapter.subscribe_messages();
    let symbol_id = adapter.spec().symbol_id;
    let venue = adapter.venue();

    let mut stats = FeedIoStats::default();
    let mut out = Vec::with_capacity(256);

    while !stop.load(Ordering::Relaxed) {
        let (ws_stream, _) = match connect_async(&ws_url).await {
            Ok(pair) => pair,
            Err(e) => {
                warn!("hyperliquid ws connect error: {e}");
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
        };
        let (mut write, mut read) = ws_stream.split();
        let mut sub_ok = true;
        for sub in &subs {
            if let Err(e) = write.send(Message::Text(sub.clone().into())).await {
                warn!("hyperliquid subscribe error: {e}");
                sub_ok = false;
                break;
            }
        }
        if !sub_ok {
            stats.resyncs += 1;
            tokio::time::sleep(Duration::from_millis(500)).await;
            continue;
        }

        while !stop.load(Ordering::Relaxed) {
            let next_msg = tokio::time::timeout(Duration::from_secs(5), read.next()).await;
            let msg = match next_msg {
                Ok(Some(Ok(m))) => m,
                Ok(Some(Err(e))) => {
                    warn!("hyperliquid ws read error: {e}");
                    stats.resyncs += 1;
                    break;
                }
                Ok(None) => {
                    stats.resyncs += 1;
                    break;
                }
                Err(_) => continue,
            };

            let text = match msg {
                Message::Text(t) => t,
                Message::Ping(payload) => {
                    if let Err(e) = write.send(Message::Pong(payload)).await {
                        warn!("hyperliquid pong send error: {e}");
                        stats.resyncs += 1;
                        break;
                    }
                    continue;
                }
                _ => continue,
            };
            stats.ws_frames += 1;
            let parsed = match adapter.parse_ws_frame(&text, now_ns()) {
                Ok(p) => p,
                Err(e) => {
                    stats.parse_errors += 1;
                    warn!("hyperliquid parse error: {e}");
                    continue;
                }
            };

            out.clear();
            for item in parsed {
                match item {
                    ParsedWsMessage::DepthSnapshot(snap) => {
                        emit_snapshot_events(&snap, symbol_id, venue, &mut out);
                    }
                    ParsedWsMessage::Trade(trade) => {
                        out.push(trade_to_event(&trade, symbol_id, venue));
                    }
                    ParsedWsMessage::DepthDelta(_) | ParsedWsMessage::Ignored => {}
                }
            }
            if !out.is_empty() {
                push_events(&out, tx, recorder, &mut stats, &stop).await;
            }
        }
    }

    Ok(stats)
}

/// Runs the live Alpaca Market Data v2 WebSocket (`trades` + L1 `quotes`) feed loop.
/// Credentials are passed at runtime from env vars and never logged.
pub async fn run_alpaca_feed(
    adapter: &AlpacaAdapter,
    api_key: &str,
    api_secret: &str,
    tx: &mut EventProducer,
    recorder: &mut impl EventRecorder,
    stop: Arc<AtomicBool>,
) -> Result<FeedIoStats, FeedError> {
    let ws_url = adapter.ws_url();
    let sub_msg = adapter.subscribe_message();
    let symbol_id = adapter.spec().symbol_id;

    let mut stats = FeedIoStats::default();
    let mut emitter = AlpacaBookEmitter::new(symbol_id);
    let mut out = Vec::with_capacity(64);
    let mut backoff_ms = 500u64;

    while !stop.load(Ordering::Relaxed) {
        let (ws_stream, _) = match connect_async(ws_url).await {
            Ok(pair) => pair,
            Err(e) => {
                warn!("alpaca ws connect error: {e}");
                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                backoff_ms = (backoff_ms * 2).min(10_000);
                continue;
            }
        };
        let (mut write, mut read) = ws_stream.split();
        out.clear();
        emitter.reset(now_ns(), &mut out);
        push_events(&out, tx, recorder, &mut stats, &stop).await;

        let mut authed = false;
        let mut auth_sent = false;
        let mut subscribed = false;

        'ws_loop: while !stop.load(Ordering::Relaxed) {
            let next_msg = tokio::time::timeout(Duration::from_secs(5), read.next()).await;
            let msg = match next_msg {
                Ok(Some(Ok(m))) => m,
                Ok(Some(Err(e))) => {
                    warn!("alpaca ws read error: {e}");
                    stats.resyncs += 1;
                    break 'ws_loop;
                }
                Ok(None) => {
                    stats.resyncs += 1;
                    break 'ws_loop;
                }
                Err(_) => continue,
            };

            let text = match msg {
                Message::Text(t) => t,
                Message::Ping(payload) => {
                    if let Err(e) = write.send(Message::Pong(payload)).await {
                        warn!("alpaca pong send error: {e}");
                        stats.resyncs += 1;
                        break 'ws_loop;
                    }
                    continue;
                }
                Message::Close(_) => {
                    warn!("alpaca ws closed by remote");
                    stats.resyncs += 1;
                    break 'ws_loop;
                }
                _ => continue,
            };
            stats.ws_frames += 1;
            let parsed = match adapter.parse_ws_frame(&text, now_ns()) {
                Ok(p) => p,
                Err(e) => {
                    stats.parse_errors += 1;
                    warn!("alpaca parse error: {e}");
                    continue;
                }
            };

            out.clear();
            for item in parsed {
                match item {
                    AlpacaWsMessage::Connected => {
                        if !auth_sent {
                            let auth = adapter.auth_message(api_key, api_secret);
                            if let Err(e) = write.send(Message::Text(auth.into())).await {
                                warn!("alpaca auth send error: {e}");
                                stats.resyncs += 1;
                                break 'ws_loop;
                            }
                            auth_sent = true;
                        }
                    }
                    AlpacaWsMessage::Authenticated => {
                        authed = true;
                        backoff_ms = 500;
                        if !subscribed {
                            if let Err(e) = write.send(Message::Text(sub_msg.clone().into())).await {
                                warn!("alpaca subscribe send error: {e}");
                                stats.resyncs += 1;
                                break 'ws_loop;
                            }
                            subscribed = true;
                        }
                    }
                    AlpacaWsMessage::Subscribed => {
                        debug!("alpaca subscription confirmed");
                    }
                    AlpacaWsMessage::Error { code, msg } => {
                        if !authed {
                            return Err(FeedError::Protocol(format!(
                                "alpaca auth error {code}: {msg}"
                            )));
                        }
                        warn!(code, "alpaca stream error: {msg}");
                    }
                    AlpacaWsMessage::Quote(q) => {
                        emitter.on_quote(&q, &mut out);
                    }
                    AlpacaWsMessage::Trade(t) => {
                        emitter.on_trade(&t, &mut out);
                    }
                    AlpacaWsMessage::Ignored => {}
                }
            }
            if !out.is_empty() {
                push_events(&out, tx, recorder, &mut stats, &stop).await;
            }
        }
        if !stop.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            backoff_ms = (backoff_ms * 2).min(10_000);
        }
    }

    Ok(stats)
}
