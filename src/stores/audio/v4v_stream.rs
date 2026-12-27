//! Opt-in Audible-Gated V4V Streaming Sats engine (`sats/min`).
//!
//! Always starts **OFF** (`enabled: false`). Only accrues sats while:
//! 1. Explicitly enabled by the user
//! 2. An NWC wallet is connected
//! 3. Playback is actively playing, unmuted, `volume > 0`, and has no playback error
//! 4. The active track carries a Podcasting 2.0 `value_block`
//!
//! Registered in `src/stores/account_reset.rs` (`CLEARED_AT_LOGOUT`).

use crate::services::payments::rails::lightning_dispatch;
use crate::stores::music_player::MusicTrack;
use crate::stores::nwc_store;
use crate::utils::audio::v4v_payment::{self, BoostContext, RecipientPaymentOutcome};
use dioxus::prelude::*;

pub const STREAM_RATE_PRESETS: [u64; 6] = [1, 5, 10, 21, 50, 100];
/// Default per-session streaming spend cap in sats (prevents runaway drain).
pub const DEFAULT_SESSION_CAP_SATS: u64 = 1_000;
/// Base failure backoff duration in seconds (doubles per consecutive failure up to 600s).
const BASE_FAILURE_BACKOFF_SECS: u64 = 30;
const MAX_FAILURE_BACKOFF_SECS: u64 = 600;

#[derive(Clone, Debug, PartialEq, Store)]
pub struct V4vStreamState {
    /// Master opt-in switch (always defaults to `false`).
    pub enabled: bool,
    /// Streaming budget in sats per audible minute.
    pub sats_per_min: u64,
    /// Track ID owning `pending_msats` so fractional accrual never bleeds across tracks.
    pub active_track_id: Option<String>,
    /// Fractional accrued millisatoshis awaiting the next whole-sat flush.
    pub pending_msats: u64,
    /// Total sats streamed during this session.
    pub session_sats_streamed: u64,
    /// Configurable per-session spend cap in sats (`0` disables the cap).
    pub session_cap_sats: u64,
    /// Consecutive full-failure ticks for exponential backoff.
    pub consecutive_failures: u32,
    /// Earliest Unix timestamp (seconds) allowed for the next streaming flush.
    pub backoff_until_secs: u64,
    /// Most recent streaming status or error notice.
    pub last_status: Option<String>,
}

impl Default for V4vStreamState {
    fn default() -> Self {
        Self {
            enabled: false,
            sats_per_min: 10,
            active_track_id: None,
            pending_msats: 0,
            session_sats_streamed: 0,
            session_cap_sats: DEFAULT_SESSION_CAP_SATS,
            consecutive_failures: 0,
            backoff_until_secs: 0,
            last_status: None,
        }
    }
}

pub static V4V_STREAM: GlobalStore<V4vStreamState> = Global::new(V4vStreamState::default);

/// Pure audible gate check (unit-tested).
#[allow(clippy::too_many_arguments)]
pub fn should_accrue_stream_tick(
    enabled: bool,
    is_playing: bool,
    is_buffering: bool,
    has_progressed: bool,
    is_muted: bool,
    volume: f64,
    has_error: bool,
    has_value_block: bool,
    nwc_connected: bool,
) -> bool {
    enabled
        && is_playing
        && !is_buffering
        && has_progressed
        && !is_muted
        && volume > 0.0
        && !has_error
        && has_value_block
        && nwc_connected
}

/// Pure msat accumulator: returns `(whole_sats_ready_to_flush, remaining_msats)`.
pub fn accumulate_stream_msats(
    pending_msats: u64,
    elapsed_secs: u64,
    sats_per_min: u64,
    min_flush_sats: u64,
) -> (u64, u64) {
    if elapsed_secs == 0 || sats_per_min == 0 {
        return (0, pending_msats);
    }
    let added_msats = sats_per_min
        .saturating_mul(1000)
        .saturating_mul(elapsed_secs)
        / 60;
    let total_msats = pending_msats.saturating_add(added_msats);
    let whole_sats = total_msats / 1000;
    if whole_sats >= min_flush_sats.max(1) {
        let flushed_msats = whole_sats.saturating_mul(1000);
        (whole_sats, total_msats.saturating_sub(flushed_msats))
    } else {
        (0, total_msats)
    }
}

pub fn set_enabled(enabled: bool) {
    let mut state = V4V_STREAM.write();
    state.enabled = enabled;
    state.consecutive_failures = 0;
    state.backoff_until_secs = 0;
    if !enabled {
        state.pending_msats = 0;
        state.active_track_id = None;
    }
}

pub fn set_sats_per_min(sats_per_min: u64) {
    V4V_STREAM.write().sats_per_min = sats_per_min.clamp(1, 10_000);
}

#[allow(dead_code)]
pub fn set_session_cap_sats(cap_sats: u64) {
    V4V_STREAM.write().session_cap_sats = cap_sats.min(1_000_000);
}

/// Called periodically from the playback loop (e.g. every 15s) to accrue and
/// flush streaming sats when the user has explicitly opted in.
#[allow(clippy::too_many_arguments)]
pub async fn tick_audible_stream(
    track: &MusicTrack,
    elapsed_secs: u64,
    is_playing: bool,
    is_buffering: bool,
    has_progressed: bool,
    is_muted: bool,
    volume: f64,
    has_error: bool,
    current_time_secs: u64,
) {
    let session_gen = crate::stores::auth_store::session_generation();
    let now = crate::platform::timestamp::now_secs();
    let (
        enabled,
        sats_per_min,
        active_track_id,
        pending,
        streamed,
        session_cap,
        backoff_until,
    ) = {
        let state = V4V_STREAM.peek();
        (
            state.enabled,
            state.sats_per_min,
            state.active_track_id.clone(),
            state.pending_msats,
            state.session_sats_streamed,
            state.session_cap_sats,
            state.backoff_until_secs,
        )
    };
    let Some(ref value_block) = track.value_block else {
        return;
    };
    let has_v4v_rail = nwc_store::is_connected()
        || (value_block
            .recipients
            .iter()
            .any(|r| r.recipient_type.trim().eq_ignore_ascii_case("lnaddress"))
            && lightning_dispatch::has_any_ready_instant_rail(false));
    if !should_accrue_stream_tick(
        enabled,
        is_playing,
        is_buffering,
        has_progressed,
        is_muted,
        volume,
        has_error,
        !value_block.recipients.is_empty(),
        has_v4v_rail,
    ) {
        return;
    }
    if now < backoff_until {
        return;
    }
    if session_cap > 0 && streamed >= session_cap {
        if crate::stores::auth_store::session_current(session_gen) {
            V4V_STREAM.write().last_status = Some(format!(
                "Session streaming cap ({session_cap} sats) reached"
            ));
        }
        return;
    }

    // Scope fractional pending_msats strictly per track so switching tracks resets accrual.
    let effective_pending = if active_track_id.as_deref() == Some(track.id.as_str()) {
        pending
    } else {
        0
    };

    // Flush at least once a minute (or when `sats_per_min` whole sats are accrued).
    let min_flush = sats_per_min.max(1);
    let (mut flush_sats, remainder_msats) =
        accumulate_stream_msats(effective_pending, elapsed_secs, sats_per_min, min_flush);
    if session_cap > 0 {
        let remaining_cap = session_cap.saturating_sub(streamed);
        flush_sats = flush_sats.min(remaining_cap);
    }
    {
        let mut state = V4V_STREAM.write();
        state.active_track_id = Some(track.id.clone());
        state.pending_msats = remainder_msats;
    }
    if flush_sats == 0 {
        return;
    }

    let splits = v4v_payment::calculate_splits(value_block, flush_sats);
    let ctx = BoostContext {
        podcast_name: Some(track.artist.clone()),
        episode_name: Some(track.title.clone()),
        feed_guid: None,
        episode_guid: None,
        feed_url: None,
        sender_name: None,
        message: None,
        action: Some("stream".to_string()),
        timestamp_secs: Some(current_time_secs),
    };
    let mut paid_sats = 0u64;
    let mut attempted = 0usize;
    let mut uncertain_any = false;
    for split in &splits {
        if split.amount_sats == 0 {
            continue;
        }
        // Re-check session generation, opt-in flag, and NWC connection BEFORE every split
        // so logout, account switch, or user disable halts immediately mid-flight.
        let still_has_rail = nwc_store::is_connected()
            || !lightning_dispatch::ordered_ready_instant_rails(split.amount_sats, false)
                .is_empty();
        if !crate::stores::auth_store::session_current(session_gen)
            || !V4V_STREAM.peek().enabled
            || !still_has_rail
        {
            return;
        }
        attempted += 1;
        match v4v_payment::pay_recipient_via_nwc_verified(split, flush_sats, &ctx).await {
            RecipientPaymentOutcome::Paid => {
                paid_sats = paid_sats.saturating_add(split.amount_sats);
            }
            RecipientPaymentOutcome::Uncertain(msg) => {
                log::warn!("V4V stream split uncertain: {msg}");
                uncertain_any = true;
                break;
            }
            RecipientPaymentOutcome::Failed(e) => {
                log::warn!("V4V stream split failed: {e}");
            }
        }
    }
    // Never mutate state after an await if the user logged out or switched accounts.
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    let mut state = V4V_STREAM.write();
    if paid_sats > 0 {
        state.session_sats_streamed = state.session_sats_streamed.saturating_add(paid_sats);
        state.consecutive_failures = 0;
        state.backoff_until_secs = 0;
        state.last_status = Some(format!("Streamed {paid_sats} sats"));
    }
    if uncertain_any {
        // Pause streaming on ambiguous wallet settlement so we never double-charge.
        state.enabled = false;
        state.pending_msats = 0;
        state.last_status = Some(
            "Streaming paused: last NWC payment status was unconfirmed. Check your wallet before re-enabling."
                .to_string(),
        );
    } else if attempted > 0 && paid_sats == 0 {
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        let shift = state.consecutive_failures.saturating_sub(1).min(5);
        let delay = BASE_FAILURE_BACKOFF_SECS
            .saturating_mul(1u64 << shift)
            .min(MAX_FAILURE_BACKOFF_SECS);
        state.backoff_until_secs = crate::platform::timestamp::now_secs().saturating_add(delay);
        state.last_status = Some(format!(
            "Streaming payment failed; retrying in {delay}s"
        ));
    }
}

/// Reset streaming state on logout / account switch (always resets to OFF).
pub fn reset() {
    *V4V_STREAM.write() = V4vStreamState::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_streaming_is_strictly_off() {
        let state = V4vStreamState::default();
        assert!(!state.enabled);
    }

    #[test]
    fn audible_gate_blocks_muted_buffering_stalled_zero_volume_or_errored_playback() {
        assert!(should_accrue_stream_tick(true, true, false, true, false, 0.8, false, true, true));
        assert!(!should_accrue_stream_tick(false, true, false, true, false, 0.8, false, true, true));
        assert!(!should_accrue_stream_tick(true, false, false, true, false, 0.8, false, true, true));
        assert!(!should_accrue_stream_tick(true, true, true, true, false, 0.8, false, true, true));
        assert!(!should_accrue_stream_tick(true, true, false, false, false, 0.8, false, true, true));
        assert!(!should_accrue_stream_tick(true, true, false, true, true, 0.8, false, true, true));
        assert!(!should_accrue_stream_tick(true, true, false, true, false, 0.0, false, true, true));
        assert!(!should_accrue_stream_tick(true, true, false, true, false, 0.8, true, true, true));
        assert!(!should_accrue_stream_tick(true, true, false, true, false, 0.8, false, false, true));
        assert!(!should_accrue_stream_tick(true, true, false, true, false, 0.8, false, true, false));
    }

    #[test]
    fn accumulator_flushes_at_minute_threshold() {
        let (s1, rem1) = accumulate_stream_msats(0, 30, 10, 10);
        assert_eq!(s1, 0);
        assert_eq!(rem1, 5_000);
        let (s2, rem2) = accumulate_stream_msats(rem1, 30, 10, 10);
        assert_eq!(s2, 10);
        assert_eq!(rem2, 0);
    }
}
