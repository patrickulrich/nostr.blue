//! Filtered WASM console logger (replaces `wasm_logger`) + nostr-sdk demotion table.
//!
//! **WASM:** byte-identical console formatting to `wasm_logger` 0.2 (level
//! badge + `file:line` + styled args), plus a demotion table for known-benign
//! nostr-sdk diagnostics that otherwise flood the console at ERROR level.
//! SDK records reach the `log` facade automatically via `tracing`'s built-in
//! `log` feature (`Cargo.toml` keeps `dioxus/logger` OFF so no global tracing
//! subscriber blocks tracing's log bridge), with `target()` set to the callsite
//! module path — which is what the table matches on.
//!
//! | Target | Message | Action |
//! |---|---|---|
//! | `nostr_sdk::relay::inner` | `subscription not found`, `invalid message format`, `event doesn't match the subscription filter` | drop — relays pushing events for subs we already CLOSEd / SDK filter re-validation drops |
//! | `nostr_sdk::relay::inner` | `relay URL does not match` | **warn** — SDK declining mismatched NIP-42 challenges (proxy/path relays) |
//! | `nostr_sdk::client::api::fetch_events` | `Failed to handle streamed event` + `relay not connected` | drop — connection churn mid-stream |
//! | `nostr_sdk::client::api::fetch_events` | same + relay-limit errors (`too many subscriptions`, `kind not allowed`) | **warn** — real relay-side signals, reduced volume |
//! | `nostr_sdk::client::gossip::updater` | `relay banned` / `relay not connected` | drop — repeated once per gossip cycle |
//!
//! Everything else (all app logs included) passes through unchanged.
//! Default max level `Info`; override at runtime via the localStorage key
//! `nb_log_level` (`trace`/`debug`/`info`/`warn`/`error`/`off`) for dev
//! digs — see the DRY plan's log-cleanup workstream.
#[cfg(target_arch = "wasm32")]
use log::{Level, LevelFilter, Log, Metadata, Record};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::JsValue;
#[cfg(target_arch = "wasm32")]
use web_sys::console;

/// localStorage key overriding the max log level (dev aid).
#[cfg(target_arch = "wasm32")]
const LEVEL_OVERRIDE_KEY: &str = "nb_log_level";

/// Install the filtered WASM console logger.
/// On non-wasm32 targets the log implementation is `env_logger`, set up by the caller;
/// `tracing` forwards SDK events into `log` via its built-in `log` feature.
pub fn init() {
    #[cfg(target_arch = "wasm32")]
    {
        let max_level = configured_level();
        let logger = FilteredLogger { max_level };
        match log::set_boxed_logger(Box::new(logger)) {
            Ok(()) => log::set_max_level(max_level),
            Err(e) => console::error_1(&JsValue::from(e.to_string())),
        }
    }
}

#[cfg(target_arch = "wasm32")]
#[allow(
    clippy::disallowed_methods,
    reason = "reads one raw key before the log facade exists, so it cannot go through the storage layer's logging"
)]
fn configured_level() -> LevelFilter {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(LEVEL_OVERRIDE_KEY).ok().flatten())
        .and_then(|v| match v.trim().to_ascii_lowercase().as_str() {
            "trace" => Some(LevelFilter::Trace),
            "debug" => Some(LevelFilter::Debug),
            "info" => Some(LevelFilter::Info),
            "warn" => Some(LevelFilter::Warn),
            "error" => Some(LevelFilter::Error),
            "off" => Some(LevelFilter::Off),
            _ => None,
        })
        .unwrap_or(LevelFilter::Info)
}

#[cfg(target_arch = "wasm32")]
struct FilteredLogger {
    max_level: LevelFilter,
}

/// Demotion table: the level a record should print at, or `None` to drop.
/// Only nostr-sdk targets are inspected (app logs pass through untouched —
/// and without paying the args-formatting allocation).
#[cfg(target_arch = "wasm32")]
fn effective_level(record: &Record<'_>) -> Option<Level> {
    if !record.target().starts_with("nostr_sdk") {
        return Some(record.level());
    }
    let msg = record.args().to_string();
    if record.target().starts_with("nostr_sdk::relay::inner")
        && (msg.contains("subscription not found")
            || msg.contains("invalid message format")
            || msg.contains("event doesn't match the subscription filter"))
    {
        return None;
    }
    // NIP-42 AUTH challenges whose relay URL doesn't match the connection
    // URL (proxy/path relays like filter.nostr.wine/npub…, orly.dev): the
    // SDK declines these by design; not actionable client-side.
    if record.target().starts_with("nostr_sdk::relay::inner")
        && msg.contains("relay URL does not match")
    {
        return Some(Level::Warn);
    }
    if record.target().starts_with("nostr_sdk::client::api::fetch_events")
        && msg.contains("Failed to handle streamed event")
    {
        if msg.contains("relay not connected") {
            return None;
        }
        // `too many subscriptions` / `kind not allowed` and other relay-side
        // rejections are real routing signals — keep them, at reduced volume.
        return Some(Level::Warn);
    }
    if record.target().starts_with("nostr_sdk::client::gossip::updater")
        && (msg.contains("relay banned") || msg.contains("relay not connected"))
    {
        return None;
    }
    Some(record.level())
}

#[cfg(target_arch = "wasm32")]
impl Log for FilteredLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= self.max_level
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let Some(level) = effective_level(record) else {
            return;
        };
        if level > self.max_level {
            return;
        }
        let style = Style::instance();
        let s = format!(
            "%c{}%c {}:{}%c {}",
            level,
            record.file().unwrap_or_else(|| record.target()),
            record
                .line()
                .map_or_else(|| "[Unknown]".to_string(), |line| line.to_string()),
            record.args(),
        );
        let s = JsValue::from_str(&s);
        let tgt_style = JsValue::from_str(&style.tgt);
        let args_style = JsValue::from_str(&style.args);
        match level {
            Level::Trace => console::debug_4(
                &s,
                &JsValue::from_str(&style.lvl_trace),
                &tgt_style,
                &args_style,
            ),
            Level::Debug => {
                console::log_4(&s, &JsValue::from_str(&style.lvl_debug), &tgt_style, &args_style)
            }
            Level::Info => {
                console::info_4(&s, &JsValue::from_str(&style.lvl_info), &tgt_style, &args_style)
            }
            Level::Warn => {
                console::warn_4(&s, &JsValue::from_str(&style.lvl_warn), &tgt_style, &args_style)
            }
            Level::Error => console::error_4(
                &s,
                &JsValue::from_str(&style.lvl_error),
                &tgt_style,
                &args_style,
            ),
        }
    }

    fn flush(&self) {}
}

/// Console CSS styles — identical to `wasm_logger` so output looks the same.
#[cfg(target_arch = "wasm32")]
struct Style {
    lvl_trace: String,
    lvl_debug: String,
    lvl_info: String,
    lvl_warn: String,
    lvl_error: String,
    tgt: String,
    args: String,
}

#[cfg(target_arch = "wasm32")]
impl Style {
    fn new() -> Self {
        let base = String::from("color: white; padding: 0 3px; background:");
        Self {
            lvl_trace: format!("{base} gray;"),
            lvl_debug: format!("{base} blue;"),
            lvl_info: format!("{base} green;"),
            lvl_warn: format!("{base} orange;"),
            lvl_error: format!("{base} darkred;"),
            tgt: String::from("font-weight: bold; color: inherit"),
            args: String::from("background: inherit; color: inherit"),
        }
    }

    fn instance() -> &'static Style {
        static STYLE: std::sync::OnceLock<Style> = std::sync::OnceLock::new();
        STYLE.get_or_init(Style::new)
    }
}

#[cfg(test)]
mod tests {
    /// Pins the load-bearing contract that nostr-sdk `tracing::` events arrive
    /// at the `log` facade with the callsite module path as `target()` (which
    /// the demotion table matches on) via `tracing`'s built-in `log` feature,
    /// with no `dioxus-logger` / `tracing-wasm` subscriber hijacking dispatch.
    #[test]
    fn sdk_tracing_events_forward_to_log_facade_with_module_target() {
        use std::sync::Mutex;
        use std::time::Duration;

        static CAPTURED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
        struct Probe;
        impl log::Log for Probe {
            fn enabled(&self, _: &log::Metadata<'_>) -> bool {
                true
            }
            fn log(&self, r: &log::Record<'_>) {
                if r.target().starts_with("nostr_sdk") {
                    CAPTURED
                        .lock()
                        .unwrap()
                        .push((r.target().to_string(), r.args().to_string()));
                }
            }
            fn flush(&self) {}
        }

        let _ = log::set_boxed_logger(Box::new(Probe)); // sole installer in this test binary
        log::set_max_level(log::LevelFilter::Info);

        // Connecting to a dead localhost port emits `Connection failed.` from
        // nostr_sdk::relay::inner — the same callsite class the demotion
        // table targets. Localhost only; no external network needed.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let client = nostr_sdk::client::Client::default();
            client.add_relay("ws://127.0.0.1:1").await.unwrap();
            client.connect().await;
            for _ in 0..20 {
                if !CAPTURED.lock().unwrap().is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            client.shutdown().await;
        });

        let captured = CAPTURED.lock().unwrap();
        assert!(
            captured.iter().any(|(t, a)| t.starts_with("nostr_sdk::relay::inner")
                && a.contains("Connection failed")),
            "expected a nostr_sdk::relay::inner 'Connection failed' record at the log facade, got: {captured:?}"
        );
    }
}
