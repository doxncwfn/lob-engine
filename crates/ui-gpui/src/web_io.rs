#[cfg(target_family = "wasm")]
use std::cell::RefCell;
#[cfg(target_family = "wasm")]
use std::collections::VecDeque;
#[cfg(target_family = "wasm")]
use std::rc::Rc;
#[cfg(target_family = "wasm")]
use wasm_bindgen::JsCast;
#[cfg(target_family = "wasm")]
use wasm_bindgen::prelude::*;

#[cfg(target_family = "wasm")]
pub enum BrowserMsg {
    BinanceWs(String),
    BinanceSnapshot(String),
    HyperliquidWs(String),
    CoinbaseWs(String),
    CoinbaseError(String),
    DeribitOptions(String),
    NetError(String),
    FileLoaded { name: String, bytes: Vec<u8> },
}

#[cfg(target_family = "wasm")]
pub type SharedInbox = Rc<RefCell<VecDeque<BrowserMsg>>>;

#[cfg(target_family = "wasm")]
pub fn browser_now_unix_s() -> u64 {
    (js_sys::Date::now().max(0.0) / 1000.0) as u64
}

#[cfg(target_family = "wasm")]
pub fn browser_now_ns() -> u64 {
    let ms = web_sys::window()
        .and_then(|w| w.performance())
        .map(|p| p.now())
        .unwrap_or(0.0);
    (ms.max(0.0) * 1_000_000.0) as u64
}

#[cfg(target_family = "wasm")]
#[derive(Default)]
struct WsSlot {
    ws: Option<web_sys::WebSocket>,
    _on_message: Option<Closure<dyn FnMut(web_sys::MessageEvent)>>,
    _on_open: Option<Closure<dyn FnMut()>>,
    _on_error: Option<Closure<dyn FnMut(web_sys::Event)>>,
}

#[cfg(target_family = "wasm")]
impl WsSlot {
    fn close(&mut self) {
        if let Some(ws) = self.ws.take() {
            ws.set_onmessage(None);
            ws.set_onopen(None);
            ws.set_onerror(None);
            let _ = ws.close();
        }
        self._on_message = None;
        self._on_open = None;
        self._on_error = None;
    }
}

#[cfg(target_family = "wasm")]
#[derive(Default)]
pub struct FeedHandle {
    primary: WsSlot,
    secondary: WsSlot,
    l3_ws: WsSlot,
}

#[cfg(target_family = "wasm")]
impl FeedHandle {
    pub fn disconnect(&mut self) {
        self.primary.close();
        self.secondary.close();
    }

    pub fn disconnect_coinbase(&mut self) {
        self.l3_ws.close();
    }

    pub fn connect_coinbase(&mut self, ws_url: &str, sub_msg: String, inbox: SharedInbox) {
        self.disconnect_coinbase();
        let ws = match web_sys::WebSocket::new(ws_url) {
            Ok(w) => w,
            Err(e) => {
                inbox.borrow_mut().push_back(BrowserMsg::CoinbaseError(format!(
                    "Coinbase L3 WS init failed: {e:?}"
                )));
                return;
            }
        };

        let msg_inbox = Rc::clone(&inbox);
        let on_message = Closure::<dyn FnMut(_)>::new(move |ev: web_sys::MessageEvent| {
            if let Some(txt) = ev.data().as_string() {
                msg_inbox.borrow_mut().push_back(BrowserMsg::CoinbaseWs(txt));
            }
        });
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        let ws_clone = ws.clone();
        let on_open = Closure::<dyn FnMut()>::new(move || {
            let _ = ws_clone.send_with_str(&sub_msg);
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));

        let err_inbox = Rc::clone(&inbox);
        let on_error = Closure::<dyn FnMut(_)>::new(move |_ev: web_sys::Event| {
            err_inbox
                .borrow_mut()
                .push_back(BrowserMsg::CoinbaseError("Coinbase L3 WS error".to_owned()));
        });
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));

        self.l3_ws = WsSlot {
            ws: Some(ws),
            _on_message: Some(on_message),
            _on_open: Some(on_open),
            _on_error: Some(on_error),
        };
    }

    pub fn connect_binance(
        &mut self,
        depth_ws_url: &str,
        trades_ws_url: &str,
        snapshot_url: String,
        inbox: SharedInbox,
    ) {
        self.disconnect();

        // 1. `/public/stream` -> @depth@100ms
        let ws = match web_sys::WebSocket::new(depth_ws_url) {
            Ok(w) => w,
            Err(e) => {
                inbox.borrow_mut().push_back(BrowserMsg::NetError(format!(
                    "Binance depth WS init failed: {e:?}"
                )));
                return;
            }
        };

        let msg_inbox = Rc::clone(&inbox);
        let on_message = Closure::<dyn FnMut(_)>::new(move |ev: web_sys::MessageEvent| {
            if let Some(txt) = ev.data().as_string() {
                msg_inbox.borrow_mut().push_back(BrowserMsg::BinanceWs(txt));
            }
        });
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        let snap_inbox = Rc::clone(&inbox);
        let on_open = Closure::<dyn FnMut()>::new(move || {
            fetch_binance_snapshot(snapshot_url.clone(), Rc::clone(&snap_inbox));
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));

        let err_inbox = Rc::clone(&inbox);
        let on_error = Closure::<dyn FnMut(_)>::new(move |_ev: web_sys::Event| {
            err_inbox.borrow_mut().push_back(BrowserMsg::NetError(
                "Binance depth WS error (try Demo Stream or Hyperliquid if blocked)".to_owned(),
            ));
        });
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));

        self.primary = WsSlot {
            ws: Some(ws),
            _on_message: Some(on_message),
            _on_open: Some(on_open),
            _on_error: Some(on_error),
        };

        // 2. `/market/stream` -> @aggTrade (Binance silently drops @aggTrade on `/public` or unrouted paths)
        match web_sys::WebSocket::new(trades_ws_url) {
            Ok(tws) => {
                let t_inbox = Rc::clone(&inbox);
                let t_on_message = Closure::<dyn FnMut(_)>::new(move |ev: web_sys::MessageEvent| {
                    if let Some(txt) = ev.data().as_string() {
                        t_inbox.borrow_mut().push_back(BrowserMsg::BinanceWs(txt));
                    }
                });
                tws.set_onmessage(Some(t_on_message.as_ref().unchecked_ref()));

                let t_err_inbox = Rc::clone(&inbox);
                let t_on_error = Closure::<dyn FnMut(_)>::new(move |_ev: web_sys::Event| {
                    t_err_inbox
                        .borrow_mut()
                        .push_back(BrowserMsg::NetError("Binance aggTrade WS error".to_owned()));
                });
                tws.set_onerror(Some(t_on_error.as_ref().unchecked_ref()));

                self.secondary = WsSlot {
                    ws: Some(tws),
                    _on_message: Some(t_on_message),
                    _on_open: None,
                    _on_error: Some(t_on_error),
                };
            }
            Err(e) => {
                inbox.borrow_mut().push_back(BrowserMsg::NetError(format!(
                    "Binance aggTrade WS init failed: {e:?}"
                )));
            }
        }
    }

    pub fn connect_hyperliquid(&mut self, ws_url: &str, subs: Vec<String>, inbox: SharedInbox) {
        self.disconnect();
        let ws = match web_sys::WebSocket::new(ws_url) {
            Ok(w) => w,
            Err(e) => {
                inbox.borrow_mut().push_back(BrowserMsg::NetError(format!(
                    "Hyperliquid WS init failed: {e:?}"
                )));
                return;
            }
        };

        let msg_inbox = Rc::clone(&inbox);
        let on_message = Closure::<dyn FnMut(_)>::new(move |ev: web_sys::MessageEvent| {
            if let Some(txt) = ev.data().as_string() {
                msg_inbox
                    .borrow_mut()
                    .push_back(BrowserMsg::HyperliquidWs(txt));
            }
        });
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        let ws_clone = ws.clone();
        let on_open = Closure::<dyn FnMut()>::new(move || {
            for s in &subs {
                let _ = ws_clone.send_with_str(s);
            }
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));

        let err_inbox = Rc::clone(&inbox);
        let on_error = Closure::<dyn FnMut(_)>::new(move |_ev: web_sys::Event| {
            err_inbox
                .borrow_mut()
                .push_back(BrowserMsg::NetError("Hyperliquid WS error".to_owned()));
        });
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));

        self.primary = WsSlot {
            ws: Some(ws),
            _on_message: Some(on_message),
            _on_open: Some(on_open),
            _on_error: Some(on_error),
        };
    }
}

#[cfg(target_family = "wasm")]
pub fn fetch_binance_snapshot(url: String, inbox: SharedInbox) {
    wasm_bindgen_futures::spawn_local(async move {
        let Some(window) = web_sys::window() else {
            return;
        };
        let opts = web_sys::RequestInit::new();
        opts.set_method("GET");
        opts.set_mode(web_sys::RequestMode::Cors);
        let req = match web_sys::Request::new_with_str_and_init(&url, &opts) {
            Ok(r) => r,
            Err(e) => {
                inbox
                    .borrow_mut()
                    .push_back(BrowserMsg::NetError(format!("snapshot req error: {e:?}")));
                return;
            }
        };
        let resp_val = match wasm_bindgen_futures::JsFuture::from(window.fetch_with_request(&req))
            .await
        {
            Ok(v) => v,
            Err(e) => {
                inbox.borrow_mut().push_back(BrowserMsg::NetError(format!(
                    "Binance REST fetch blocked/failed ({e:?}); use Hyperliquid or Demo Stream"
                )));
                return;
            }
        };
        let resp: web_sys::Response = resp_val.unchecked_into();
        if !resp.ok() {
            inbox.borrow_mut().push_back(BrowserMsg::NetError(format!(
                "Binance REST HTTP {} (geo-blocked? Try Hyperliquid or Demo Stream)",
                resp.status()
            )));
            return;
        }
        let text_promise = match resp.text() {
            Ok(p) => p,
            Err(e) => {
                inbox
                    .borrow_mut()
                    .push_back(BrowserMsg::NetError(format!("snapshot body error: {e:?}")));
                return;
            }
        };
        match wasm_bindgen_futures::JsFuture::from(text_promise).await {
            Ok(val) => {
                if let Some(txt) = val.as_string() {
                    inbox
                        .borrow_mut()
                        .push_back(BrowserMsg::BinanceSnapshot(txt));
                }
            }
            Err(e) => {
                inbox
                    .borrow_mut()
                    .push_back(BrowserMsg::NetError(format!("snapshot read error: {e:?}")));
            }
        }
    });
}

#[cfg(target_family = "wasm")]
pub fn fetch_deribit_options(url: String, inbox: SharedInbox) {
    wasm_bindgen_futures::spawn_local(async move {
        let Some(window) = web_sys::window() else {
            return;
        };
        let opts = web_sys::RequestInit::new();
        opts.set_method("GET");
        opts.set_mode(web_sys::RequestMode::Cors);
        let req = match web_sys::Request::new_with_str_and_init(&url, &opts) {
            Ok(r) => r,
            Err(e) => {
                inbox
                    .borrow_mut()
                    .push_back(BrowserMsg::NetError(format!("Deribit req error: {e:?}")));
                return;
            }
        };
        let resp_val = match wasm_bindgen_futures::JsFuture::from(window.fetch_with_request(&req))
            .await
        {
            Ok(v) => v,
            Err(e) => {
                inbox.borrow_mut().push_back(BrowserMsg::NetError(format!(
                    "Deribit fetch blocked/failed ({e:?})"
                )));
                return;
            }
        };
        let resp: web_sys::Response = resp_val.unchecked_into();
        if !resp.ok() {
            inbox.borrow_mut().push_back(BrowserMsg::NetError(format!(
                "Deribit HTTP {}",
                resp.status()
            )));
            return;
        }
        let text_promise = match resp.text() {
            Ok(p) => p,
            Err(e) => {
                inbox
                    .borrow_mut()
                    .push_back(BrowserMsg::NetError(format!("Deribit body error: {e:?}")));
                return;
            }
        };
        match wasm_bindgen_futures::JsFuture::from(text_promise).await {
            Ok(val) => {
                if let Some(txt) = val.as_string() {
                    inbox
                        .borrow_mut()
                        .push_back(BrowserMsg::DeribitOptions(txt));
                }
            }
            Err(e) => {
                inbox
                    .borrow_mut()
                    .push_back(BrowserMsg::NetError(format!("Deribit read error: {e:?}")));
            }
        }
    });
}

#[cfg(target_family = "wasm")]
fn read_file_into_inbox(file: web_sys::File, inbox: SharedInbox) {
    let name = file.name();
    let reader = match web_sys::FileReader::new() {
        Ok(r) => r,
        Err(_) => return,
    };
    let r_clone = reader.clone();
    let on_load = Closure::<dyn FnMut(web_sys::ProgressEvent)>::new(move |_| {
        if let Ok(result) = r_clone.result() {
            let bytes = js_sys::Uint8Array::new(&result).to_vec();
            inbox
                .borrow_mut()
                .push_back(BrowserMsg::FileLoaded {
                    name: name.clone(),
                    bytes,
                });
        }
    });
    reader.set_onload(Some(on_load.as_ref().unchecked_ref()));
    on_load.forget();
    let _ = reader.read_as_array_buffer(&file);
}

#[cfg(target_family = "wasm")]
pub fn install_file_drop_listener(inbox: SharedInbox) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let on_dragover = Closure::<dyn FnMut(web_sys::DragEvent)>::new(|ev: web_sys::DragEvent| {
        ev.prevent_default();
    });
    let _ = window.add_event_listener_with_callback(
        "dragover",
        on_dragover.as_ref().unchecked_ref(),
    );
    on_dragover.forget();

    let on_drop = Closure::<dyn FnMut(web_sys::DragEvent)>::new(move |ev: web_sys::DragEvent| {
        ev.prevent_default();
        if let Some(dt) = ev.data_transfer()
            && let Some(files) = dt.files()
            && let Some(file) = files.get(0)
        {
            read_file_into_inbox(file, Rc::clone(&inbox));
        }
    });
    let _ = window.add_event_listener_with_callback("drop", on_drop.as_ref().unchecked_ref());
    on_drop.forget();
}

#[cfg(target_family = "wasm")]
pub fn trigger_file_picker(inbox: SharedInbox) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Some(document) = window.document() else {
        return;
    };
    let Ok(el) = document.create_element("input") else {
        return;
    };
    let input: web_sys::HtmlInputElement = el.unchecked_into();
    input.set_type("file");
    input.set_accept(".lobe");

    let input_clone = input.clone();
    let on_change = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        if let Some(files) = input_clone.files()
            && let Some(file) = files.get(0)
        {
            read_file_into_inbox(file, Rc::clone(&inbox));
        }
    });
    input.set_onchange(Some(on_change.as_ref().unchecked_ref()));
    on_change.forget();
    input.click();
}
