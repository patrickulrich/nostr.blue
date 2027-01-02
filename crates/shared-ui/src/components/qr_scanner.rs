//! QR code scanner component for invoice/payment input.
//!
//! Platform matrix (R2 review — the docs previously claimed Android
//! WebView live scanning while the code was wasm-only):
//! - **web**: still-image via the hidden `<input type="file">` (the
//!   `capture="environment"` attribute opens the rear camera in mobile
//!   browsers) + live camera via `getUserMedia`, decoded in Rust.
//! - **Android (WebView)**: live camera via a JS capture loop injected
//!   with `document::eval` (getUserMedia works in the wry WebView — the
//!   manifest's CAMERA permission + wry's permission bridge grant it;
//!   frames cross the bridge as PNG data URLs and decode through the
//!   SAME pure-Rust `rqrr` pipeline, so no JS QR library is needed).
//!   Still-image via the JNI file picker (`platform::mobile::pick_file`).
//! - **Linux desktop**: no camera permission layer exists under
//!   wry/webkit2gtk (getUserMedia is denied), so the still-image path
//!   uses a native `rfd` file dialog.
//!
//! Decoding is done in pure Rust via `rqrr`, which takes an
//! `image::GrayImage` and finds+decodes QR codes in it. No JS QR
//! dependency — works on WASM and native.
#![cfg_attr(not(feature = "mostro"), allow(dead_code))]

use dioxus::prelude::*;

/// Props for the QR scanner button.
#[derive(Props, Clone, PartialEq)]
pub struct QrScannerProps {
    /// Label for the scan button.
    #[props(default = "Scan QR".to_string())]
    pub label: String,
    /// Callback fired when a QR code is successfully decoded.
    pub on_scan: EventHandler<String>,
    /// Optional callback fired when scanning fails (e.g., no QR in image).
    pub on_error: Option<EventHandler<String>>,
}

/// A compact QR scanner button. Renders a file input that accepts images
/// (with camera capture on mobile). When a QR code is found in the image,
/// calls `on_scan` with the decoded text.
///
/// Usage:
/// ```rust,ignore
/// QrScanner {
///     label: "Scan".to_string(),
///     on_scan: move |decoded| {
///         invoice_input.set(decoded);
///     },
/// }
/// ```
/// Monotonic DOM id counter for the hidden file input (R3 review: the
/// previous `now_millis() % 100_000` id collided whenever two scanners
/// mounted within the same millisecond bucket — the web file lookup then
/// clicked the wrong component's input).
static QR_INPUT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[component]
pub fn QrScanner(props: QrScannerProps) -> Element {
    let file_input_id = use_signal(|| {
        format!(
            "qr-input-{}",
            QR_INPUT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        )
    });
    let mut scanning = use_signal(|| false);

    rsx! {
        button {
            class: "px-3 py-2 border border-border rounded-lg text-sm hover:bg-accent transition flex items-center gap-1.5",
            disabled: *scanning.read(),
            onclick: move |_| {
                // Trigger the hidden file input (web builds: the DOM input
                // handles the rest, including rear-camera capture on
                // mobile browsers). Native builds never reach this leg —
                // the cfg blocks below own picking there.
                #[cfg(feature = "web")]
                {
                    let id = file_input_id.read().clone();
                    use wasm_bindgen::JsCast;
                    if let Some(window) = web_sys::window()
                        && let Some(doc) = window.document()
                            && let Some(el) = doc.get_element_by_id(&id)
                                && let Ok(input) = el.dyn_into::<web_sys::HtmlInputElement>() {
                                    input.click();
                                }
                }
                // Android: the rsx file input is dead on dioxus 0.7.9
                // native (`__file_dialog` returns no files on android) —
                // use the JNI picker (MainActivity.pickFile).
                #[cfg(feature = "mobile_platform")]
                {
                    let mut scanning = scanning;
                    let on_scan = props.on_scan;
                    let on_error = props.on_error;
                    scanning.set(true);
                    spawn(async move {
                        match crate::platform::mobile::pick_image().await {
                            Ok((bytes, _mime)) => match decode_qr_from_bytes(&bytes) {
                                Ok(decoded) => on_scan.call(decoded),
                                Err(err) => {
                                    log::warn!("QR scan failed: {err}");
                                    if let Some(handler) = on_error {
                                        handler.call(err);
                                    }
                                }
                            },
                            Err(err) => {
                                log::warn!("QR file pick failed: {err}");
                                if let Some(handler) = on_error {
                                    handler.call(err);
                                }
                            }
                        }
                        scanning.set(false);
                    });
                }
                // Desktop: native file dialog (same pattern as
                // media_uploader). A hidden DOM input can't be
                // user-clicked, and clicking it programmatically just to
                // route through dioxus's rfd-backed interception adds a
                // DOM round-trip for nothing.
                #[cfg(all(not(feature = "web"), not(feature = "mobile_platform")))]
                {
                    let mut scanning = scanning;
                    let on_scan = props.on_scan;
                    let on_error = props.on_error;
                    scanning.set(true);
                    spawn(async move {
                        let picked = crate::platform::download::pick_file_dialog(
                            "Select QR image",
                            Some(("images", &["png", "jpg", "jpeg", "webp", "gif", "bmp"])),
                        );
                        let result = match picked {
                            Some(path) => std::fs::read(&path)
                                .map_err(|e| format!("Failed to read file: {e}"))
                                .and_then(|bytes| decode_qr_from_bytes(&bytes)),
                            None => Err("No file selected".to_string()),
                        };
                        match result {
                            Ok(decoded) => on_scan.call(decoded),
                            Err(err) => {
                                log::warn!("QR scan failed: {err}");
                                if let Some(handler) = on_error {
                                    handler.call(err);
                                }
                            }
                        }
                        scanning.set(false);
                    });
                }
            },
            if *scanning.read() {
                "Decoding…"
            } else {
                span { class: "text-base leading-none", "📷" }
                "{props.label}"
            }
        }
        input {
            id: "{file_input_id}",
            class: "hidden",
            r#type: "file",
            accept: "image/*",
            capture: "environment",
            onchange: move |e| {
                let on_scan = props.on_scan;
                let on_error = props.on_error;
                let input_id = file_input_id.peek().clone();
                scanning.set(true);

                spawn(async move {
                    match decode_qr_from_file_event(&e, &input_id).await {
                        Ok(decoded) => {
                            on_scan.call(decoded);
                        }
                        Err(err) => {
                            log::warn!("QR scan failed: {err}");
                            if let Some(handler) = on_error {
                                handler.call(err);
                            }
                        }
                    }
                    scanning.set(false);
                });
            },
        }
    }
}

/// Decode a QR code from a Dioxus file input event.
///
/// On native targets, loads image bytes via `image` + `rqrr`. On Web WASM,
/// decodes via browser `BarcodeDetector` when supported and lazily spawns the
/// `public/qr-worker.js` (`crates/qr-wasm`) fallback on Firefox/Safari.
async fn decode_qr_from_file_event(
    e: &Event<FormData>,
    input_id: &str,
) -> Result<String, String> {
    let file_bytes = read_file_bytes_from_event(e, input_id).await?;
    #[cfg(not(target_arch = "wasm32"))]
    {
        decode_qr_from_bytes(&file_bytes)
    }
    #[cfg(target_arch = "wasm32")]
    {
        decode_qr_from_bytes_web(&file_bytes).await
    }
}

/// Decode a QR code from raw image bytes — native still-image AND Android
/// WebView live-frame decoder (`rqrr` + `image`).
#[cfg(not(target_arch = "wasm32"))]
fn decode_qr_from_bytes(file_bytes: &[u8]) -> Result<String, String> {
    // Load the image from bytes.
    let img = image::load_from_memory(file_bytes)
        .map_err(|e| format!("Failed to load image: {e}"))?;

    // Convert to grayscale for QR detection.
    let gray = img.to_luma8();

    // Find and decode QR codes using rqrr's PreparedImage API.
    let mut prepared = rqrr::PreparedImage::prepare(gray);
    let grids = prepared.detect_grids();

    if grids.is_empty() {
        return Err("No QR code found in the image".to_string());
    }

    // Decode grids in order, returning the first successful payload. This
    // tolerates a blurred/unreadable first grid when a later grid is clean,
    // and handles multi-QR images by yielding the first valid code.
    for grid in &grids {
        if let Ok((_meta, content)) = grid.decode()
            && !content.trim().is_empty() {
                return Ok(content);
            }
    }
    Err("Unable to decode any QR code in the image".to_string())
}

#[cfg(any(all(feature = "web", target_arch = "wasm32"), test))]
fn format_list_supports_qr_code<I, S>(formats: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    formats
        .into_iter()
        .any(|f| f.as_ref().eq_ignore_ascii_case("qr_code"))
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
async fn init_native_qr_detector() -> Option<(wasm_bindgen::JsValue, js_sys::Function)> {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window()?;
    let ctor_val = js_sys::Reflect::get(&window, &JsValue::from_str("BarcodeDetector")).ok()?;
    let ctor = ctor_val.dyn_into::<js_sys::Function>().ok()?;

    // Verify `"qr_code"` is actually reported by `BarcodeDetector.getSupportedFormats()`.
    // Browsers on Linux/some WebViews expose `window.BarcodeDetector` with an empty
    // supported format list or without `"qr_code"`.
    let get_supported = js_sys::Reflect::get(&ctor, &JsValue::from_str("getSupportedFormats"))
        .ok()?
        .dyn_into::<js_sys::Function>()
        .ok()?;
    let formats_promise = get_supported
        .call0(&ctor)
        .ok()?
        .dyn_into::<js_sys::Promise>()
        .ok()?;
    let formats_val = JsFuture::from(formats_promise).await.ok()?;
    let formats_arr = js_sys::Array::from(&formats_val);
    let supported: Vec<String> = (0..formats_arr.length())
        .filter_map(|i| formats_arr.get(i).as_string())
        .collect();
    if !format_list_supports_qr_code(supported) {
        log::info!(
            "Native BarcodeDetector does not report qr_code support; using qr-wasm worker fallback"
        );
        return None;
    }

    let opts = js_sys::Object::new();
    let formats = js_sys::Array::of1(&JsValue::from_str("qr_code"));
    let _ = js_sys::Reflect::set(&opts, &JsValue::from_str("formats"), &formats);
    let args = js_sys::Array::of1(&opts);
    let detector = js_sys::Reflect::construct(&ctor, &args).ok()?;
    let detect_fn = js_sys::Reflect::get(&detector, &JsValue::from_str("detect"))
        .ok()?
        .dyn_into::<js_sys::Function>()
        .ok()?;
    Some((detector, detect_fn))
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
async fn detect_qr_with_native_detector(
    detector: &wasm_bindgen::JsValue,
    detect_fn: &js_sys::Function,
    source: &wasm_bindgen::JsValue,
) -> Result<Option<String>, String> {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let promise = detect_fn
        .call1(detector, source)
        .map_err(|e| format!("BarcodeDetector.detect threw: {e:?}"))?
        .dyn_into::<js_sys::Promise>()
        .map_err(|_| "BarcodeDetector.detect did not return a Promise".to_string())?;
    let results_val = JsFuture::from(promise)
        .await
        .map_err(|e| format!("BarcodeDetector.detect rejected: {e:?}"))?;
    let arr = js_sys::Array::from(&results_val);
    for i in 0..arr.length() {
        let entry = arr.get(i);
        if let Ok(raw) = js_sys::Reflect::get(&entry, &JsValue::from_str("rawValue"))
            && let Some(s) = raw.as_string()
            && !s.trim().is_empty()
        {
            return Ok(Some(s));
        }
    }
    Ok(None)
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
async fn decode_canvas_via_qr_worker(
    ctx: &web_sys::CanvasRenderingContext2d,
    cw: u32,
    ch: u32,
) -> Option<String> {
    let image_data = ctx.get_image_data(0.0, 0.0, cw as f64, ch as f64).ok()?;
    let rgba = image_data.data();
    let mut luma = Vec::with_capacity((cw * ch) as usize);
    for px in rgba.0.as_chunks::<4>().0 {
        let y = (0.299 * f32::from(px[0])
            + 0.587 * f32::from(px[1])
            + 0.114 * f32::from(px[2])) as u8;
        luma.push(y);
    }
    decode_qr_luma_via_worker(cw, ch, &luma).await.ok().flatten()
}

#[cfg(target_arch = "wasm32")]
async fn decode_qr_luma_via_worker(
    width: u32,
    height: u32,
    luma: &[u8],
) -> Result<Option<String>, String> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use wasm_bindgen::{closure::Closure, JsCast, JsValue};

    type QrPendingSender = tokio::sync::oneshot::Sender<Result<Option<String>, String>>;
    type QrPendingMap = std::rc::Rc<RefCell<HashMap<u32, QrPendingSender>>>;

    struct QrWorkerClient {
        worker: web_sys::Worker,
        next_id: u32,
        pending: QrPendingMap,
        _on_message: Closure<dyn FnMut(web_sys::MessageEvent)>,
        _on_error: Closure<dyn FnMut(web_sys::ErrorEvent)>,
    }

    thread_local! {
        static QR_WORKER: RefCell<Option<QrWorkerClient>> = const { RefCell::new(None) };
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    let req_id: u32 = QR_WORKER.with(|cell| -> Result<u32, String> {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let opts = web_sys::WorkerOptions::new();
            opts.set_type(web_sys::WorkerType::Module);
            let worker = web_sys::Worker::new_with_options("/qr-worker.js", &opts)
                .map_err(|e| format!("Failed to spawn QR decoder worker: {e:?}"))?;
            let pending: QrPendingMap = std::rc::Rc::new(RefCell::new(HashMap::new()));

            let pending_msg = std::rc::Rc::clone(&pending);
            let on_message = Closure::wrap(Box::new(move |evt: web_sys::MessageEvent| {
                let data = evt.data();
                let id = js_sys::Reflect::get(&data, &JsValue::from_str("id"))
                    .ok()
                    .and_then(|v| v.as_f64())
                    .map(|n| n as u32);
                let Some(id) = id else { return };
                let ok = js_sys::Reflect::get(&data, &JsValue::from_str("ok"))
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let res = if ok {
                    let decoded = js_sys::Reflect::get(&data, &JsValue::from_str("decoded"))
                        .ok()
                        .and_then(|v| v.as_string());
                    Ok(decoded)
                } else {
                    let err = js_sys::Reflect::get(&data, &JsValue::from_str("error"))
                        .ok()
                        .and_then(|v| v.as_string())
                        .unwrap_or_else(|| "QR worker decode error".to_string());
                    Err(err)
                };
                if let Some(sender) = pending_msg.borrow_mut().remove(&id) {
                    let _ = sender.send(res);
                }
            }) as Box<dyn FnMut(web_sys::MessageEvent)>);
            worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

            let pending_err = std::rc::Rc::clone(&pending);
            let on_error = Closure::wrap(Box::new(move |evt: web_sys::ErrorEvent| {
                let msg = format!("QR worker error: {}", evt.message());
                for (_, sender) in pending_err.borrow_mut().drain() {
                    let _ = sender.send(Err(msg.clone()));
                }
                // Reset the crashed worker slot so the next decode frame spawns a clean worker.
                QR_WORKER.with(|cell| {
                    if let Ok(mut slot) = cell.try_borrow_mut()
                        && let Some(dead) = slot.take()
                    {
                        dead.worker.terminate();
                    }
                });
            }) as Box<dyn FnMut(web_sys::ErrorEvent)>);
            worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));

            *slot = Some(QrWorkerClient {
                worker,
                next_id: 1,
                pending,
                _on_message: on_message,
                _on_error: on_error,
            });
        }
        let client = slot.as_mut().expect("worker initialized");
        let id = client.next_id;
        client.next_id = client.next_id.wrapping_add(1).max(1);
        client.pending.borrow_mut().insert(id, tx);

        let payload = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&payload, &JsValue::from_str("id"), &JsValue::from_f64(f64::from(id)));
        let _ = js_sys::Reflect::set(&payload, &JsValue::from_str("width"), &JsValue::from_f64(f64::from(width)));
        let _ = js_sys::Reflect::set(&payload, &JsValue::from_str("height"), &JsValue::from_f64(f64::from(height)));
        let luma_arr = js_sys::Uint8Array::from(luma);
        let _ = js_sys::Reflect::set(&payload, &JsValue::from_str("luma"), &luma_arr);
        let transfer = js_sys::Array::of1(&luma_arr.buffer());
        client
            .worker
            .post_message_with_transfer(&payload, &transfer)
            .map_err(|e| {
                client.pending.borrow_mut().remove(&id);
                format!("Failed to post QR frame to worker: {e:?}")
            })?;
        Ok(id)
    })?;
    const QR_WORKER_TIMEOUT_MS: u32 = 15_000;
    use futures::future::{select, Either};
    use std::pin::pin;
    let recv_fut = pin!(rx);
    let timeout_fut = pin!(crate::platform::timer::sleep_ms(QR_WORKER_TIMEOUT_MS));
    match select(recv_fut, timeout_fut).await {
        Either::Left((res, _)) => res
            .map_err(|_| "QR decoder worker channel closed".to_string())?,
        Either::Right((_, _)) => {
            QR_WORKER.with(|cell| {
                if let Some(client) = cell.borrow_mut().as_mut() {
                    client.pending.borrow_mut().remove(&req_id);
                }
            });
            Err("QR decoder worker timed out".to_string())
        }
    }
}

#[cfg(target_arch = "wasm32")]
async fn decode_qr_from_bytes_web(file_bytes: &[u8]) -> Result<String, String> {
    match crate::platform::web_image::decode_qr_or_luma(file_bytes, 1024).await? {
        Ok(decoded) => Ok(decoded),
        Err((w, h, luma)) => decode_qr_luma_via_worker(w, h, &luma)
            .await?
            .ok_or_else(|| "No QR code found in the image".to_string()),
    }
}

/// Outcome of feeding a decoded payload into the live-scan tracker.
/// (Only compiled for platforms with a live-scan path: web wasm32 and
/// the Android WebView bridge — the desktop still-image branch doesn't
/// use it. Wallet-free builds without `cashu` or `scruple` leave it unused.)
#[cfg(any(
    all(feature = "web", target_arch = "wasm32"),
    feature = "mobile_platform"
))]
#[cfg_attr(
    not(any(feature = "cashu", feature = "scruple")),
    allow(dead_code)
)]
enum LiveFeed {
    /// Part of an animated sequence accepted; reassembly ongoing.
    Fragment { resolved: usize, total: Option<usize> },
    /// A complete payload (reassembled animated token/multisig QR or a plain code).
    Complete(String),
}

/// Shared live-scan payload state: animated `ur:` sequences (NUT-16
/// fountain-encoded Cashu tokens) and `xslms1:c:` sequences (Scruple
/// chunked multisig QR transfers) reassemble across frames; anything
/// else is emitted on first sight. Used by BOTH live paths (web wasm32
/// and the Android WebView bridge loop).
#[cfg(any(
    all(feature = "web", target_arch = "wasm32"),
    feature = "mobile_platform"
))]
#[cfg_attr(
    not(any(feature = "cashu", feature = "scruple")),
    allow(dead_code)
)]
struct LivePayloadTracker {
    #[cfg(feature = "cashu")]
    ur_decoder: nostrblue_protocol::nips::cashu_ur::CashuTokenUrDecoder,
    #[cfg(feature = "scruple")]
    xslms_assembler: nostrblue_protocol::nips::scruple_multisig_qr::ChunkedQrAssembler,
}

#[cfg(any(
    all(feature = "web", target_arch = "wasm32"),
    feature = "mobile_platform"
))]
#[cfg_attr(
    not(any(feature = "cashu", feature = "scruple")),
    allow(dead_code)
)]
impl LivePayloadTracker {
    fn new() -> Self {
        Self {
            #[cfg(feature = "cashu")]
            ur_decoder: nostrblue_protocol::nips::cashu_ur::CashuTokenUrDecoder::default(),
            #[cfg(feature = "scruple")]
            xslms_assembler:
                nostrblue_protocol::nips::scruple_multisig_qr::ChunkedQrAssembler::new(),
        }
    }

    fn feed(&mut self, text: &str) -> LiveFeed {
        #[cfg(feature = "cashu")]
        if text.to_ascii_lowercase().starts_with("ur:") {
            if self.ur_decoder.receive(text).is_ok() {
                let resolved = self
                    .ur_decoder
                    .resolved_fragment_count()
                    .unwrap_or_default();
                let total = Some(self.ur_decoder.fragment_count());
                if self.ur_decoder.complete()
                    && let Ok(Some(token)) = self.ur_decoder.token_string()
                {
                    return LiveFeed::Complete(token);
                }
                return LiveFeed::Fragment { resolved, total };
            }
            return LiveFeed::Fragment {
                resolved: 0,
                total: None,
            };
        }
        #[cfg(feature = "scruple")]
        if nostrblue_protocol::nips::scruple_multisig_qr::ChunkedQrAssembler::is_chunk_frame(text) {
            match self.xslms_assembler.feed(text) {
                Ok(prog) => {
                    if let Some(assembled) = prog.completed {
                        return LiveFeed::Complete(assembled);
                    }
                    return LiveFeed::Fragment {
                        resolved: prog.received,
                        total: Some(prog.total),
                    };
                }
                Err(e) => {
                    log::debug!("Ignored malformed xslms1:c: QR frame: {e}");
                    if let Some((got, tot)) = self.xslms_assembler.progress() {
                        return LiveFeed::Fragment {
                            resolved: got,
                            total: Some(tot),
                        };
                    }
                    return LiveFeed::Fragment {
                        resolved: 0,
                        total: None,
                    };
                }
            }
        }
        #[cfg(not(any(feature = "cashu", feature = "scruple")))]
        {
            let _ = self;
        }
        LiveFeed::Complete(text.to_string())
    }
}

/// Extract the basename from a browser `HTMLInputElement.value` path
/// (stripping `C:\fakepath\`, Windows `\`, or POSIX `/` directory prefixes).
#[cfg_attr(not(feature = "web"), allow(dead_code))]
fn file_basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Read file bytes from a Dioxus form data event.
async fn read_file_bytes_from_event(
    e: &Event<FormData>,
    input_id: &str,
) -> Result<Vec<u8>, String> {
    let value = e.value();
    if value.is_empty() {
        return Err("No file selected".to_string());
    }

    #[cfg(feature = "web")]
    {
        read_file_bytes_web(input_id, &value).await
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = input_id;
        // On native, `value` is the file path. Try reading from disk.
        std::fs::read(&value).map_err(|e| format!("Failed to read file: {e}"))
    }
}

/// Live camera QR scanner (NUT-16 capable).
///
/// Opens the rear camera, decodes frames continuously via the same pure-Rust
/// `rqrr` pipeline as the still-image path, and feeds `ur:` parts into cdk's
/// fountain decoder until an animated Cashu token reassembles — showing
/// fragment progress while scanning. Non-UR payloads are emitted on first
/// successful decode.
///
/// Platform support (R2 review — kept honest):
/// - **web (wasm32)**: `getUserMedia` + `web_sys` frame capture.
/// - **Android WebView**: `getUserMedia` works under wry (manifest CAMERA
///   permission + wry's permission bridge — see b4524304); a JS capture
///   loop injected via `document::eval` ships frames to Rust as PNG data
///   URLs, decoded by the same `rqrr` pipeline (no JS QR library).
/// - **Linux desktop**: NO camera layer exists under wry/webkit2gtk
///   (dioxus 0.7.9 wires no permission handler, so getUserMedia is
///   denied) — the still-image picker (`rfd`) renders instead.
#[derive(Props, Clone, PartialEq)]
pub struct QrLiveScannerProps {
    /// Callback fired with the decoded text (a complete cashu token for
    /// animated `ur:` sequences).
    pub on_scan: EventHandler<String>,
    /// Callback fired when the user closes the scanner without a result.
    pub on_close: EventHandler<()>,
    /// Optional hint rendered under the video.
    #[props(default = "Point the camera at a QR code".to_string())]
    pub hint: String,
}

#[component]
pub fn QrLiveScanner(props: QrLiveScannerProps) -> Element {
    let open = use_signal(|| true);
    let mut status = use_signal(String::new);
    let mut progress = use_signal(|| Option::<(usize, Option<usize>)>::None);
    let mut live_error = use_signal(|| Option::<String>::None);
    // `true` once a result has been emitted — stops the loop from firing the
    // callback repeatedly while the overlay unmounts.
    let mut done = use_signal(|| false);
    let progress_label = use_memo(move || {
        progress()
            .map(|(resolved, total)| {
                let total_label = total.map(|n| format!(" of {n}")).unwrap_or_default();
                format!("{resolved} fragments received{total_label}")
            })
            .unwrap_or_default()
    });

    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        // The live `getUserMedia` stream, so teardown can stop its tracks
        // without a DOM lookup (see the `use_drop` below).
        let mut camera_stream: Signal<Option<web_sys::MediaStream>> = use_signal(|| None);
        // Set on unmount / close so a `getUserMedia()` Promise that resolves
        // AFTER teardown stops its camera tracks immediately instead of leaking.
        let unmounted = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(false)));
        let unmounted_effect = unmounted.clone();
        let unmounted_drop = unmounted.clone();
        let unmounted_modal_close = unmounted.clone();
        let unmounted_btn_close = unmounted;
        use_effect(move || {
            let on_scan = props.on_scan;
            let unmounted = unmounted_effect.clone();
            spawn(async move {
                if let Err(e) = run_live_scan(
                    &mut status,
                    &mut progress,
                    &mut done,
                    &mut camera_stream,
                    unmounted,
                    on_scan,
                )
                .await
                {
                    live_error.set(Some(e));
                }
            });
        });
        // Unmounting without the Close button (navigation, a parent closing
        // the overlay, …) cancels the scope-bound scan task mid-loop, so its
        // own teardown never runs and the camera stays on. Stop it here.
        // Spawned on the ROOT scope via `spawn_forever_catch_unwind`: a
        // scope-bound `spawn` inside `use_drop` is dropped before it is ever
        // polled. The stream is snapshotted BEFORE spawning — by the time the
        // task runs the `<video>` element is already gone from the DOM, so
        // `stop_camera`'s element lookup alone would find nothing to stop.
        use_drop(move || {
            unmounted_drop.set(true);
            let stream = (*camera_stream.peek()).clone();
            crate::platform::spawn::spawn_forever_catch_unwind(
                "qr_live_scanner_stop_camera",
                async move {
                    if let Some(stream) = stream {
                        stop_media_stream_tracks(&stream);
                    }
                    stop_camera();
                },
            );
        });

        rsx! {
            crate::components::Modal {
                open,
                label: Some("QR Code Scanner".to_string()),
                size: Some(crate::components::modal::ModalSize::Sm),
                class: Some("p-4".to_string()),
                on_close: move |_| {
                    unmounted_modal_close.set(true);
                    stop_camera();
                    props.on_close.call(());
                },
                video {
                    id: "qr-live-video",
                    class: "w-full rounded-lg bg-black",
                    autoplay: true,
                    playsinline: true,
                    muted: true,
                }
                div { class: "text-center text-sm text-muted-foreground mt-2", "{props.hint}" }
                if !progress_label.is_empty() {
                    div { class: "text-center text-xs text-muted-foreground",
                        "animated QR: {progress_label}"
                    }
                }
                match (&status(), live_error().as_ref()) {
                    (s, None) if !s.is_empty() => rsx! {
                        div { class: "text-center text-xs text-muted-foreground mt-1", "{s}" }
                    },
                    (_, Some(err)) => rsx! {
                        div { class: "text-center text-xs text-red-500 mt-1", "{err}" }
                    },
                    _ => rsx! {},
                }
                button {
                    r#type: "button",
                    class: "mt-3 w-full px-3 py-2 border border-border rounded-lg text-sm hover:bg-accent transition",
                    onclick: move |_| {
                        unmounted_btn_close.set(true);
                        stop_camera();
                        props.on_close.call(());
                    },
                    "Close"
                }
            }
        }
    }
    #[cfg(feature = "mobile_platform")]
    {
        // Android WebView: getUserMedia runs in the WebView (wry grants
        // the CAMERA permission — b4524304 declared it). A JS capture
        // loop (injected below) draws frames to a canvas and ships PNG
        // data URLs across the eval bridge; Rust decodes them with the
        // shared rqrr pipeline. The eval handle is kept in a signal so
        // the Close button can stop the camera.
        let mut scan_handle: Signal<Option<dioxus::document::Eval>> = use_signal(|| None);
        {
            use_effect(move || {
                let on_scan = props.on_scan;
                spawn(async move {
                    if let Err(e) = run_live_scan_mobile(
                        &mut status,
                        &mut progress,
                        &mut done,
                        &mut scan_handle,
                        on_scan,
                    )
                    .await
                    {
                        live_error.set(Some(e));
                    }
                });
            });
        }
        let close_handle = scan_handle;
        // Unmounting without the Close button cancels the scope-bound scan
        // task; the JS loop's `stop` flag is only set by a `"stop"` message,
        // so without this the capture loop (and the camera) would run
        // forever. Root-scoped spawn — a scope-bound `spawn` inside `use_drop`
        // is never polled. The handle is snapshotted before spawning so the
        // channel stays alive for the send.
        use_drop(move || {
            let handle = *scan_handle.peek();
            crate::platform::spawn::spawn_forever_catch_unwind(
                "qr_live_scanner_stop_camera",
                async move {
                    if let Some(handle) = handle {
                        let _ = handle.send("stop");
                    }
                },
            );
        });
        rsx! {
            crate::components::Modal {
                open,
                label: Some("QR Code Scanner".to_string()),
                size: Some(crate::components::modal::ModalSize::Sm),
                class: Some("p-4".to_string()),
                on_close: move |_| {
                    if let Some(handle) = *close_handle.read() {
                        let _ = handle.send("stop");
                    }
                    props.on_close.call(());
                },
                video {
                    id: "qr-live-video",
                    class: "w-full rounded-lg bg-black",
                    autoplay: true,
                    playsinline: true,
                    muted: true,
                }
                div { class: "text-center text-sm text-muted-foreground mt-2", "{props.hint}" }
                if !progress_label.read().is_empty() {
                    div { class: "text-center text-xs text-muted-foreground",
                        "animated QR: {progress_label}"
                    }
                }
                match (&status(), live_error().as_ref()) {
                    (s, None) if !s.is_empty() => rsx! {
                        div { class: "text-center text-xs text-muted-foreground mt-1", "{s}" }
                    },
                    (_, Some(err)) => rsx! {
                        div { class: "text-center text-xs text-red-500 mt-1", "{err}" }
                    },
                    _ => rsx! {},
                }
                button {
                    r#type: "button",
                    class: "mt-3 w-full px-3 py-2 border border-border rounded-lg text-sm hover:bg-accent transition",
                    onclick: move |_| {
                        if let Some(handle) = *close_handle.read() {
                            let _ = handle.send("stop");
                        }
                        props.on_close.call(());
                    },
                    "Close"
                }
            }
        }
    }
    #[cfg(not(any(
        all(feature = "web", target_arch = "wasm32"),
        feature = "mobile_platform"
    )))]
    {
        // Linux desktop: no camera permission layer under wry — offer
        // the still path (QrScanner's rfd dialog on this platform).
        // (The &mut borrows keep the `mut` signal bindings meaningful when
        // the live-scan branches are compiled out.)
        let _ = (
            &mut status,
            &mut progress,
            &mut live_error,
            &mut done,
            &progress_label,
        );
        rsx! {
            crate::components::Modal {
                open,
                label: Some("QR Code Scanner".to_string()),
                size: Some(crate::components::modal::ModalSize::Sm),
                class: Some("p-4 text-center space-y-3".to_string()),
                on_close: move |_| props.on_close.call(()),
                p { class: "text-sm text-muted-foreground",
                    "Live camera scanning is available on web and Android. Pick an image file instead:"
                }
                QrScanner {
                    label: "Pick QR image".to_string(),
                    on_scan: move |decoded| {
                        props.on_scan.call(decoded);
                    },
                }
                button {
                    r#type: "button",
                    class: "w-full px-3 py-2 border border-border rounded-lg text-sm hover:bg-accent transition",
                    onclick: move |_| props.on_close.call(()),
                    "Close"
                }
            }
        }
    }
}

/// Downscaled capture width for per-frame decoding. ~480px gray keeps rqrr's
/// grid detection fast enough for a live loop on mid-range hardware.
#[cfg(all(feature = "web", target_arch = "wasm32"))]
const LIVE_SCAN_WIDTH: u32 = 480;
/// Milliseconds between frame captures.
#[cfg(all(feature = "web", target_arch = "wasm32"))]
const LIVE_SCAN_INTERVAL_MS: u32 = 120;

#[cfg(all(feature = "web", target_arch = "wasm32"))]
fn stop_media_stream_tracks(stream: &web_sys::MediaStream) {
    use wasm_bindgen::JsCast;
    for track in stream.get_tracks() {
        if let Ok(track) = track.dyn_into::<web_sys::MediaStreamTrack>() {
            track.stop();
        }
    }
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
async fn run_live_scan(
    status: &mut Signal<String>,
    #[cfg_attr(not(any(feature = "cashu", feature = "scruple")), allow(unused_variables))]
    progress: &mut Signal<Option<(usize, Option<usize>)>>,
    done: &mut Signal<bool>,
    camera_stream: &mut Signal<Option<web_sys::MediaStream>>,
    unmounted: std::rc::Rc<std::cell::Cell<bool>>,
    on_scan: EventHandler<String>,
) -> Result<(), String> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window().ok_or("no window")?;
    let document = window.document().ok_or("no document")?;

    // Locate the video element this component just rendered.
    let video = {
        let mut video = None;
        for _ in 0..50 {
            if let Some(el) = document.get_element_by_id("qr-live-video") {
                video = Some(
                    el.dyn_into::<web_sys::HtmlVideoElement>()
                        .map_err(|_| "video element cast failed".to_string())?,
                );
                break;
            }
            crate::platform::timer::sleep_ms(20).await;
        }
        video.ok_or("video element not found")?
    };

    // Rear camera; falls back to any camera the browser offers.
    let media_devices = window
        .navigator()
        .media_devices()
        .map_err(|e| format!("mediaDevices unavailable: {e:?}"))?;
    let constraints = web_sys::MediaStreamConstraints::new();
    let video_constraints = web_sys::MediaTrackConstraints::new();
    video_constraints.set_facing_mode(&wasm_bindgen::JsValue::from_str("environment"));
    constraints.set_video(&video_constraints);
    let stream_request = media_devices
        .get_user_media_with_constraints(&constraints)
        .map_err(|e| format!("getUserMedia request failed: {e:?}"))?;
    // Resolve the `getUserMedia()` Promise in a root-scoped task so that if
    // `QrLiveScanner` unmounts (cancelling this component-scoped future) while
    // the camera permission prompt or hardware open is pending, every track on
    // the late-arriving MediaStream is immediately stopped instead of leaking.
    let (stream_tx, stream_rx) =
        futures::channel::oneshot::channel::<Result<web_sys::MediaStream, String>>();
    let unmounted_for_gum = unmounted.clone();
    crate::platform::spawn::spawn_forever_catch_unwind(
        "qr_live_scanner_get_user_media",
        async move {
            let outcome = JsFuture::from(stream_request)
                .await
                .map(web_sys::MediaStream::from)
                .map_err(|e| format!("camera permission denied or unavailable: {e:?}"));
            match outcome {
                Ok(stream) => {
                    if unmounted_for_gum.get() {
                        stop_media_stream_tracks(&stream);
                        return;
                    }
                    if let Err(Ok(stream)) = stream_tx.send(Ok(stream)) {
                        stop_media_stream_tracks(&stream);
                    }
                }
                Err(err) => {
                    let _ = stream_tx.send(Err(err));
                }
            }
        },
    );
    let stream = match stream_rx.await {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => return Err(err),
        Err(_) => return Ok(()),
    };
    if unmounted.get() {
        stop_media_stream_tracks(&stream);
        return Ok(());
    }
    // Hand the stream to the component so its `use_drop` can stop the tracks
    // even if this task is cancelled before its own teardown (below) runs.
    camera_stream.set(Some(stream.clone()));
    video.set_src_object(Some(&stream));
    if let Ok(play_promise) = video.play() {
        // play() resolves once playback starts; a rejection (e.g. autoplay
        // policy edge case) is non-fatal — the frame loop skips until
        // video dimensions are live anyway.
        let _ = JsFuture::from(play_promise).await;
    }

    status.set("Camera active — scanning…".to_string());

    // Offscreen canvas for frame capture.
    let canvas = document
        .create_element("canvas")
        .map_err(|e| format!("canvas creation failed: {e:?}"))?
        .dyn_into::<web_sys::HtmlCanvasElement>()
        .map_err(|_| "canvas cast failed".to_string())?;
    let ctx = canvas
        .get_context("2d")
        .map_err(|e| format!("2d context failed: {e:?}"))?
        .and_then(|c| c.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
        .ok_or("no 2d context")?;

    #[cfg(any(feature = "cashu", feature = "scruple"))]
    let mut payload_tracker = LivePayloadTracker::new();
    let mut native_detector = init_native_qr_detector().await;

    let result: Result<Option<String>, String> = 'scan: loop {
        if *done.peek() {
            break 'scan Ok(None);
        }
        crate::platform::timer::sleep_ms(LIVE_SCAN_INTERVAL_MS).await;

        let vw = video.video_width();
        let vh = video.video_height();
        if vw == 0 || vh == 0 {
            continue; // first frame not ready yet
        }
        let scale = LIVE_SCAN_WIDTH as f64 / vw as f64;
        let (cw, ch) = (LIVE_SCAN_WIDTH, (vh as f64 * scale).round() as u32);
        canvas.set_width(cw);
        canvas.set_height(ch);
        if ctx
            .draw_image_with_html_video_element_and_dw_and_dh(&video, 0.0, 0.0, cw as f64, ch as f64)
            .is_err()
        {
            continue;
        }

        let decoded_text = if let Some((ref detector, ref detect_fn)) = native_detector {
            let canvas_val: wasm_bindgen::JsValue = canvas.clone().into();
            match detect_qr_with_native_detector(detector, detect_fn, &canvas_val).await {
                Ok(found) => found,
                Err(err) => {
                    log::warn!(
                        "Native BarcodeDetector failed at runtime ({err}); falling back to qr-wasm worker"
                    );
                    native_detector = None;
                    decode_canvas_via_qr_worker(&ctx, cw, ch).await
                }
            }
        } else {
            decode_canvas_via_qr_worker(&ctx, cw, ch).await
        };

        let Some(text) = decoded_text else {
            continue;
        };
        let text = text.trim().to_string();
        if text.is_empty() {
            continue;
        }

        #[cfg(any(feature = "cashu", feature = "scruple"))]
        {
            match payload_tracker.feed(&text) {
                LiveFeed::Fragment { resolved, total } => {
                    progress.set(Some((resolved, total)));
                    status.set("Reassembling animated QR…".to_string());
                    continue;
                }
                LiveFeed::Complete(token) => break 'scan Ok(Some(token)),
            }
        }
        #[cfg(not(any(feature = "cashu", feature = "scruple")))]
        {
            // Plain payload: emit immediately.
            break 'scan Ok(Some(text));
        }
    };

    // Tear the camera down regardless of outcome.
    for track in stream.get_tracks() {
        if let Ok(track) = track.dyn_into::<web_sys::MediaStreamTrack>() {
            track.stop();
        }
    }
    video.set_src_object(None);

    match result {
        Ok(Some(decoded)) => {
            done.set(true);
            on_scan.call(decoded);
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
fn stop_camera() {
    // The scan loop owns cleanup when it exits; stopping here would race it.
    // Closing sets `on_close` which unmounts the overlay — the loop's next
    // tick observes unmount via signal drop... the spawned task holds signal
    // handles, so it keeps the component alive until `done`. For simplicity
    // the loop is bounded by the overlay's lifetime: clicking Close while a
    // camera runs stops the tracks through this helper as a belt-and-braces.
    use wasm_bindgen::JsCast;
    if let Some(window) = web_sys::window()
        && let Some(doc) = window.document()
            && let Some(el) = doc.get_element_by_id("qr-live-video")
                && let Ok(video) = el.dyn_into::<web_sys::HtmlVideoElement>() {
                    if let Some(stream) = video.src_object()
                        && let Ok(stream) = stream.dyn_into::<web_sys::MediaStream>() {
                            for track in stream.get_tracks() {
                                if let Ok(track) = track.dyn_into::<web_sys::MediaStreamTrack>() {
                                    track.stop();
                                }
                            }
                        }
                    video.set_src_object(None);
                }
}

/// JS camera-capture loop for the Android WebView live scanner (R2
/// review). Injected with `document::eval` — the WebView is a secure
/// context (`with_https_scheme(true)`), so getUserMedia is available
/// and wry's permission bridge grants the manifest's CAMERA permission.
/// The loop:
/// - resolves on `dioxus.recv()` (Rust sends `"stop"` when the scanner
///   completes or the user closes the overlay),
/// - attaches the rear camera to the `#qr-live-video` preview element,
/// - downscales each frame to ~480px on a canvas and ships it to Rust
///   as a PNG data URL (`dioxus.send`) — DECODING STAYS IN RUST, so
///   both live paths share the exact same `rqrr` pipeline and no JS QR
///   library is vendored,
/// - reports camera failures as `{"error": "…"}` JSON,
/// - stops its tracks and returns on stop, which closes the eval
///   channel (Rust treats `recv` errors as a clean exit).
#[cfg(feature = "mobile_platform")]
#[cfg_attr(
    all(
        feature = "mobile_platform",
        not(any(feature = "cashu", feature = "scruple"))
    ),
    allow(dead_code)
)]
const QR_LIVE_CAMERA_JS: &str = r#"
const stop = { v: false };
dioxus.recv().then(() => { stop.v = true; }).catch(() => { stop.v = true; });
let video = document.getElementById('qr-live-video');
for (let i = 0; i < 50 && !video && !stop.v; i++) {
    await new Promise((r) => setTimeout(r, 20));
    video = document.getElementById('qr-live-video');
}
if (stop.v) {
    return;
}
if (!video) {
    dioxus.send(JSON.stringify({ error: 'video element not found' }));
    return;
}
try {
    const stream = await navigator.mediaDevices.getUserMedia({
        video: { facingMode: 'environment' },
        audio: false,
    });
    if (stop.v) {
        stream.getTracks().forEach((t) => t.stop());
        return;
    }
    video.srcObject = stream;
    await video.play().catch(() => {});
    const canvas = document.createElement('canvas');
    const ctx = canvas.getContext('2d');
    while (!stop.v) {
        const vw = video.videoWidth;
        const vh = video.videoHeight;
        if (vw && vh) {
            const scale = 480 / vw;
            canvas.width = 480;
            canvas.height = Math.max(1, Math.round(vh * scale));
            ctx.drawImage(video, 0, 0, canvas.width, canvas.height);
            dioxus.send(canvas.toDataURL('image/png'));
        }
        await new Promise((r) => setTimeout(r, 150));
    }
    stream.getTracks().forEach((t) => t.stop());
    video.srcObject = null;
} catch (e) {
    dioxus.send(JSON.stringify({ error: String(e) }));
}
"#;

/// Error report shape from [`QR_LIVE_CAMERA_JS`].
#[cfg(feature = "mobile_platform")]
#[cfg_attr(
    all(
        feature = "mobile_platform",
        not(any(feature = "cashu", feature = "scruple"))
    ),
    allow(dead_code)
)]
#[derive(serde::Deserialize)]
struct QrJsError {
    error: String,
}

/// Android live scan: drive [`QR_LIVE_CAMERA_JS`] through the eval
/// channel and decode each shipped frame with the shared Rust pipeline
/// (theme_store's long-lived-eval pattern: the script pushes via
/// `dioxus.send`, this loop `recv`s; a returning script closes the
/// channel and `recv` errors, which we treat as a clean exit).
#[cfg(feature = "mobile_platform")]
#[cfg_attr(
    all(
        feature = "mobile_platform",
        not(any(feature = "cashu", feature = "scruple"))
    ),
    allow(dead_code)
)]
async fn run_live_scan_mobile(
    status: &mut Signal<String>,
    progress: &mut Signal<Option<(usize, Option<usize>)>>,
    done: &mut Signal<bool>,
    scan_handle: &mut Signal<Option<dioxus::document::Eval>>,
    on_scan: EventHandler<String>,
) -> Result<(), String> {
    use base64::Engine as _;
    let mut eval = dioxus::document::eval(QR_LIVE_CAMERA_JS);
    *scan_handle.write() = Some(eval);
    status.set("Starting camera…".to_string());

    let mut tracker = LivePayloadTracker::new();
    loop {
        if *done.peek() {
            let _ = eval.send("stop");
            return Ok(());
        }
        let msg = match eval.recv::<String>().await {
            Ok(m) => m,
            Err(_) => {
                // Channel closed: the JS loop returned (stop flag) or the
                // overlay unmounted. Not an error — the tracks are already
                // stopped by the script.
                return Ok(());
            }
        };
        // Camera failure report from the JS side (permission denied,
        // no camera, …). A data URL is not valid JSON, so this parse
        // only succeeds for the error shape.
        if let Ok(report) = serde_json::from_str::<QrJsError>(&msg) {
            return Err(format!("camera unavailable: {}", report.error));
        }
        let Some(b64) = msg.strip_prefix("data:image/png;base64,") else {
            continue;
        };
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) else {
            continue;
        };
        // No QR in most frames — that's the normal case, not an error.
        if let Ok(text) = decode_qr_from_bytes(&bytes) {
            match tracker.feed(&text) {
                LiveFeed::Fragment { resolved, total } => {
                    progress.set(Some((resolved, total)));
                    status.set("Reassembling animated QR…".to_string());
                }
                LiveFeed::Complete(payload) => {
                    done.set(true);
                    let _ = eval.send("stop");
                    on_scan.call(payload);
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(feature = "web")]
async fn read_file_bytes_web(input_id: &str, raw_value: &str) -> Result<Vec<u8>, String> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window().ok_or("no window")?;
    let document = window.document().ok_or("no document")?;

    // 1. Read directly from this scanner's own `<input id="{input_id}">` element
    //    so `C:\fakepath\` prefixes on `HTMLInputElement.value` never cause a mismatch.
    if let Some(el) = document.get_element_by_id(input_id)
        && let Ok(input) = el.dyn_into::<web_sys::HtmlInputElement>()
        && let Some(files) = input.files()
        && let Some(file) = files.get(0)
    {
        let array_buffer = JsFuture::from(file.array_buffer())
            .await
            .map_err(|e| format!("arrayBuffer failed: {e:?}"))?;
        let uint8 = js_sys::Uint8Array::new(&array_buffer);
        let mut bytes = vec![0u8; uint8.length() as usize];
        uint8.copy_to(&mut bytes);
        // Clear value so picking the same image filename again re-triggers `onchange`.
        input.set_value("");
        return Ok(bytes);
    }

    // 2. Fallback: scan file inputs matching by basename (`C:\fakepath\foo.png` -> `foo.png`).
    let expected_name = file_basename(raw_value);
    let inputs = document
        .query_selector_all("input[type='file']")
        .map_err(|e| format!("querySelectorAll failed: {e:?}"))?;
    for i in 0..inputs.length() {
        if let Some(input) = inputs.get(i)
            && let Ok(input) = input.dyn_into::<web_sys::HtmlInputElement>()
            && let Some(files) = input.files()
            && let Some(file) = files.get(0)
            && file.name() == expected_name
        {
            let array_buffer = JsFuture::from(file.array_buffer())
                .await
                .map_err(|e| format!("arrayBuffer failed: {e:?}"))?;
            let uint8 = js_sys::Uint8Array::new(&array_buffer);
            let mut bytes = vec![0u8; uint8.length() as usize];
            uint8.copy_to(&mut bytes);
            input.set_value("");
            return Ok(bytes);
        }
    }
    Err(format!(
        "Could not find file {expected_name:?} in any file input"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_basename_strips_fakepath_and_directory_prefixes() {
        assert_eq!(file_basename(r"C:\fakepath\invoice-qr.png"), "invoice-qr.png");
        assert_eq!(file_basename("/tmp/uploads/scan.jpg"), "scan.jpg");
        assert_eq!(file_basename("plain.webp"), "plain.webp");
        assert_eq!(file_basename(""), "");
    }

    #[test]
    fn format_list_supports_qr_code_checks_for_qr_code_format() {
        assert!(format_list_supports_qr_code(["ean_13", "qr_code"]));
        assert!(format_list_supports_qr_code(["QR_CODE"]));
        assert!(!format_list_supports_qr_code(["ean_13", "code_128"]));
        assert!(!format_list_supports_qr_code::<[&str; 0], &str>([]));
    }
}

