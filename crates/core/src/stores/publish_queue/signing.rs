use crate::stores::signer::SignerType;
use nostr::event::{Event, EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, UnsignedEvent};
use nostr::key::PublicKey;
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

/// Reset the in-memory default NIP-13 PoW difficulty to `0` (`P2-07`).
/// Called on logout / account switch alongside deleting `nostr_blue_pow_difficulty`.
pub fn reset_default_pow_difficulty() {
    DEFAULT_POW_DIFFICULTY.store(0, Ordering::Relaxed);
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
            let started = universal_time::Instant::now();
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
                    last_ts_refresh = universal_time::Instant::now();
                }
            }
        })
        .await
        .map_err(|e| format!("PoW worker join failed: {e}"))?
    }
    #[cfg(target_arch = "wasm32")]
    {
        let started = universal_time::Instant::now();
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
                last_ts_refresh = universal_time::Instant::now();
            }
            crate::platform::timer::sleep_ms(0).await;
        }
    }
}

pub async fn sign_event_builder(builder: EventBuilder) -> Result<Event, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let expected_pubkey = crate::stores::auth_store::get_pubkey()
        .and_then(|pk| PublicKey::parse(&pk).ok());
    sign_event_builder_for_session(builder, expected_pubkey, Some(session_gen)).await
}

/// Sign `builder` with the currently attached signer while asserting both the
/// active session generation and expected signing pubkey across async awaits.
///
/// Calls `get_public_key()` at most once (avoiding double NIP-07/46/55 RPCs)
/// and refuses to call `sign_event` if the account switched mid-flight.
pub async fn sign_event_builder_for_session(
    builder: EventBuilder,
    expected_pubkey: Option<PublicKey>,
    session_gen: Option<u64>,
) -> Result<Event, String> {
    if let Some(expected_gen) = session_gen
        && !crate::stores::auth_store::session_current(expected_gen)
    {
        return Err("Session changed before signing event".to_string());
    }
    let signer =
        crate::stores::signer::get_signer().ok_or_else(|| "No signer available".to_string())?;
    let difficulty = default_pow_difficulty();
    sign_event_builder_inner(builder, signer, difficulty, expected_pubkey, session_gen).await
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
    sign_event_builder_inner(builder, signer, requested_difficulty, None, None).await
}

async fn sign_event_builder_inner(
    builder: EventBuilder,
    signer: SignerType,
    requested_difficulty: u8,
    expected_pubkey: Option<PublicKey>,
    session_gen: Option<u64>,
) -> Result<Event, String> {
    let builder = crate::utils::nips::nip89::tag_event_builder(builder);
    let effective_pow = if requested_difficulty > 0 {
        nostrblue_protocol::nip13_policy::clamp_difficulty(requested_difficulty, builder.kind)
    } else {
        0
    };

    // Fast path for local keys when no PoW mining is requested.
    if effective_pow == 0
        && let SignerType::Keys(ref keys) = signer
    {
        if let Some(expected) = expected_pubkey
            && keys.public_key() != expected
        {
            return Err("Active signer pubkey mismatch".to_string());
        }
        if let Some(expected_gen) = session_gen
            && !crate::stores::auth_store::session_current(expected_gen)
        {
            return Err("Session changed before signing event".to_string());
        }
        return builder
            .finalize(keys)
            .map_err(|e| format!("Failed to sign event: {}", e));
    }

    let blue_signer = signer.as_nostr_signer();
    let pubkey = blue_signer.get_public_key().await?;
    if let Some(expected) = expected_pubkey
        && pubkey != expected
    {
        return Err("Active signer pubkey mismatch".to_string());
    }
    let unsigned = builder.finalize_unsigned(pubkey);
    let unsigned = if effective_pow > 0 {
        mine_unsigned_event(unsigned, effective_pow).await?
    } else {
        unsigned
    };
    if let Some(expected_gen) = session_gen
        && !crate::stores::auth_store::session_current(expected_gen)
    {
        return Err("Session changed before signing event".to_string());
    }
    let signed = blue_signer.sign_event(unsigned).await?;
    if let Some(expected_gen) = session_gen
        && !crate::stores::auth_store::session_current(expected_gen)
    {
        return Err("Session changed while signing event".to_string());
    }
    if signed.pubkey != pubkey || signed.verify().is_err() {
        return Err("Signed event failed pubkey or signature verification".to_string());
    }
    Ok(signed)
}
