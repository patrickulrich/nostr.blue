use crate::stores::signer::SignerType;
use nostr::event::{Event, EventBuilder, FinalizeEvent, FinalizeEventAsync, FinalizeUnsignedEvent, UnsignedEvent};
use std::sync::atomic::{AtomicU8, Ordering};

const STORAGE_KEY_POW_DIFFICULTY: &str = "nostr_blue_pow_difficulty";

static DEFAULT_POW_DIFFICULTY: AtomicU8 = AtomicU8::new(0);

/// Get the current default NIP-13 PoW difficulty (`0` = disabled).
pub fn default_pow_difficulty() -> u8 {
    let cached = DEFAULT_POW_DIFFICULTY.load(Ordering::Relaxed);
    if cached > 0 {
        return cached;
    }
    let stored = crate::platform::storage::get::<u8>(STORAGE_KEY_POW_DIFFICULTY)
        .unwrap_or(0)
        .min(nostrblue_protocol::nip13_policy::MAX_POW_DIFFICULTY);
    if stored > 0 {
        DEFAULT_POW_DIFFICULTY.store(stored, Ordering::Relaxed);
    }
    stored
}

/// Persist and apply the default NIP-13 PoW difficulty (`0..=40`).
pub fn set_default_pow_difficulty(difficulty: u8) {
    let clamped = difficulty.min(nostrblue_protocol::nip13_policy::MAX_POW_DIFFICULTY);
    DEFAULT_POW_DIFFICULTY.store(clamped, Ordering::Relaxed);
    let _ = crate::platform::storage::set(STORAGE_KEY_POW_DIFFICULTY, &clamped);
}

/// Maximum wall-clock time spent mining NIP-13 PoW for a single event before
/// aborting so high-difficulty settings cannot hang signing indefinitely.
const MAX_POW_MINE_DURATION: std::time::Duration = std::time::Duration::from_secs(30);

/// Cooperatively mine NIP-13 PoW on an [`UnsignedEvent`] with bounded timeout
/// and periodic `created_at` refresh:
/// - On native targets: offloads to `tokio::task::spawn_blocking` with a
///   cooperative timeout/refresh loop.
/// - On WASM: yields to the browser event loop every 2,048 iterations so the UI stays responsive.
async fn mine_unsigned_event(
    mut unsigned: UnsignedEvent,
    difficulty: u8,
) -> Result<UnsignedEvent, String> {
    if difficulty == 0 {
        return Ok(unsigned);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        tokio::task::spawn_blocking(move || {
            let started = instant::Instant::now();
            let mut last_ts_refresh = started;
            let mut nonce: u128 = 0;
            unsigned.tags.push(nostr::event::Tag::pow(0, difficulty));
            let pow_idx = unsigned.tags.len() - 1;
            loop {
                for _ in 0..8192u32 {
                    nonce = nonce.wrapping_add(1);
                    unsigned.tags[pow_idx] = nostr::event::Tag::pow(nonce, difficulty);
                    let id = unsigned.compute_id();
                    if id.check_pow(difficulty) {
                        unsigned.id = Some(id);
                        return Ok(unsigned);
                    }
                }
                if started.elapsed() >= MAX_POW_MINE_DURATION {
                    return Err(format!(
                        "PoW mining (difficulty {difficulty}) timed out after {}s",
                        MAX_POW_MINE_DURATION.as_secs()
                    ));
                }
                if last_ts_refresh.elapsed() >= std::time::Duration::from_secs(5) {
                    unsigned.created_at = nostr::types::Timestamp::from(
                        crate::platform::timestamp::now_secs(),
                    );
                    last_ts_refresh = instant::Instant::now();
                }
            }
        })
        .await
        .map_err(|e| format!("PoW worker join failed: {e}"))?
    }
    #[cfg(target_arch = "wasm32")]
    {
        let started = instant::Instant::now();
        let mut last_ts_refresh = started;
        let mut nonce: u128 = 0;
        unsigned.tags.push(nostr::event::Tag::pow(0, difficulty));
        let pow_idx = unsigned.tags.len() - 1;
        loop {
            for _ in 0..2048u32 {
                nonce = nonce.wrapping_add(1);
                unsigned.tags[pow_idx] = nostr::event::Tag::pow(nonce, difficulty);
                let id = unsigned.compute_id();
                if id.check_pow(difficulty) {
                    unsigned.id = Some(id);
                    return Ok(unsigned);
                }
            }
            if started.elapsed() >= MAX_POW_MINE_DURATION {
                return Err(format!(
                    "PoW mining (difficulty {difficulty}) timed out after {}s",
                    MAX_POW_MINE_DURATION.as_secs()
                ));
            }
            if last_ts_refresh.elapsed() >= std::time::Duration::from_secs(5) {
                unsigned.created_at = nostr::types::Timestamp::from(
                    crate::platform::timestamp::now_secs(),
                );
                last_ts_refresh = instant::Instant::now();
            }
            crate::platform::timer::sleep_ms(0).await;
        }
    }
}

pub async fn sign_event_builder(builder: EventBuilder) -> Result<Event, String> {
    let signer =
        crate::stores::signer::get_signer().ok_or_else(|| "No signer available".to_string())?;
    sign_event_builder_with_signer(builder, signer).await
}

pub async fn sign_event_builder_with_signer(
    builder: EventBuilder,
    signer: SignerType,
) -> Result<Event, String> {
    let difficulty = default_pow_difficulty();
    sign_event_builder_with_pow(builder, signer, difficulty).await
}

/// Sign an `EventBuilder` with optional NIP-13 Proof-of-Work mining.
/// Enforces `never_mine` kinds and `MAX_POW_DIFFICULTY = 40`.
pub async fn sign_event_builder_with_pow(
    builder: EventBuilder,
    signer: SignerType,
    requested_difficulty: u8,
) -> Result<Event, String> {
    let builder = crate::utils::nips::nip89::tag_event_builder(builder);
    let effective_pow = if requested_difficulty > 0 {
        let probe_pk = nostr::key::PublicKey::from_slice(&[1u8; 32]).expect("valid probe key");
        let kind = builder.clone().finalize_unsigned(probe_pk).kind;
        nostrblue_protocol::nip13_policy::clamp_difficulty(requested_difficulty, kind)
    } else {
        0
    };

    if effective_pow > 0 {
        let blue_signer = signer.as_nostr_signer();
        let pubkey = blue_signer.get_public_key().await?;
        let unsigned = builder.finalize_unsigned(pubkey);
        let mined = mine_unsigned_event(unsigned, effective_pow).await?;
        return blue_signer.sign_event(mined).await;
    }

    match signer {
        SignerType::Keys(keys) => builder
            .finalize(&keys)
            .map_err(|e| format!("Failed to sign event: {}", e)),
        #[cfg(target_family = "wasm")]
        SignerType::BrowserExtension(browser_signer) => builder
            .finalize_async(&*browser_signer)
            .await
            .map_err(|e| format!("Failed to sign event: {}", e)),
        SignerType::NostrConnect(remote_signer) => builder
            .finalize_async(&*remote_signer)
            .await
            .map_err(|e| format!("Failed to sign event: {}", e)),
        #[cfg(feature = "mobile_platform")]
        SignerType::AndroidSigner(android_signer) => builder
            .finalize_async(&*android_signer)
            .await
            .map_err(|e| format!("Failed to sign event: {}", e)),
    }
}
