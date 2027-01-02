//! Lazy-loaded Web Worker WASM sidecar for `nostr.blue` Marmot / MDK
//! encrypted group messaging.
//!
//! Runs `nostrblue_marmot::mdk_facade::MdkAccountSession` (`cgka-engine`,
//! `openmls`, ML-KEM-768, ML-DSA-44, `transport-nostr-peeler`, `marmot-pairing`)
//! strictly inside `/marmot-worker.js` so initial page load pays 0 KB for MLS/PQ
//! crypto and all MLS state transitions stay off the main UI thread.

use std::cell::RefCell;

use nostrblue_marmot::mdk_facade::MdkAccountSession;
use nostrblue_marmot::worker_dispatch::dispatch_worker_request;
use nostrblue_protocol::marmot_types::MarmotWorkerRequest;
use wasm_bindgen::prelude::*;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
mod worker_time {
    use core::time::Duration;
    use js_sys::Reflect;
    use universal_time::{Instant, MonotonicClock, SystemTime, WallClock, define_time_provider};
    use wasm_bindgen::{JsCast, JsValue};

    struct WorkerTimeProvider;

    fn monotonic_millis() -> f64 {
        let global = js_sys::global();
        if let Ok(perf) = Reflect::get(&global, &JsValue::from_str("performance"))
            && let Ok(now_fn) = Reflect::get(&perf, &JsValue::from_str("now"))
            && let Some(func) = now_fn.dyn_ref::<js_sys::Function>()
            && let Ok(val) = func.call0(&perf)
            && let Some(ms) = val.as_f64()
        {
            return ms;
        }
        js_sys::Date::now()
    }

    impl WallClock for WorkerTimeProvider {
        fn system_time(&self) -> SystemTime {
            SystemTime::from_unix_duration(Duration::from_secs_f64(
                js_sys::Date::now() / 1000.0,
            ))
        }
    }

    impl MonotonicClock for WorkerTimeProvider {
        fn instant(&self) -> Instant {
            Instant::from_ticks(Duration::from_secs_f64(monotonic_millis() / 1000.0))
        }
    }

    define_time_provider!(WorkerTimeProvider);
}

thread_local! {
    static SESSION: RefCell<Option<MdkAccountSession>> = const { RefCell::new(None) };
}

/// Initialize panic hook once on worker load.
#[wasm_bindgen]
pub fn marmot_wasm_init() {
    console_error_panic_hook::set_once();
}

/// Execute a single JSON-encoded [`MarmotWorkerRequest`] against the worker's
/// in-memory [`MdkAccountSession`] and return a JSON-encoded `MarmotWorkerResponse`.
#[wasm_bindgen]
pub fn marmot_wasm_call(request_json: String) -> Result<String, JsValue> {
    let req: MarmotWorkerRequest = serde_json::from_str(&request_json)
        .map_err(|e| JsValue::from_str(&format!("Invalid Marmot worker request: {e}")))?;

    let resp = SESSION
        .with(|cell| {
            let mut slot = cell.try_borrow_mut().map_err(|_| {
                "Marmot WASM session poisoned after prior trap — worker restart required"
                    .to_string()
            })?;
            dispatch_worker_request(&mut slot, req)
        })
        .map_err(|e| JsValue::from_str(&e))?;

    serde_json::to_string(&resp)
        .map_err(|e| JsValue::from_str(&format!("Failed serializing Marmot worker response: {e}")))
}

/// Derive the canonical 8-byte hex `server_key_id` for a `1,216`-byte
/// hex-encoded `XWingDraft06` (`0x647a`) push server KEM public key.
#[wasm_bindgen]
pub fn marmot_push_v2_derive_server_key_id(server_kem_pk_hex: String) -> Result<String, JsValue> {
    nostrblue_marmot::push_v2::derive_server_key_id_hex(&server_kem_pk_hex)
        .map_err(|e| JsValue::from_str(&e))
}

/// Encrypt a platform device token (`"apns"` or `"fcm"`) into a JSON object
/// containing the base64-encoded `2,170`-byte `EncryptedTokenV2` chunk and its
/// derived `server_key_id_hex`.
#[wasm_bindgen]
pub fn marmot_push_v2_encrypt_token(
    platform: String,
    token_utf8: String,
    server_config_json: String,
) -> Result<String, JsValue> {
    let plat = nostrblue_marmot::push_v2::PushPlatformV2::parse_strict(&platform)
        .map_err(|e| JsValue::from_str(&e))?;
    let cfg: nostrblue_marmot::push_v2::PushServerKemConfig =
        serde_json::from_str(&server_config_json)
            .map_err(|e| JsValue::from_str(&format!("Invalid PushServerKemConfig JSON: {e}")))?;
    let validated = cfg.validate().map_err(|e| JsValue::from_str(&e))?;
    let chunk = nostrblue_marmot::push_v2::encrypt_token_v2(plat, token_utf8.as_bytes(), &cfg)
        .map_err(|e| JsValue::from_str(&e))?;
    let encoded_chunk = nostrblue_marmot::push_v2::encode_trigger_rumor_content_v2(&[chunk])
        .map_err(|e| JsValue::from_str(&e))?;
    let mut key_id_hex = String::with_capacity(16);
    for b in validated.server_key_id {
        use std::fmt::Write as _;
        let _ = write!(&mut key_id_hex, "{b:02x}");
    }
    serde_json::to_string(&serde_json::json!({
        "encrypted_token_b64": encoded_chunk,
        "server_key_id_hex": key_id_hex,
        "chunk_bytes": nostrblue_marmot::push_v2::MIP05_V2_CHUNK_BYTES,
    }))
    .map_err(|e| JsValue::from_str(&format!("Failed serializing encrypted token result: {e}")))
}

/// Build `8 + 1` CSPRNG-padded anonymous NIP-59 `kind 1059` gift wraps
/// (wrapping `kind 446` rumors tagged `[["v", "marmot-push-v2"]]`) from a JSON
/// array of base64-encoded `2,170`-byte `EncryptedTokenV2` chunks.
#[wasm_bindgen]
pub fn marmot_push_v2_build_trigger_gift_wraps(
    server_pubkey_hex: String,
    chunks_b64_json: String,
    now_secs: u64,
) -> Result<String, JsValue> {
    let encoded_chunks: Vec<String> = serde_json::from_str(&chunks_b64_json)
        .map_err(|e| JsValue::from_str(&format!("Invalid chunks_b64_json: {e}")))?;
    let mut chunks = Vec::with_capacity(encoded_chunks.len());
    for item in &encoded_chunks {
        let decoded = nostrblue_marmot::push_v2::decode_trigger_rumor_content_v2(item)
            .map_err(|e| JsValue::from_str(&e))?;
        if decoded.len() != 1 {
            return Err(JsValue::from_str(
                "Each chunk entry must decode to exactly one 2170-byte EncryptedTokenV2",
            ));
        }
        chunks.push(decoded[0]);
    }
    let wraps = nostrblue_marmot::push_v2::build_padded_trigger_gift_wraps_v2(
        &server_pubkey_hex,
        &chunks,
        now_secs,
    )
    .map_err(|e| JsValue::from_str(&e))?;
    let jsons: Vec<String> = wraps.iter().map(|ev| ev.as_json()).collect();
    serde_json::to_string(&jsons)
        .map_err(|e| JsValue::from_str(&format!("Failed serializing trigger gift wraps: {e}")))
}

/// Evaluate MIP-05 anti-downgrade and `pending_confirmation` gossip policy
/// inside the Marmot WASM worker.
#[wasm_bindgen]
pub fn marmot_push_v2_check_group_policy(
    ciphersuite_id: u16,
    requires_0x8011: bool,
    pending_confirmation: bool,
    is_disbanded: bool,
    is_removed: bool,
) -> Result<String, JsValue> {
    let v1_allowed =
        nostrblue_marmot::push_v2::is_v1_token_allowed_for_group(ciphersuite_id, requires_0x8011);
    let gossip_res = nostrblue_marmot::push_v2::ensure_gossip_allowed_for_group(
        pending_confirmation,
        is_disbanded,
        is_removed,
    );
    serde_json::to_string(&serde_json::json!({
        "v1_allowed": v1_allowed,
        "gossip_allowed": gossip_res.is_ok(),
        "gossip_reason": gossip_res.err(),
        "capability_ext": nostrblue_marmot::push_v2::PUSH_NOTIFICATIONS_V2_CAPABILITY,
        "kem_id": nostrblue_marmot::push_v2::XWING_DRAFT06_KEM_ID,
    }))
    .map_err(|e| JsValue::from_str(&format!("Failed serializing group push policy: {e}")))
}

/// Seal a canonical `kind 473` `HistoryBundle` JSON string inside the Marmot
/// WASM sidecar using ChaCha20-Poly1305 (zero nonce, AAD `"marmot history bundle v1"`).
#[wasm_bindgen]
pub fn marmot_history_seal_bundle(
    bundle_json: String,
    max_plaintext_bytes: usize,
) -> Result<String, JsValue> {
    nostrblue_marmot::facade::history::seal_history_bundle_json(&bundle_json, max_plaintext_bytes)
        .map_err(|e| JsValue::from_str(&e))
}

/// Verify SHA-256 and open a base64-encoded ChaCha20-Poly1305 `kind 473`
/// `HistoryBundle` inside the Marmot WASM sidecar.
#[wasm_bindgen]
pub fn marmot_history_open_bundle(
    key_hex: String,
    expected_sha256_hex: String,
    ciphertext_b64: String,
    max_plaintext_bytes: usize,
) -> Result<String, JsValue> {
    nostrblue_marmot::facade::history::open_history_bundle_json(
        &key_hex,
        &expected_sha256_hex,
        &ciphertext_b64,
        max_plaintext_bytes,
    )
    .map_err(|e| JsValue::from_str(&e))
}

/// Validate a canonical inner `kind 473` history delivery JSON envelope.
#[wasm_bindgen]
pub fn marmot_history_validate_delivery(delivery_json: String) -> Result<String, JsValue> {
    nostrblue_marmot::facade::history::validate_history_delivery_json(&delivery_json)
        .map_err(|e| JsValue::from_str(&e))
}
