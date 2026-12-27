use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use dioxus::prelude::*;
use universal_time::Instant;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Nip05Status {
    Unknown,
    Verifying,
    Verified,
    Impersonator,
    Error,
}

const CACHE_TTL_SECS: u64 = 8 * 60 * 60;
/// Maximum time an entry may remain in `Verifying` before it expires and may be retried.
const VERIFYING_TTL_SECS: u64 = 30;
const NIP05_CACHE_CAPACITY: usize = 2_048;
/// Hard ceiling on `.well-known/nostr.json` responses (256 KiB).
const MAX_NIP05_RESPONSE_BYTES: usize = 256 * 1024;

/// O(1) per-key reactive NIP-05 verification cache so each `Nip05Badge`
/// subscribes strictly to its own `(pubkey, nip05)` key with zero polling.
pub(super) static NIP05_CACHE: GlobalEntityStore<String, Nip05Status> =
    Global::new(|| EntityMap::new(NIP05_CACHE_CAPACITY));

static NIP05_TIMESTAMPS: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cache_key(pubkey: &str, nip05: &str) -> String {
    format!("{}:{}", pubkey, nip05.to_lowercase())
}

fn is_fresh(key: &str, ttl_secs: u64) -> bool {
    NIP05_TIMESTAMPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .is_some_and(|checked_at| checked_at.elapsed().as_secs() < ttl_secs)
}

fn resolve_status(key: &str, cached: Option<Nip05Status>) -> Nip05Status {
    match cached {
        Some(Nip05Status::Verified) if is_fresh(key, CACHE_TTL_SECS) => Nip05Status::Verified,
        Some(Nip05Status::Impersonator) if is_fresh(key, CACHE_TTL_SECS) => {
            Nip05Status::Impersonator
        }
        Some(Nip05Status::Verifying) if is_fresh(key, VERIFYING_TTL_SECS) => Nip05Status::Verifying,
        Some(Nip05Status::Error) if is_fresh(key, CACHE_TTL_SECS) => Nip05Status::Error,
        _ => Nip05Status::Unknown,
    }
}

fn record_status(key: String, status: Nip05Status) {
    {
        let mut ts = NIP05_TIMESTAMPS.lock().unwrap_or_else(|e| e.into_inner());
        if ts.len() >= NIP05_CACHE_CAPACITY && !ts.contains_key(&key) {
            ts.retain(|_, t| t.elapsed().as_secs() < CACHE_TTL_SECS);
            if ts.len() >= NIP05_CACHE_CAPACITY {
                ts.clear();
            }
        }
        ts.insert(key.clone(), Instant::now());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        NIP05_CACHE.resolve().insert_entry(key, status);
    }
}

/// Untracked snapshot of NIP-05 status for `(pubkey, nip05)`.
pub fn get_nip05_status(pubkey: &str, nip05: &str) -> Nip05Status {
    if dioxus::core::Runtime::try_current().is_none() {
        return Nip05Status::Unknown;
    }
    let key = cache_key(pubkey, nip05);
    let cached = NIP05_CACHE.resolve().peek_entry(&key);
    resolve_status(&key, cached)
}

/// O(1) reactive lookup for UI components (`Nip05Badge`): subscribes strictly
/// to `(pubkey, nip05)`'s hashed child slot so verification updates wake ONLY
/// matching badges without any polling timer.
pub fn get_nip05_status_tracked(pubkey: &str, nip05: &str) -> Nip05Status {
    let key = cache_key(pubkey, nip05);
    let cached = NIP05_CACHE.resolve().get_tracked(&key);
    resolve_status(&key, cached)
}

pub fn verify_nip05(pubkey: &str, nip05: &str) {
    // Under full Tor/SOCKS5 privacy mode, skip silent automatic background
    // NIP-05 domain probing on every viewed profile/note to avoid third-party
    // domain metadata leaks. Manual retries (`retry_nip05`) still run over the proxy.
    if crate::platform::http::is_full_proxy_active() {
        return;
    }
    verify_nip05_inner(pubkey, nip05);
}

fn verify_nip05_inner(pubkey: &str, nip05: &str) {
    let key = cache_key(pubkey, nip05);
    if !matches!(
        resolve_status(&key, NIP05_CACHE.resolve().peek_entry(&key)),
        Nip05Status::Unknown
    ) {
        return;
    }

    record_status(key.clone(), Nip05Status::Verifying);

    let pubkey_hex = pubkey.to_string();
    let nip05_str = nip05.to_string();
    let key_clone = key.clone();
    // Run detached from the calling badge component scope so scrolling past a badge
    // cannot cancel the verification task and strand the entry in `Verifying`.
    crate::platform::spawn::spawn_forever_catch_unwind("nip05_verify", async move {
        let result = do_verify(&pubkey_hex, &nip05_str).await;
        record_status(key_clone, result);
    });
}

async fn do_verify(pubkey_hex: &str, nip05: &str) -> Nip05Status {
    let (name, raw_domain) = match nip05.split_once('@') {
        Some((n, d)) => (n.trim(), d.trim()),
        None => return Nip05Status::Error,
    };

    if name.is_empty() || raw_domain.is_empty() {
        return Nip05Status::Error;
    }

    let domain = match crate::utils::validation::validate_public_domain(raw_domain) {
        Ok(d) => d,
        Err(reason) => {
            log::debug!("NIP-05 rejected unsafe domain '{}': {}", raw_domain, reason);
            return Nip05Status::Error;
        }
    };

    let url = format!(
        "https://{}/.well-known/nostr.json?name={}",
        domain,
        urlencoding::encode(name)
    );
    if crate::platform::http::validate_outbound_url(&url, false).is_err() {
        return Nip05Status::Error;
    }

    let client = match crate::platform::http::http_client() {
        Ok(c) => c,
        Err(_) => return Nip05Status::Error,
    };

    let resp = match crate::platform::http::send_with_timeout(
        client.get(&url).header("Accept", "application/json"),
        &format!("verify NIP-05 {nip05}"),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            log::debug!("NIP-05 fetch failed for {}: {}", nip05, e);
            return Nip05Status::Error;
        }
    };

    if !resp.status().is_success() {
        log::debug!("NIP-05 returned {} for {}", resp.status(), nip05);
        return Nip05Status::Error;
    }

    let body: serde_json::Value =
        match crate::platform::http::read_response_json_bounded(resp, MAX_NIP05_RESPONSE_BYTES)
            .await
        {
            Ok(b) => b,
            Err(e) => {
                log::debug!("NIP-05 parse failed for {}: {}", nip05, e);
                return Nip05Status::Error;
            }
        };

    let names = match body.get("names").and_then(|n| n.as_object()) {
        Some(m) => m,
        None => return Nip05Status::Error,
    };

    let name_lower = name.to_lowercase();
    let returned_pubkey = match names
        .get(&name_lower)
        .or_else(|| {
            names
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v)
        })
        .and_then(|v| v.as_str())
    {
        Some(pk) => pk,
        None => return Nip05Status::Impersonator,
    };

    if returned_pubkey.to_lowercase() == pubkey_hex.to_lowercase() {
        log::debug!("NIP-05 verified: {} matches {}", nip05, pubkey_hex);
        Nip05Status::Verified
    } else {
        log::debug!(
            "NIP-05 impersonator: {} returned {} expected {}",
            nip05,
            returned_pubkey,
            pubkey_hex
        );
        Nip05Status::Impersonator
    }
}

pub fn retry_nip05(pubkey: &str, nip05: &str) {
    let key = cache_key(pubkey, nip05);
    NIP05_TIMESTAMPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
    if dioxus::core::Runtime::try_current().is_some() {
        NIP05_CACHE.resolve().remove_entry(&key);
    }
    verify_nip05_inner(pubkey, nip05);
}
