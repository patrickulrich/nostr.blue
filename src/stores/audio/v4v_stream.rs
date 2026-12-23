//! Opt-in Audible-Gated V4V Streaming Sats engine (`sats/min`).
//!
//! Always starts **OFF** (`enabled: false`). Only accrues sats while:
//! 1. Explicitly enabled by the user
//! 2. An NWC wallet is connected
//! 3. Playback is actively playing, unmuted, `volume > 0`, and has no playback error
//! 4. The active track carries a Podcasting 2.0 `value_block`
//!
//! Registered in `src/stores/account_reset.rs` (`CLEARED_AT_LOGOUT`).

use crate::stores::music_player::MusicTrack;
use crate::stores::nwc_store;
use crate::utils::audio::v4v_payment::{self, BoostContext, RecipientPaymentOutcome};
use dioxus::prelude::*;

pub const STREAM_RATE_PRESETS: [u64; 6] = [1, 5, 10, 21, 50, 100];

#[derive(Clone, Debug, PartialEq, Store)]
pub struct V4vStreamState {
    /// Master opt-in switch (always defaults to `false`).
    pub enabled: bool,
    /// Streaming budget in sats per audible minute.
    pub sats_per_min: u64,
    /// Fractional accrued millisatoshis awaiting the next whole-sat flush.
    pub pending_msats: u64,
    /// Total sats streamed during this session.
    pub session_sats_streamed: u64,
    /// Most recent streaming status or error notice.
    pub last_status: Option<String>,
}

impl Default for V4vStreamState {
    fn default() -> Self {
        Self {
            enabled: false,
            sats_per_min: 10,
            pending_msats: 0,
            session_sats_streamed: 0,
            last_status: None,
        }
    }
}

pub static V4V_STREAM: GlobalStore<V4vStreamState> = Global::new(V4vStreamState::default);

/// Pure audible gate check (unit-tested).
pub fn should_accrue_stream_tick(
    enabled: bool,
    is_playing: bool,
    is_muted: bool,
    volume: f64,
    has_error: bool,
    has_value_block: bool,
    nwc_connected: bool,
) -> bool {
    enabled
        && is_playing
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
    if !enabled {
        state.pending_msats = 0;
    }
}

pub fn set_sats_per_min(sats_per_min: u64) {
    V4V_STREAM.write().sats_per_min = sats_per_min.clamp(1, 10_000);
}

/// Called periodically from the playback loop (e.g. every 15s) to accrue and
/// flush streaming sats when the user has explicitly opted in.
pub async fn tick_audible_stream(
    track: &MusicTrack,
    elapsed_secs: u64,
    is_playing: bool,
    is_muted: bool,
    volume: f64,
    has_error: bool,
    current_time_secs: u64,
) {
    let (enabled, sats_per_min, pending) = {
        let state = V4V_STREAM.peek();
        (state.enabled, state.sats_per_min, state.pending_msats)
    };
    let Some(ref value_block) = track.value_block else {
        return;
    };
    if !should_accrue_stream_tick(
        enabled,
        is_playing,
        is_muted,
        volume,
        has_error,
        !value_block.recipients.is_empty(),
        nwc_store::is_connected(),
    ) {
        return;
    }

    // Flush at least once a minute (or when `sats_per_min` whole sats are accrued).
    let min_flush = sats_per_min.max(1);
    let (flush_sats, remainder_msats) =
        accumulate_stream_msats(pending, elapsed_secs, sats_per_min, min_flush);
    V4V_STREAM.write().pending_msats = remainder_msats;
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
    for split in &splits {
        if split.amount_sats == 0 {
            continue;
        }
        if matches!(
            v4v_payment::pay_recipient_via_nwc_verified(split, flush_sats, &ctx).await,
            RecipientPaymentOutcome::Paid
        ) {
            paid_sats = paid_sats.saturating_add(split.amount_sats);
        }
    }
    if paid_sats > 0 {
        let mut state = V4V_STREAM.write();
        state.session_sats_streamed = state.session_sats_streamed.saturating_add(paid_sats);
        state.last_status = Some(format!("Streamed {paid_sats} sats"));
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
    fn audible_gate_blocks_muted_zero_volume_or_errored_playback() {
        assert!(should_accrue_stream_tick(true, true, false, 0.8, false, true, true));
        assert!(!should_accrue_stream_tick(false, true, false, 0.8, false, true, true));
        assert!(!should_accrue_stream_tick(true, false, false, 0.8, false, true, true));
        assert!(!should_accrue_stream_tick(true, true, true, 0.8, false, true, true));
        assert!(!should_accrue_stream_tick(true, true, false, 0.0, false, true, true));
        assert!(!should_accrue_stream_tick(true, true, false, 0.8, true, true, true));
        assert!(!should_accrue_stream_tick(true, true, false, 0.8, false, false, true));
        assert!(!should_accrue_stream_tick(true, true, false, 0.8, false, true, false));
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
