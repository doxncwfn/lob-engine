use lob_book::{L3Book, OrderId};
use lob_core::{Price, Qty, Side, SymbolId};
use lob_feed::{apply_itch_event, apply_live_l3_event, parse_coinbase_full, parse_itch_message};
use lob_oms::{
    ClOrdId, ExchangeFill, ExchangeOpenOrder, ExchangeSnapshot, ExecutionReconciler, KillSwitch,
    Oms, OrderRequest, ReconcileReport, RiskConfig,
};


pub const L3_BID_PRICES: [i64; 3] = [99_999, 99_998, 99_997];
pub const L3_ASK_PRICES: [i64; 3] = [100_003, 100_002, 100_001];

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum L3Mode {
    Sandbox,
    LiveCoinbase,
}

/// Interactive `L3Book` + ITCH 5.0 wire lab + live Coinbase `full` L3 stream state (zero `f64`).
pub struct L3LabState {
    pub mode: L3Mode,
    pub book: L3Book,
    pub live_book: L3Book,
    pub live_frames: u64,
    pub live_applied: u64,
    pub live_last_err: Option<String>,
    pub selected_id: Option<OrderId>,
    pub next_id: u64,
    pub last_itch_hex: String,
    pub last_itch_decoded: String,
    pub last_status: String,
}

impl Default for L3LabState {
    fn default() -> Self {
        Self::new()
    }
}

impl L3LabState {
    pub fn new() -> Self {
        let mut s = Self {
            mode: L3Mode::Sandbox,
            book: L3Book::with_capacity_and_window(256, 4096),
            live_book: L3Book::with_capacity_and_window(16_384, 32_768),
            live_frames: 0,
            live_applied: 0,
            live_last_err: None,
            selected_id: None,
            next_id: 1,
            last_itch_hex: "-".to_owned(),
            last_itch_decoded: "-".to_owned(),
            last_status: "seeded".to_owned(),
        };
        s.seed();
        s
    }

    pub fn switch_mode(&mut self, mode: L3Mode) {
        self.mode = mode;
        if mode == L3Mode::LiveCoinbase {
            self.live_book.clear();
            self.live_frames = 0;
            self.live_applied = 0;
            self.live_last_err = None;
            self.last_status = "connecting CB BTC-USD...".to_owned();
        } else {
            self.last_status = "sandbox".to_owned();
        }
    }

    pub fn on_coinbase_ws_text(&mut self, raw: &str) {
        self.live_frames = self.live_frames.saturating_add(1);
        match parse_coinbase_full(raw, 2, 8) {
            Ok(Some(ev)) => {
                if apply_live_l3_event(&mut self.live_book, ev) {
                    self.live_applied = self.live_applied.saturating_add(1);
                }
            }
            Ok(None) => {}
            Err(e) => {
                self.live_last_err = Some(e.to_string());
            }
        }
    }

    pub fn reset(&mut self) {
        self.book.clear();
        self.next_id = 1;
        self.selected_id = None;
        self.last_itch_hex = "-".to_owned();
        self.last_itch_decoded = "-".to_owned();
        self.seed();
        self.last_status = "reset".to_owned();
    }

    fn seed(&mut self) {
        for &px in &[99_999, 99_998, 99_997] {
            for q in [15i64, 25, 40] {
                let id = OrderId(self.next_id);
                self.next_id += 1;
                let _ = self.book.add_order(id, Side::Bid, Price(px), Qty(q));
            }
        }
        for &px in &[100_001, 100_002, 100_003] {
            for q in [20i64, 30, 50] {
                let id = OrderId(self.next_id);
                self.next_id += 1;
                let _ = self.book.add_order(id, Side::Ask, Price(px), Qty(q));
            }
        }
        self.selected_id = Some(OrderId(2));
    }

    pub fn add_order(&mut self, side: Side) {
        let px = match side {
            Side::Bid => Price(99_999),
            Side::Ask => Price(100_001),
        };
        let id = OrderId(self.next_id);
        self.next_id += 1;
        match self.book.add_order(id, side, px, Qty(20)) {
            Ok(()) => {
                self.selected_id = Some(id);
                self.last_status = format!("ADD #{} {:?} 20@{}", id.0, side, px.0);
            }
            Err(e) => self.last_status = format!("ERR {e}"),
        }
    }

    pub fn cancel_selected(&mut self) {
        let Some(id) = self.selected_id else {
            self.last_status = "no selection".to_owned();
            return;
        };
        match self.book.cancel_order(id) {
            Ok(o) => {
                self.selected_id = None;
                self.last_status = format!("CXL #{} {}@{}", o.order_id.0, o.qty.0, o.price.0);
            }
            Err(e) => self.last_status = format!("ERR {e}"),
        }
    }

    pub fn reduce_selected(&mut self) {
        let Some(id) = self.selected_id else {
            self.last_status = "no selection".to_owned();
            return;
        };
        let Some(cur) = self.book.get_order(id) else {
            self.last_status = "unknown id".to_owned();
            return;
        };
        let new_q = Qty((cur.qty.0 - 5).max(1));
        match self.book.modify_order(id, cur.price, new_q) {
            Ok(()) => self.last_status = format!("RED #{} -> {} (FIFO kept)", id.0, new_q.0),
            Err(e) => self.last_status = format!("ERR {e}"),
        }
    }

    pub fn increase_selected(&mut self) {
        let Some(id) = self.selected_id else {
            self.last_status = "no selection".to_owned();
            return;
        };
        let Some(cur) = self.book.get_order(id) else {
            self.last_status = "unknown id".to_owned();
            return;
        };
        let new_q = Qty(cur.qty.0 + 10);
        match self.book.modify_order(id, cur.price, new_q) {
            Ok(()) => self.last_status = format!("INC #{} -> {} (tail)", id.0, new_q.0),
            Err(e) => self.last_status = format!("ERR {e}"),
        }
    }

    pub fn reprice_selected(&mut self) {
        let Some(id) = self.selected_id else {
            self.last_status = "no selection".to_owned();
            return;
        };
        let Some(cur) = self.book.get_order(id) else {
            self.last_status = "unknown id".to_owned();
            return;
        };
        let new_px = match cur.side {
            Side::Bid => {
                if cur.price.0 < 99_999 {
                    Price(cur.price.0 + 1)
                } else {
                    Price(99_998)
                }
            }
            Side::Ask => {
                if cur.price.0 > 100_001 {
                    Price(cur.price.0 - 1)
                } else {
                    Price(100_002)
                }
            }
        };
        match self.book.modify_order(id, new_px, cur.qty) {
            Ok(()) => self.last_status = format!("REPR #{} -> {}", id.0, new_px.0),
            Err(e) => self.last_status = format!("ERR {e}"),
        }
    }

    pub fn exec_head_best_bid(&mut self) {
        let Some(bb) = self.book.best_bid() else {
            self.last_status = "no bids".to_owned();
            return;
        };
        let mut head = [(OrderId(0), Qty::ZERO); 1];
        if self.book.level_orders(Side::Bid, bb.price, &mut head) == 0 {
            return;
        }
        let eq = Qty(head[0].1.0.min(10));
        match self.book.execute_head(Side::Bid, bb.price, eq) {
            Ok(r) => {
                if r.fully_filled && self.selected_id == Some(r.order_id) {
                    self.selected_id = None;
                }
                self.last_status = format!(
                    "EXEC #{} -{} rem={}",
                    r.order_id.0, r.executed_qty.0, r.remaining_qty.0
                );
            }
            Err(e) => self.last_status = format!("ERR {e}"),
        }
    }

    /// Encodes a real big-endian ITCH 5.0 message (`'A'`, `'E'`, `'X'`, `'U'`, `'D'`),
    /// decodes it with `parse_itch_message`, and applies it via `apply_itch_event`.
    pub fn itch_step(&mut self, msg_type: u8) {
        let target_id = self.selected_id.unwrap_or(OrderId(1));
        let mut raw = Vec::new();
        match msg_type {
            b'A' => {
                let id = self.next_id;
                self.next_id += 1;
                let mut b = [0u8; 36];
                b[0] = b'A';
                b[1..3].copy_from_slice(&1u16.to_be_bytes());
                b[11..19].copy_from_slice(&id.to_be_bytes());
                b[19] = b'B';
                b[20..24].copy_from_slice(&25u32.to_be_bytes());
                b[24..32].copy_from_slice(b"BTCUSDT ");
                b[32..36].copy_from_slice(&99_999u32.to_be_bytes());
                raw.extend_from_slice(&b);
                self.selected_id = Some(OrderId(id));
            }
            b'E' => {
                let mut b = [0u8; 31];
                b[0] = b'E';
                b[1..3].copy_from_slice(&1u16.to_be_bytes());
                b[11..19].copy_from_slice(&target_id.0.to_be_bytes());
                let eq = self
                    .book
                    .get_order(target_id)
                    .map(|o| o.qty.0.min(10) as u32)
                    .unwrap_or(10);
                b[19..23].copy_from_slice(&eq.to_be_bytes());
                b[23..31].copy_from_slice(&777u64.to_be_bytes());
                raw.extend_from_slice(&b);
            }
            b'X' => {
                let mut b = [0u8; 23];
                b[0] = b'X';
                b[1..3].copy_from_slice(&1u16.to_be_bytes());
                b[11..19].copy_from_slice(&target_id.0.to_be_bytes());
                b[19..23].copy_from_slice(&5u32.to_be_bytes());
                raw.extend_from_slice(&b);
            }
            b'U' => {
                let new_id = self.next_id;
                self.next_id += 1;
                let mut b = [0u8; 35];
                b[0] = b'U';
                b[1..3].copy_from_slice(&1u16.to_be_bytes());
                b[11..19].copy_from_slice(&target_id.0.to_be_bytes());
                b[19..27].copy_from_slice(&new_id.to_be_bytes());
                b[27..31].copy_from_slice(&35u32.to_be_bytes());
                b[31..35].copy_from_slice(&99_998u32.to_be_bytes());
                raw.extend_from_slice(&b);
                self.selected_id = Some(OrderId(new_id));
            }
            _ => {
                let mut b = [0u8; 19];
                b[0] = b'D';
                b[1..3].copy_from_slice(&1u16.to_be_bytes());
                b[11..19].copy_from_slice(&target_id.0.to_be_bytes());
                raw.extend_from_slice(&b);
            }
        }

        let mut hex = String::with_capacity(raw.len() * 3);
        for (i, byte) in raw.iter().enumerate() {
            if i > 0 {
                hex.push(' ');
            }
            hex.push_str(&format!("{byte:02x}"));
        }
        self.last_itch_hex = hex;

        match parse_itch_message(&raw) {
            Ok((ev, n)) => {
                self.last_itch_decoded = format!("{n}B -> {ev:?}");
                match apply_itch_event(&mut self.book, ev) {
                    Ok(()) => self.last_status = format!("ITCH '{}' OK ({n}B)", msg_type as char),
                    Err(e) => self.last_status = format!("ITCH apply ERR: {e}"),
                }
            }
            Err(e) => {
                self.last_itch_decoded = format!("ERR {e}");
                self.last_status = format!("ITCH parse ERR: {e}");
            }
        }
    }

    pub fn level_orders_vec(&self, side: Side, price: i64) -> Vec<(OrderId, Qty)> {
        let mut buf = [(OrderId(0), Qty::ZERO); 12];
        let n = self.book.level_orders(side, Price(price), &mut buf);
        buf[..n].to_vec()
    }
}

/// Interactive `ExecutionReconciler` FSM lab state (pure integer, zero `f64`).
pub struct ReconcileLabState {
    pub oms: Oms,
    pub reconciler: ExecutionReconciler,
    pub kill_switch: KillSwitch,
    pub venue_open: Vec<ExchangeOpenOrder>,
    pub venue_fills: Vec<ExchangeFill>,
    pub venue_net_pos: i64,
    pub next_exec_id: u64,
    pub last_report: Option<ReconcileReport>,
    pub last_status: String,
}

impl Default for ReconcileLabState {
    fn default() -> Self {
        Self::new()
    }
}

impl ReconcileLabState {
    pub fn new() -> Self {
        let mut s = Self {
            oms: Oms::new(64, RiskConfig::default()),
            reconciler: ExecutionReconciler::new(),
            kill_switch: KillSwitch::new(),
            venue_open: Vec::new(),
            venue_fills: Vec::new(),
            venue_net_pos: 0,
            next_exec_id: 100,
            last_report: None,
            last_status: "synced".to_owned(),
        };
        s.seed();
        s
    }

    pub fn reset(&mut self) {
        self.oms = Oms::new(64, RiskConfig::default());
        self.reconciler = ExecutionReconciler::new();
        self.kill_switch.reset();
        self.venue_open.clear();
        self.venue_fills.clear();
        self.venue_net_pos = 0;
        self.next_exec_id = 100;
        self.last_report = None;
        self.seed();
        self.last_status = "reset".to_owned();
    }

    fn seed(&mut self) {
        let seeds = [
            (1u64, Side::Bid, 10_000i64, 50i64, false),
            (2u64, Side::Ask, 10_050i64, 20i64, true),
            (3u64, Side::Bid, 9_990i64, 30i64, true),
        ];
        for (id, side, px, qty, ack) in seeds {
            let cid = ClOrdId(id);
            let _ = self.oms.submit_order(
                OrderRequest {
                    cl_ord_id: cid,
                    symbol_id: SymbolId(1),
                    side,
                    price: Price(px),
                    qty: Qty(qty),
                },
                Some(20_000),
                &self.kill_switch,
                id * 1_000,
            );
            if ack {
                let _ = self.oms.on_ack(cid);
            }
            self.venue_open.push(ExchangeOpenOrder {
                cl_ord_id: cid,
                side,
                price: Price(px),
                qty: Qty(qty),
                filled_qty: Qty::ZERO,
            });
        }
    }

    pub fn disconnect(&mut self) {
        self.reconciler.on_disconnect();
        self.last_status = "disconnected".to_owned();
    }

    pub fn inject_missed_fill(&mut self) {
        self.reconciler.on_disconnect();
        if let Some(eo) = self.venue_open.first_mut() {
            let rem = eo.qty.0 - eo.filled_qty.0;
            let fq = rem.min(15);
            if fq > 0 {
                let eid = self.next_exec_id;
                self.next_exec_id += 1;
                eo.filled_qty = Qty(eo.filled_qty.0 + fq);
                let signed = if eo.side == Side::Bid { fq } else { -fq };
                self.venue_net_pos += signed;
                self.venue_fills.push(ExchangeFill {
                    exec_id: eid,
                    cl_ord_id: eo.cl_ord_id,
                    price: eo.price,
                    qty: Qty(fq),
                    ts_ns: eid * 1_000,
                    is_maker: true,
                });
                let cid = eo.cl_ord_id;
                if eo.filled_qty == eo.qty {
                    self.venue_open.remove(0);
                }
                self.last_status = format!("missed fill #{}: {fq} (exec={eid})", cid.0);
                return;
            }
        }
        self.last_status = "no open venue order".to_owned();
    }

    pub fn inject_zombie(&mut self) {
        self.reconciler.on_disconnect();
        if let Some(removed) = self.venue_open.pop() {
            self.last_status = format!("zombie #{} dropped on venue", removed.cl_ord_id.0);
        } else {
            self.last_status = "no venue order to drop".to_owned();
        }
    }

    pub fn inject_drift(&mut self) {
        self.reconciler.on_disconnect();
        self.venue_net_pos += 77;
        self.last_status = format!("injected +77 drift (venue_pos={})", self.venue_net_pos);
    }

    pub fn reconcile_once(&mut self) {
        let snap = ExchangeSnapshot {
            open_orders: &self.venue_open,
            recent_fills: &self.venue_fills,
            exchange_net_position: Some(self.venue_net_pos),
        };
        let rep = self
            .reconciler
            .reconcile(&mut self.oms, &self.kill_switch, &snap);
        self.last_report = Some(rep);
        self.last_status = format!(
            "{:?} fills={} zmb={} drift={}",
            self.reconciler.state(),
            rep.applied_fills,
            rep.canceled_zombies,
            rep.position_drift
        );
    }
}
