use crate::services::nests_audio::reconnect::{self, NestConfig};
use crate::services::nests_audio::{AudioCapabilities, AudioDeviceInfo};
use crate::stores::social::nest_room_store::NestRoomStateStoreExt;
use dioxus::prelude::ReadableExt;

/// Join a nest room's audio session.
///
/// `publish` controls whether the JWT is minted with publish scope (speaker)
/// or subscribe-only scope (listener). Speakers call this with `publish=true`
/// after the host flips their role on the 30312; listeners call it with
/// `publish=false`. The JWT's `put` claim is populated only when `publish=true`
/// (verified at `moq-auth/src/index.ts:188-197`).
pub async fn join_room(
    publisher_id: &str,
    auth_url: &str,
    relay_url: &str,
    namespace: &str,
    my_pubkey: &str,
    publish: bool,
) -> Result<(), String> {
    if !nostrblue_protocol::validation::is_public_media_url(auth_url) {
        return Err(
            "Nest auth service URL must be a public https:// endpoint.".to_string(),
        );
    }
    if !nostrblue_protocol::validation::is_public_media_url(relay_url) {
        return Err(
            "Nest MoQ relay URL must be a public https:// endpoint.".to_string(),
        );
    }
    if crate::platform::http::is_full_proxy_active() {
        return Err(
            "Nests live audio uses direct UDP/WebTransport which bypasses your SOCKS5/Tor proxy and would expose your IP address. Disable the proxy to join audio rooms."
                .to_string(),
        );
    }
    let jwt = crate::services::nests_audio::authenticate_with_nest(auth_url, namespace, publish)
        .await?;
    crate::services::nests_audio::js_init(publisher_id).await?;
    crate::services::nests_audio::js_connect(
        publisher_id,
        auth_url,
        relay_url,
        namespace,
        &jwt,
        my_pubkey,
    )
    .await?;
    // Track for reconnect support (Phase 2.1).
    reconnect::track_join(
        publisher_id,
        NestConfig {
            auth_url: auth_url.to_string(),
            relay_url: relay_url.to_string(),
            namespace: namespace.to_string(),
            my_pubkey: my_pubkey.to_string(),
        },
        publish,
    );
    Ok(())
}

pub async fn join_room_with_retry(
    publisher_id: &str,
    auth_url: &str,
    relay_url: &str,
    namespace: &str,
    my_pubkey: &str,
    publish: bool,
    max_retries: u32,
) -> Result<(), String> {
    if !nostrblue_protocol::validation::is_public_media_url(auth_url) {
        return Err(
            "Nest auth service URL must be a public https:// endpoint.".to_string(),
        );
    }
    if !nostrblue_protocol::validation::is_public_media_url(relay_url) {
        return Err(
            "Nest MoQ relay URL must be a public https:// endpoint.".to_string(),
        );
    }
    let mut last_error = String::new();
    for attempt in 0..max_retries {
        if attempt > 0 {
            let delay_ms: u32 = (1000u64 * 2u64.pow(attempt)).min(30_000) as u32;
            crate::platform::timer::sleep_ms(delay_ms).await;
        }
        match join_room(publisher_id, auth_url, relay_url, namespace, my_pubkey, publish).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_error = e;
                let _ = crate::services::nests_audio::js_disconnect(publisher_id).await;
            }
        }
    }
    Err(last_error)
}

pub async fn subscribe_to_participant(publisher_id: &str, pubkey: &str) -> Result<(), String> {
    crate::services::nests_audio::js_subscribe_audio(publisher_id, pubkey).await?;
    reconnect::track_subscribe(publisher_id, pubkey);
    Ok(())
}

pub async fn unsubscribe_from_participant(publisher_id: &str, pubkey: &str) -> Result<(), String> {
    crate::services::nests_audio::js_unsubscribe_audio(publisher_id, pubkey).await?;
    reconnect::track_unsubscribe(publisher_id, pubkey);
    Ok(())
}

/// Start publishing local microphone audio. Requires that `join_room` was
/// called with `publish=true` (otherwise the relay will reject writes per the
/// JWT's `put` claim — verified at `moq-auth/src/index.ts:188-197`).
pub async fn start_publishing(publisher_id: &str) -> Result<(), String> {
    crate::services::nests_audio::js_publish_audio(publisher_id).await
}

pub async fn mute(publisher_id: &str) -> Result<(), String> {
    crate::services::nests_audio::js_mute(publisher_id).await
}

pub async fn unmute(publisher_id: &str) -> Result<(), String> {
    crate::services::nests_audio::js_unmute(publisher_id).await
}

pub async fn leave_room(publisher_id: &str) -> Result<(), String> {
    let result = crate::services::nests_audio::js_disconnect(publisher_id).await;
    reconnect::clear(publisher_id);
    result
}

/// Read the local mic peak level (0.0–1.0). Used by Phase 1.5's energy-gated
/// speaking ring (100ms poll). On desktop, reads from the encoding thread's
/// shared AtomicU32; on web, calls `moq-nest.js`'s `getMicLevel`.
pub async fn get_mic_level(publisher_id: &str) -> f32 {
    crate::services::nests_audio::js_get_mic_level(publisher_id).await
}

/// Phase 4.1: Poll the MoQ ANNOUNCE stream for real-time participant
/// discovery. Returns pubkeys of speakers currently announced on the relay.
/// Called every 3s from `nest_viewer.rs` to reconcile with Nostr presence.
pub async fn poll_announced_participants(publisher_id: &str) -> Vec<String> {
    crate::services::nests_audio::js_poll_announced_participants(publisher_id).await
}

/// Set per-speaker volume (0.0–2.0). Applies a GainNode/mixer multiplier to
/// one speaker without affecting the rest ("local hush").
pub async fn set_local_hush(
    publisher_id: &str,
    participant_pubkey: &str,
    volume: f32,
) -> Result<(), String> {
    crate::services::nests_audio::js_set_volume(publisher_id, participant_pubkey, volume).await
}

/// Set master playback volume (0.0–1.5) for all remote speakers.
pub async fn set_master_volume(publisher_id: &str, volume: f32) -> Result<(), String> {
    crate::services::nests_audio::js_set_master_volume(publisher_id, volume).await
}

/// Mute/unmute all incoming speaker audio locally (deafen).
pub async fn set_deafened(publisher_id: &str, deafened: bool) -> Result<(), String> {
    crate::services::nests_audio::js_set_deafened(publisher_id, deafened).await
}

/// Enumerate available microphone input devices.
pub async fn list_input_devices() -> Vec<AudioDeviceInfo> {
    crate::services::nests_audio::js_list_input_devices().await
}

/// Switch the active microphone input device (`None` = system default).
pub async fn set_input_device(
    publisher_id: &str,
    device_id: Option<&str>,
) -> Result<(), String> {
    crate::services::nests_audio::js_set_input_device(publisher_id, device_id).await
}

/// Read all remote speakers' last decoded audio frame timestamps (epoch ms).
pub async fn get_all_last_frame_ms(publisher_id: &str) -> std::collections::HashMap<String, f64> {
    crate::services::nests_audio::js_get_all_last_frame_ms(publisher_id).await
}

/// Check WebCodecs / capture audio capabilities on the current runtime.
pub async fn check_audio_capabilities() -> AudioCapabilities {
    crate::services::nests_audio::js_check_audio_capabilities().await
}

/// Batch-poll all subscribed participant audio levels for remote
/// speaking detection. Returns `{pubkey: peak_level}` map. Called every 100ms
/// from the level poll task.
pub async fn get_all_participant_levels(
    publisher_id: &str,
) -> std::collections::HashMap<String, f32> {
    crate::services::nests_audio::js_get_all_participant_levels(publisher_id).await
}

/// Consume and return whether the native MoQ bridge's proactive 540s JWT
/// refresh deadline has elapsed since connect.
#[cfg(feature = "native_audio")]
pub fn take_jwt_refresh_due(publisher_id: &str) -> bool {
    crate::services::nests_audio::take_jwt_refresh_due(publisher_id)
}

/// Consume and return whether the native MoQ bridge's audio-cliff detector or
/// handover signal requested a reconnect.
#[cfg(feature = "native_audio")]
pub fn take_reconnect_requested(publisher_id: &str) -> bool {
    crate::services::nests_audio::take_reconnect_requested(publisher_id)
}

/// Signal an immediate native MoQ bridge reconnect (e.g., on network handover).
#[cfg(feature = "native_audio")]
pub fn request_handover_reconnect(publisher_id: &str) {
    crate::services::nests_audio::request_handover_reconnect(publisher_id);
}

pub async fn publish_presence(
    room_coordinate: &str,
    muted: bool,
    publishing: bool,
    hand_raised: bool,
    onstage: bool,
) -> Result<(), String> {
    let signer = crate::stores::signer::get_signer()
        .ok_or_else(|| "No signer available".to_string())?;
    let room_relays = crate::stores::social::nest_room_store::NEST_ROOM
        .resolve()
        .room_relays()
        .peek()
        .clone();
    publish_presence_with_signer(
        room_coordinate,
        muted,
        publishing,
        hand_raised,
        onstage,
        signer,
        room_relays,
    )
    .await
}

/// [`publish_presence`] with the signer and relays passed in as values, so callers
/// that snapshot their inputs up front (see [`publish_presence_goodbye`]) never
/// have to read GlobalSignals from inside a detached/root-scoped task.
async fn publish_presence_with_signer(
    room_coordinate: &str,
    muted: bool,
    publishing: bool,
    hand_raised: bool,
    onstage: bool,
    signer: crate::stores::signer::SignerType,
    room_relays: Vec<String>,
) -> Result<(), String> {
    let tags = crate::utils::nips::nip53::build_room_presence_tags(
        room_coordinate, hand_raised, muted, publishing, onstage,
    );
    let builder = nostr::event::EventBuilder::new(nostr::event::Kind::Custom(10312), "").tags(tags);
    let event =
        crate::stores::publish_queue::signing::sign_event_builder_with_signer(builder, signer)
            .await?;
    crate::stores::publish_queue::enqueue_to_relays_and_outbox(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("nest-presence".to_string()),
        &room_relays,
    )
    .await;
    Ok(())
}

/// Fire-and-forget final presence when truly leaving a room: a kind 10312
/// with `publishing=0, onstage=0, hand=0`. Without it, other clients keep
/// showing the departed speaker until the presence goes stale (up to the
/// 6–10 min freshness windows).
///
/// Every input is snapshotted HERE, synchronously, inside the Dioxus
/// runtime: `NEST_ROOM` and `CURRENT_SIGNER` are GlobalSignals, and reading
/// one outside a runtime panics. The task receives plain values only.
pub fn publish_presence_goodbye(room_coordinate: &str) {
    if !*crate::stores::social::nest_room_store::NEST_ROOM
        .resolve()
        .is_joined()
        .peek()
    {
        return;
    }
    let Some(signer) = crate::stores::signer::get_signer() else {
        return;
    };
    let room_relays = crate::stores::social::nest_room_store::NEST_ROOM
        .resolve()
        .room_relays()
        .peek()
        .clone();
    let coord = room_coordinate.to_string();
    crate::platform::spawn::spawn_forever_catch_unwind("nest_presence_goodbye", async move {
        if let Err(e) =
            publish_presence_with_signer(&coord, false, false, false, false, signer, room_relays)
                .await
        {
            // EGG-04 rule 4: the goodbye is a non-publisher event — `muted`
            // is only meaningful for speakers with an open broadcast, so
            // emit `muted=0` alongside `publishing=0, onstage=0, hand=0`.
            log::debug!("Presence goodbye failed: {e}");
        }
    });
}
