//! Unified 3-mode short-form vertical video player (`VertsPlayer`):
//! - **Mode A (Main Verts Feed, `/videos/verts`)**: Integrated frosted top chrome
//!   with Feed Switcher (`Following` with `kind 16` reposts, `Discover`, NIP-51
//!   Followed Hashtags, People Lists, Video Lists, Favorite Relays), 1-tap
//!   `WotTogglePill`, default-ON toggleable Unseen-First ordering, adaptive
//!   resource-bounded lookahead prefetch, Playback Settings pill, and Mute.
//! - **Mode B (Contextual Playlist Handoff)**: 0ms launch from `/videos` Shorts,
//!   `/profile` Verts tab, `#hashtag`, or `Kind 30005` Video List via `VERTS_PLAYLIST_HANDOFF`.
//! - **Mode C (Individual Short Permalink — `ShortDetailView`)**: Anchor pinned at
//!   index 0 (never overwritten/reordered), desktop 2-pane layout open by default,
//!   mobile `Sheet`, and lazy Up-Next continuation on swipe.

mod action_rail;
pub(crate) mod bridge;
mod context_menu;
mod metadata_overlay;
mod modals;
mod scrubber;
mod side_panel;
mod stage;
mod subtitle_pill;
mod top_chrome;
mod top_comment_overlay;

use self::action_rail::VertsActionRail;
use self::bridge::{
    dispose_stage_bridge, ensure_verts_stage_script, next_stage_instance_id, open_stage_bridge,
    StageCaptionCue, StageCmd, StageEvent,
};
#[cfg(feature = "web")]
use self::bridge::WebPrefetchJob;
use self::context_menu::VertsContextMenu;
use self::metadata_overlay::VertsMetadataOverlay;
use self::modals::VertsModals;
use self::scrubber::VertsScrubber;
use self::side_panel::{SidePanelTab, VertsSidePanelBody};
use self::stage::{VertsSlotRender, VertsSlotStage};
use self::subtitle_pill::VertsSubtitlePill;
use self::top_chrome::VertsTopChrome;
use self::top_comment_overlay::VertsTopCommentOverlay;
use super::loaders::{
    load_single_video_up_next, load_verts_window_deep, VertsLoadResult, VertsWindow,
    VERTS_WINDOW_LIMIT,
};
use crate::components::icons::{
    AlertTriangleIcon, ChevronDownIcon, ChevronUpIcon, EyeOffIcon, HeartIcon, PauseIcon, PlayIcon,
    RefreshIcon, SpinnerIcon, VideoIcon, VolumeIcon, VolumeXIcon, XIcon,
};
use crate::components::video::playback_surface::VertsStageSurfaceContext;
use crate::components::video::{video_toggle_fullscreen, VideoPreloadMode};
use crate::components::{Sheet, SheetContent, SheetSide};
use crate::hooks::{
    use_author_metadata, use_follow_action, use_mute_block_cache, use_stale_guard, use_user_lists,
};
use crate::lifecycle::{engagement_port, VideoFeedCacheScope};
use crate::platform::timer::sleep_ms;
use crate::platform::timestamp::now_millis;
use crate::stores::social::wot_store;
use crate::stores::ui::back_navigation::{VERTS_OVERLAY_OPEN, VIDEO_CUSTOM_HEADER_ACTIVE};
use crate::stores::ui::settings_store::{
    update_video_settings, SensitiveContentPolicy, VertsPrefetchMode, SETTINGS,
};
use crate::stores::verts_prefetch;
#[cfg(feature = "native")]
use crate::stores::verts_prefetch::PrefetchTarget;
use crate::stores::video_store::{
    clear_seen_verts, fetch_user_video_lists, fetch_video_curation_set_by_coord,
    fetch_video_interaction_summary, flush_seen_verts, load_verts_resume_events, mark_vert_seen,
    partition_unseen_first, save_verts_resume_window, set_verts_edit_draft, splice_fresh_verts,
    video_identity_key, VertsFeedItem, VertsPlaylistHandoff, VertsSessionSource, VideoCurationSet,
    VideoInteractionSummary, VIDEO_OPEN_FEED_WOT_ONLY,
};
use crate::stores::{auth_store, bookmarks, nostr_client};
use crate::utils::format::truncate_pubkey;
use crate::utils::nips::nip19_urls::video_route_id;
use crate::utils::pagination::{
    is_likely_future, is_likely_future_secs, safe_cursor_from_timestamps,
};
use crate::utils::video_kinds::{
    dedupe_video_events, is_vertical_video, parse_video_event_with_bandwidth, parse_webvtt_cues,
    BandwidthTier, CaptionTrack, ParsedVideo, PlaybackPreference, PointerScrollPager,
    VideoAudioRef,
};
use dioxus::prelude::*;
use lru::LruCache;
use nostr_sdk::prelude::{
    Coordinate, Event, EventDeletionRequest, EventId, IntoEventBuilder, Kind, Tag,
};
use nostrblue_protocol::close_friends::CLOSE_FRIENDS_D_TAG;
use nostrblue_protocol::list_kinds::{INTEREST_LIST, INTEREST_SET};
use nostrblue_protocol::CompactSortExt;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::rc::Rc;

const AUTO_ADVANCE_BUDGET: u32 = 10;
const DOUBLE_TAP_WINDOW_MS: u64 = 260;
const PARSED_VIDEO_CACHE_CAP: usize = 96;
const PROACTIVE_LOAD_MORE_REMAINING: usize = 12;
const RAPID_SWIPE_THRESHOLD_MS: u64 = 450;
const RAPID_SWIPE_SETTLE_MS: u32 = 220;
const PAUSE_BADGE_DEBOUNCE_MS: u32 = 300;
const SEEN_PLAYBACK_THRESHOLD_MS: u32 = 1_500;
const SEEN_FLUSH_DEBOUNCE_MS: u32 = 2_000;
const RESUME_SAVE_DEBOUNCE_MS: u32 = 600;
const MAX_CONSECUTIVE_BROKEN_SKIPS: u32 = 3;
const CAPTION_FETCH_MAX_BYTES: usize = 512 * 1024;
const SPEED_STEPS_PCT: [u16; 6] = [50, 75, 100, 125, 150, 200];

fn resume_source_key(source: &VertsSessionSource) -> Option<&'static str> {
    match source {
        VertsSessionSource::Following => Some("following"),
        VertsSessionSource::Discover => Some("discover"),
        _ => None,
    }
}

fn source_supports_unseen_first(source: &VertsSessionSource) -> bool {
    !matches!(source, VertsSessionSource::VideoList { .. })
}

fn speed_pct_to_rate(pct: u16) -> f64 {
    match pct {
        0..=62 => 0.5,
        63..=87 => 0.75,
        88..=112 => 1.0,
        113..=137 => 1.25,
        138..=175 => 1.5,
        _ => 2.0,
    }
}

fn format_speed_short(pct: u16) -> &'static str {
    match pct {
        50 => "0.5×",
        75 => "0.75×",
        125 => "1.25×",
        150 => "1.5×",
        200 => "2×",
        _ => "1×",
    }
}

fn stage_frame_class(dims: Option<(u32, u32)>) -> &'static str {
    let Some((w, h)) = dims else {
        return "relative w-full h-full lg:h-[calc(100%-2rem)] lg:aspect-[9/16] lg:w-auto lg:max-w-[calc(100%-7rem)] lg:rounded-2xl lg:ring-1 lg:ring-white/10 overflow-hidden bg-black shadow-2xl";
    };
    if w == 0 || h == 0 {
        return "relative w-full h-full lg:h-[calc(100%-2rem)] lg:aspect-[9/16] lg:w-auto lg:max-w-[calc(100%-7rem)] lg:rounded-2xl lg:ring-1 lg:ring-white/10 overflow-hidden bg-black shadow-2xl";
    }
    let ratio = w as f64 / h as f64;
    if ratio < 0.85 {
        "relative w-full h-full lg:h-[calc(100%-2rem)] lg:aspect-[9/16] lg:w-auto lg:max-w-[calc(100%-7rem)] lg:rounded-2xl lg:ring-1 lg:ring-white/10 overflow-hidden bg-black shadow-2xl"
    } else if ratio <= 1.15 {
        "relative w-full h-full lg:h-[calc(100%-4rem)] lg:aspect-square lg:w-auto lg:max-w-[calc(100%-7rem)] lg:rounded-2xl lg:ring-1 lg:ring-white/10 overflow-hidden bg-black shadow-2xl"
    } else {
        "relative w-full h-full lg:w-[min(820px,calc(100%-7.5rem))] lg:aspect-video lg:h-auto lg:max-h-[calc(100%-4rem)] lg:rounded-2xl lg:ring-1 lg:ring-white/10 overflow-hidden bg-black shadow-2xl"
    }
}

async fn load_webvtt_cues_from_tracks(tracks: &[CaptionTrack]) -> Vec<StageCaptionCue> {
    let Some(track) = tracks.first() else {
        return Vec::new();
    };
    let raw = if let Some(ref inline) = track.inline_content {
        inline.clone()
    } else if !track.url.is_empty() {
        match crate::platform::http::http_client() {
            Ok(client) => match client.get(&track.url).send().await {
                Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                    Ok(bytes) if bytes.len() <= CAPTION_FETCH_MAX_BYTES => {
                        String::from_utf8_lossy(&bytes).into_owned()
                    }
                    _ => String::new(),
                },
                _ => String::new(),
            },
            Err(_) => String::new(),
        }
    } else {
        String::new()
    };
    if raw.trim().is_empty() {
        return Vec::new();
    }
    parse_webvtt_cues(&raw)
        .into_iter()
        .map(|c| StageCaptionCue {
            start: c.start_secs,
            end: c.end_secs,
            text: c.text,
        })
        .collect()
}

#[derive(Clone, PartialEq)]
#[allow(dead_code)] // Fields participate in PartialEq change detection for use_reactive
struct StageSyncKey {
    bridge_ready: bool,
    active_dom_id: String,
    prev_dom_id: String,
    next_dom_id: String,
    active_is_hls: bool,
    prev_is_hls: bool,
    next_is_hls: bool,
    active_override_url: Option<String>,
    stage_remount_count: u64,
    active_should_play: bool,
    modal_blocks_playback: bool,
    at_top: bool,
    at_bottom: bool,
}

#[derive(Props, Clone, PartialEq)]
pub(crate) struct VertsPlayerProps {
    /// Optional 0ms handoff playlist seeded by `/videos`, `/profile`, or `VideoListViewer`.
    #[props(default)]
    pub handoff: Option<VertsPlaylistHandoff>,
    /// Optional anchored event for Mode C (Individual Short Permalink / `ShortDetailView`).
    #[props(default)]
    pub single_event: Option<Event>,
    /// Whether desktop (`>= 1024px`) opens the right Comments/Details side panel by default.
    #[props(default = false)]
    pub open_panel_by_default_on_desktop: bool,
    /// Optional explicit fallback route when browser history has no prior entry.
    #[props(default)]
    pub fallback_back_route: Option<NavigationTarget>,
}

#[component]
pub(crate) fn VertsPlayer(props: VertsPlayerProps) -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let video_prefs = SETTINGS.read().video.clone();
    let cw_policy = SETTINGS.read().effective_sensitive_content_policy();

    let stage_instance_id = use_hook(next_stage_instance_id);
    let stage_container_id = format!("{stage_instance_id}-stage");
    let parsed_cache = use_hook(|| {
        Rc::new(RefCell::new(
            LruCache::<(EventId, BandwidthTier), Rc<ParsedVideo>>::new(
                NonZeroUsize::new(PARSED_VIDEO_CACHE_CAP).expect("non-zero cap"),
            ),
        ))
    });

    // Suppress mobile shell header while full-bleed VertsPlayer is mounted.
    use_effect(move || {
        *VIDEO_CUSTOM_HEADER_ACTIVE.write() = true;
    });
    let drop_instance_id = stage_instance_id.clone();
    use_drop(move || {
        if dioxus::core::Runtime::try_current().is_some() {
            if let Ok(mut w) = VIDEO_CUSTOM_HEADER_ACTIVE.resolve().try_write() {
                *w = false;
            }
            if let Ok(mut w) = VERTS_OVERLAY_OPEN.resolve().try_write() {
                *w = false;
            }
        }
        crate::platform::wake_lock::release_sync();
        verts_prefetch::cancel_in_flight_prefetch();
        verts_prefetch::clear_ephemeral_blob_overrides();
        flush_seen_verts();
        if dioxus::core::try_consume_context::<std::rc::Rc<dyn dioxus::document::Document>>()
            .is_some()
        {
            dispose_stage_bridge(&drop_instance_id);
        }
    });

    // Determine initial source, events, index, and back route across Modes A, B, and C.
    let is_single_mode = props.single_event.is_some();
    let initial_source = if let Some(ref ev) = props.single_event {
        VertsSessionSource::SingleVideo {
            anchor_id: ev.id.to_hex(),
        }
    } else if let Some(ref ho) = props.handoff {
        ho.source.clone()
    } else if !video_prefs.verts_default_source.is_empty() {
        match video_prefs.verts_default_source.as_str() {
            "following" if is_authenticated => VertsSessionSource::Following,
            _ => VertsSessionSource::Discover,
        }
    } else if is_authenticated {
        VertsSessionSource::Following
    } else {
        VertsSessionSource::Discover
    };

    let initial_items: Vec<VertsFeedItem> = if let Some(ref ev) = props.single_event {
        vec![VertsFeedItem::original(ev.clone())]
    } else if let Some(ref ho) = props.handoff {
        ho.events
            .iter()
            .cloned()
            .map(VertsFeedItem::original)
            .collect()
    } else {
        Vec::new()
    };
    let initial_idx = props
        .handoff
        .as_ref()
        .map(|h| h.initial_index.min(initial_items.len().saturating_sub(1)))
        .unwrap_or(0);
    let initial_has_more = if is_single_mode {
        true
    } else if let Some(ref ho) = props.handoff {
        ho.has_more
    } else {
        true
    };
    let initial_oldest = props.handoff.as_ref().and_then(|h| h.oldest_timestamp);
    let seeded_from_handoff = props.handoff.is_some() && !initial_items.is_empty();
    let back_route = props
        .handoff
        .as_ref()
        .and_then(|h| h.back_route.clone())
        .or_else(|| props.fallback_back_route.clone());

    let mut source: Signal<VertsSessionSource> = use_signal(move || initial_source);
    let mut items: Signal<Rc<Vec<VertsFeedItem>>> = use_signal(move || Rc::new(initial_items));
    let mut current_index: Signal<usize> = use_signal(move || initial_idx);
    let mut loading = use_signal(move || !is_single_mode && !seeded_from_handoff);
    let mut loading_more = use_signal(|| false);
    let mut has_more = use_signal(move || initial_has_more);
    let mut oldest_timestamp: Signal<Option<u64>> = use_signal(move || initial_oldest);
    let mut load_error: Signal<Option<String>> = use_signal(|| None);
    let mut empty_message: Signal<Option<String>> = use_signal(|| None);
    let mut skip_initial_fetch = use_signal(move || seeded_from_handoff || is_single_mode);
    let mut up_next_loaded = use_signal(|| false);
    let mut manual_refresh_count = use_signal(|| 0u64);

    // Unseen-First & Seen tracking state
    let mut unseen_first = use_signal(move || video_prefs.verts_unseen_first);
    let mut seen_boundary_index: Signal<Option<usize>> = use_signal(|| None);
    let mut caught_up_dismissed = use_signal(|| false);
    let seen_playback_guard = use_stale_guard();
    let seen_flush_guard = use_stale_guard();
    let resume_save_guard = use_stale_guard();

    // Persisted playback preferences
    let mut is_muted = use_signal(move || video_prefs.verts_muted);
    let mut auto_advance = use_signal(move || video_prefs.verts_auto_advance);
    let mut show_top_comment_pref =
        use_signal(move || video_prefs.verts_show_top_comment && !video_prefs.verts_auto_advance);
    let mut captions_enabled = use_signal(move || video_prefs.captions_enabled);
    let mut prefetch_mode = use_signal(move || video_prefs.verts_prefetch_mode);
    let mut playback_speed_pct = use_signal(move || video_prefs.verts_playback_speed_pct);
    let mut autoplay_blocked_notice = use_signal(|| false);
    let mut unattended_advances = use_signal(|| 0u32);
    let mut show_still_watching = use_signal(|| false);
    let mut consecutive_broken_skips = use_signal(|| 0u32);
    let mut session_404_skipped_ids: Signal<HashSet<String>> = use_signal(HashSet::new);
    let broken_skip_guard = use_stale_guard();

    // Screen Wake Lock (`platform::wake_lock`: Web + Android AOSP, hidden on Desktop)
    let mut wake_lock_supported = use_signal(|| false);
    let mut keep_screen_on = use_signal(|| false);
    use_effect(move || {
        spawn(async move {
            let sup = crate::platform::wake_lock::is_supported().await;
            wake_lock_supported.set(sup);
        });
    });

    // Warm-next stagger, rapid-swipe cadence, & prefetch network state
    let mut warm_next_ready = use_signal(|| false);
    let mut active_first_frame_painted = use_signal(|| false);
    let mut abandoned_prev_idx: Signal<Option<usize>> = use_signal(|| None);
    let mut rapid_swipe = use_signal(|| false);
    let mut last_swipe_ms = use_signal(|| 0u64);
    let warm_guard = use_stale_guard();
    let rapid_settle_guard = use_stale_guard();

    let mut web_save_data = use_signal(|| false);
    let mut web_effective_type = use_signal(|| "4g".to_string());
    #[cfg(feature = "mobile_platform")]
    let mut android_metered = use_signal(|| {
        crate::platform::android_connectivity::current_connectivity().metered
    });
    #[cfg(not(feature = "mobile_platform"))]
    let android_metered = use_signal(|| false);
    let mut bandwidth_tier_sig = use_signal(verts_prefetch::current_bandwidth_tier);
    #[cfg(feature = "web")]
    let mut live_slot_urls: Signal<Vec<String>> = use_signal(Vec::new);

    // Single streaming `document::Eval` bridge & stage telemetry (zero per-frame churn)
    let mut stage_bridge: Signal<Option<document::Eval>> = use_signal(|| None);
    let mut bridge_ready = use_signal(|| false);
    let mut editable_focus_active = use_signal(|| false);
    let mut stage_hidden = use_signal(|| false);
    let mut stale_failover_by_dom: Signal<HashMap<String, u64>> = use_signal(HashMap::new);
    let mut detected_dims_by_dom: Signal<HashMap<String, (u32, u32)>> = use_signal(HashMap::new);
    let stage_remount_count = use_signal(|| 0u64);
    let slot_is_hls_by_dom: Signal<HashMap<String, bool>> = use_signal(HashMap::new);
    use_context_provider(move || VertsStageSurfaceContext {
        remount_count: stage_remount_count,
        slot_is_hls: slot_is_hls_by_dom,
    });

    // Captions & Top-Comment loop overlay state
    let mut active_caption_cue = use_signal(String::new);
    let mut resolved_caption_tracks: Signal<HashMap<String, Vec<CaptionTrack>>> =
        use_signal(HashMap::new);
    let caption_fetch_guard = use_stale_guard();
    let mut top_comment_visible = use_signal(|| false);
    let mut top_comment_dismissed_id = use_signal(String::new);

    // Navigation, gesture, pause feedback & heart burst state
    let mut scroll_pager = use_signal(PointerScrollPager::default);
    let mut peek_mode = use_signal(|| false);
    let mut pinned_immersive = use_signal(|| false);
    let mut is_paused_indicator = use_signal(|| false);
    let mut show_paused_badge = use_signal(|| false);
    let mut show_unpause_flash = use_signal(|| false);
    let pause_badge_guard = use_stale_guard();
    let unpause_flash_guard = use_stale_guard();
    let mut heart_bursts: Signal<Vec<(u64, f64, f64)>> = use_signal(Vec::new);
    let mut heart_burst_seq = use_signal(|| 0u64);
    let mut revealed_cw_ids: Signal<HashSet<String>> = use_signal(HashSet::new);
    let mut just_followed_pk: Signal<Option<String>> = use_signal(|| None);
    let follow_badge_guard = use_stale_guard();

    // Chrome overlays: source menu, settings menu, context menu, unified panel/sheet, modals, undo hide
    let mut source_menu_open = use_signal(|| false);
    let mut settings_menu_open = use_signal(|| false);
    let mut context_menu_pos: Signal<Option<(f64, f64)>> = use_signal(|| None);
    let mut is_desktop_viewport = use_signal(|| !cfg!(feature = "mobile_platform"));
    let mut panel_open =
        use_signal(move || props.open_panel_by_default_on_desktop && !cfg!(feature = "mobile_platform"));
    let mut panel_user_toggled = use_signal(|| false);
    let mut panel_tab = use_signal(|| SidePanelTab::Comments);
    let mut show_comment_composer = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);
    let mut show_save_list_modal = use_signal(|| false);
    let mut pending_delete_event: Signal<Option<Event>> = use_signal(|| None);
    let mut deleting_short = use_signal(|| false);
    let mut show_cw_details = use_signal(|| false);
    let mut last_hidden_item: Signal<Option<(usize, VertsFeedItem)>> = use_signal(|| None);
    let undo_hide_guard = use_stale_guard();

    let send_stage_cmd = move |cmd: StageCmd| {
        if let Some(ev) = *stage_bridge.peek() {
            let _ = ev.send(&cmd);
        }
    };

    // Sync mobile bottom sheet with `VERTS_OVERLAY_OPEN` so Escape / Android Back closes it first.
    use_effect(move || {
        let open = *panel_open.read() && !*is_desktop_viewport.read();
        if *VERTS_OVERLAY_OPEN.peek() != open {
            *VERTS_OVERLAY_OPEN.write() = open;
        }
    });
    use_effect(move || {
        let global_open = *VERTS_OVERLAY_OPEN.read();
        if !global_open && *panel_open.peek() && !*is_desktop_viewport.peek() {
            panel_user_toggled.set(true);
            panel_open.set(false);
        }
    });

    // Android Activity foreground/background & metered network watchers (`mobile_platform` only).
    #[cfg(feature = "mobile_platform")]
    use_effect(move || {
        spawn(async move {
            let mut rx = crate::platform::android_connectivity::subscribe_foreground();
            while rx.changed().await.is_ok() {
                let in_foreground = *rx.borrow();
                stage_hidden.set(!in_foreground);
                if !in_foreground {
                    verts_prefetch::cancel_in_flight_prefetch();
                    let active_info = items.peek().get(*current_index.peek()).map(|it| {
                        let dom = format!("verts-slot-{}", &it.event.id.to_hex()[..12]);
                        let is_hls = slot_is_hls_by_dom
                            .peek()
                            .get(&dom)
                            .copied()
                            .unwrap_or_else(|| {
                                parse_video_event_with_bandwidth(
                                    &it.event,
                                    PlaybackPreference::ShortLoop,
                                    Some(*bandwidth_tier_sig.peek()),
                                )
                                .primary_is_hls
                            });
                        (dom, is_hls)
                    });
                    if let Some((dom, active_hls)) = active_info
                        && !dom.is_empty()
                    {
                        send_stage_cmd(StageCmd::ConfigureSlot {
                            dom_id: dom,
                            is_active: true,
                            is_hls: active_hls,
                            preserve_hls: true,
                            muted: *is_muted.peek(),
                            playback_rate: speed_pct_to_rate(*playback_speed_pct.peek()),
                            resume_secs: None,
                            should_play: false,
                        });
                    }
                }
            }
        });
        spawn(async move {
            let mut net_rx = crate::platform::android_connectivity::subscribe_connectivity();
            while net_rx.changed().await.is_ok() {
                android_metered.set(net_rx.borrow().metered);
            }
        });
    });

    // User lists for Mode A source switcher (People Lists + NIP-51 Followed Hashtags)
    let (people_lists, _, _, _) = use_user_lists();
    let mut user_video_lists: Signal<Vec<VideoCurationSet>> = use_signal(Vec::new);
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    use_effect(use_reactive(
        (&has_signer, &relays_applied),
        move |(signed_in, ready)| {
            if !signed_in || !ready {
                return;
            }
            spawn(async move {
                user_video_lists.set(fetch_user_video_lists().await);
            });
        },
    ));

    let request_guard = use_stale_guard();
    let wot_only = *VIDEO_OPEN_FEED_WOT_ONLY.read();
    let _wot_ver = *wot_store::WOT_VERSION.read();

    // Primary feed loader with order-preserving resume pointer & prefix-preserving splice.
    let current_source_val = source.read().clone();
    let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
    let refresh_val = *manual_refresh_count.read();
    use_effect(use_reactive(
        (
            &current_source_val,
            &wot_only,
            &client_ready,
            &relays_applied,
            &refresh_val,
        ),
        move |(src, wot, ready, r_applied, r_nonce)| {
            if !ready || (*nostr_client::HAS_SIGNER.peek() && !r_applied) {
                return;
            }
            if *skip_initial_fetch.peek() && r_nonce == 0 {
                skip_initial_fetch.set(false);
                return;
            }
            if matches!(src, VertsSessionSource::SingleVideo { .. }) {
                return;
            }

            let is_manual_refresh = r_nonce > 0 && !items.peek().is_empty();
            let token = request_guard.bump();
            if !is_manual_refresh {
                current_index.set(0);
                has_more.set(true);
                oldest_timestamp.set(None);
                load_error.set(None);
                empty_message.set(None);
                seen_boundary_index.set(None);
                caught_up_dismissed.set(false);
                loading.set(true);
                scroll_pager.write().reset();
            } else {
                caught_up_dismissed.set(false);
            }

            let cache_scope: Option<VideoFeedCacheScope> = match &src {
                VertsSessionSource::Following => auth_store::get_pubkey()
                    .map(|pk| VideoFeedCacheScope::VertsFollowing { pubkey: pk }),
                VertsSessionSource::Discover => Some(VideoFeedCacheScope::VertsGlobal {
                    wot_only: wot && wot_store::is_wot_active(),
                }),
                _ => None,
            };
            let resume_key = resume_source_key(&src);
            let allow_unseen = source_supports_unseen_first(&src);
            let apply_unseen_now = allow_unseen && *unseen_first.peek();

            spawn(async move {
                if !is_manual_refresh {
                    // 1. Order-preserving cross-session resume window (if present in local DB)
                    let mut seeded_from_resume = false;
                    if let Some(rkey) = resume_key {
                        let resumed_evs: Vec<Event> = load_verts_resume_events(rkey)
                            .await
                            .into_iter()
                            .filter(|e| {
                                is_vertical_video(e.kind.as_u16())
                                    && !crate::utils::stories::is_story_event(e)
                                    && !crate::stores::video_store::is_video_broken_peek(e)
                                    && !crate::stores::video_store::is_event_muted_or_blocked_peek(e)
                            })
                            .collect();
                        if !resumed_evs.is_empty() && !request_guard.is_stale(token) {
                            let ts: Vec<u64> =
                                resumed_evs.iter().map(|e| e.created_at.as_secs()).collect();
                            oldest_timestamp.set(safe_cursor_from_timestamps(&ts));
                            let resumed_items: Vec<VertsFeedItem> = resumed_evs
                                .into_iter()
                                .map(VertsFeedItem::original)
                                .collect();
                            items.set(Rc::new(resumed_items));
                            loading.set(false);
                            seeded_from_resume = true;
                        }
                    }

                    // 2. Fallback to engagement cache if no resume pointer existed
                    if !seeded_from_resume
                        && let Some(ref scope) = cache_scope
                        && let Some(port) = engagement_port()
                    {
                        let cached = port.load_cached_video_feed(scope.clone(), 50).await;
                        let cached_evs: Vec<Event> = cached
                            .into_iter()
                            .filter(|e| {
                                is_vertical_video(e.kind.as_u16())
                                    && !crate::utils::stories::is_story_event(e)
                            })
                            .collect();
                        if !cached_evs.is_empty() && !request_guard.is_stale(token) {
                            let ts: Vec<u64> =
                                cached_evs.iter().map(|e| e.created_at.as_secs()).collect();
                            oldest_timestamp.set(safe_cursor_from_timestamps(&ts));
                            let cached_items: Vec<VertsFeedItem> = dedupe_video_events(cached_evs)
                                .into_iter()
                                .map(VertsFeedItem::original)
                                .collect();
                            let (ordered, boundary) =
                                partition_unseen_first(cached_items, apply_unseen_now);
                            seen_boundary_index.set(boundary);
                            items.set(Rc::new(ordered));
                            loading.set(false);
                        }
                    }
                }

                let res = load_verts_window_deep(&src, None, wot).await;
                if request_guard.is_stale(token) {
                    return;
                }
                match res {
                    VertsLoadResult::Ready(VertsWindow {
                        items: fetched_items,
                        raw_timestamps,
                    }) => {
                        let ts: Vec<u64> = raw_timestamps
                            .iter()
                            .copied()
                            .filter(|t| !is_likely_future_secs(*t))
                            .collect();
                        oldest_timestamp.set(safe_cursor_from_timestamps(&ts));
                        has_more.set(raw_timestamps.len() >= VERTS_WINDOW_LIMIT);
                        if fetched_items.is_empty() {
                            if items.peek().is_empty() {
                                empty_message.set(Some(
                                    "No vertical videos available in this feed.".to_string(),
                                ));
                            }
                        } else {
                            let cache_events: Vec<Event> =
                                fetched_items.iter().map(|it| it.event.clone()).collect();
                            let (ordered_fresh, fresh_boundary) =
                                partition_unseen_first(fetched_items, apply_unseen_now);
                            let existing_rc = items.peek().clone();
                            let cur_idx = *current_index.peek();
                            let (next_list, next_boundary) = if existing_rc.is_empty() {
                                (ordered_fresh, fresh_boundary)
                            } else {
                                let spliced =
                                    splice_fresh_verts(existing_rc.as_slice(), ordered_fresh, cur_idx);
                                let b = if apply_unseen_now {
                                    let keep_end = (cur_idx + 2).min(spliced.len());
                                    let tail_first_seen = spliced[keep_end..].iter().position(|it| {
                                        let key = video_identity_key(&it.event);
                                        crate::stores::video_store::is_vert_seen(&key)
                                            || crate::stores::video_store::is_vert_seen(
                                                &it.event.id.to_hex(),
                                            )
                                    });
                                    tail_first_seen.map(|rel| keep_end + rel)
                                } else {
                                    None
                                };
                                (spliced, b)
                            };
                            seen_boundary_index.set(next_boundary);
                            items.set(Rc::new(next_list));
                            if let Some(scope) = cache_scope
                                && let Some(port) = engagement_port()
                            {
                                spawn(async move {
                                    port.store_cached_video_feed(scope, cache_events).await;
                                });
                            }
                        }
                        loading.set(false);
                    }
                    VertsLoadResult::Empty(msg) => {
                        has_more.set(false);
                        if items.peek().is_empty() {
                            empty_message.set(Some(msg));
                        }
                        loading.set(false);
                    }
                    VertsLoadResult::Error(msg) => {
                        has_more.set(false);
                        if items.peek().is_empty() {
                            load_error.set(Some(msg));
                        }
                        loading.set(false);
                    }
                }
            });
        },
    ));

    // Warm-next stagger timer: hold WarmNext until active paints or 2.5s elapses.
    let active_idx_val = *current_index.read();
    use_effect(use_reactive(&active_idx_val, move |_| {
        warm_next_ready.set(false);
        active_first_frame_painted.set(false);
        is_paused_indicator.set(false);
        show_paused_badge.set(false);
        top_comment_visible.set(false);
        active_caption_cue.set(String::new());
        let token = warm_guard.bump();
        spawn(async move {
            sleep_ms(2500).await;
            if !warm_guard.is_stale(token) {
                warm_next_ready.set(true);
            }
        });
    }));

    // Order-preserving cross-session resume pointer (600ms debounced on slide change).
    let total_len = items.read().len();
    use_effect(use_reactive(
        (&active_idx_val, &total_len),
        move |(idx, len)| {
            if len == 0 {
                return;
            }
            let Some(rkey) = resume_source_key(&source.peek()) else {
                return;
            };
            let window_ids: Vec<String> = items
                .peek()
                .iter()
                .skip(idx)
                .take(25)
                .map(|it| it.event.id.to_hex())
                .collect();
            if window_ids.is_empty() {
                return;
            }
            let token = resume_save_guard.bump();
            spawn(async move {
                sleep_ms(RESUME_SAVE_DEBOUNCE_MS).await;
                if !resume_save_guard.is_stale(token) {
                    save_verts_resume_window(rkey, &window_ids);
                }
            });
        },
    ));

    // Proactive background pagination when `remaining <= 12`.
    let mut trigger_load_more = move || {
        if *loading_more.peek() || !*has_more.peek() {
            return;
        }
        let src = source.peek().clone();
        let wot = *VIDEO_OPEN_FEED_WOT_ONLY.peek();
        let apply_unseen = source_supports_unseen_first(&src) && *unseen_first.peek();
        let token = request_guard.current();
        loading_more.set(true);
        spawn(async move {
            let is_single_src = matches!(src, VertsSessionSource::SingleVideo { .. });
            if is_single_src && !*up_next_loaded.peek() {
                let anchor_opt = items.peek().first().map(|it| it.event.clone());
                if let Some(anchor) = anchor_opt {
                    let existing: HashSet<EventId> =
                        items.peek().iter().map(|it| it.event.id).collect();
                    let next_batch = load_single_video_up_next(&anchor, &existing, wot).await;
                    if request_guard.current() != token {
                        return;
                    }
                    up_next_loaded.set(true);
                    if !next_batch.is_empty() {
                        let ts: Vec<u64> = next_batch
                            .iter()
                            .map(|e| e.created_at.as_secs())
                            .filter(|t| !is_likely_future_secs(*t))
                            .collect();
                        let next_cursor = safe_cursor_from_timestamps(&ts)
                            .or_else(|| Some(anchor.created_at.as_secs()));
                        let tail_items: Vec<VertsFeedItem> =
                            next_batch.into_iter().map(VertsFeedItem::original).collect();
                        // Never reorder index 0; partition only the Up-Next tail!
                        let (ordered_tail, _) = partition_unseen_first(tail_items, apply_unseen);
                        let mut cur = (**items.peek()).clone();
                        cur.extend(ordered_tail);
                        items.set(Rc::new(cur));
                        oldest_timestamp.set(next_cursor);
                        has_more.set(next_cursor.is_some());
                    } else {
                        oldest_timestamp.set(Some(anchor.created_at.as_secs()));
                        has_more.set(true);
                    }
                } else {
                    up_next_loaded.set(true);
                    has_more.set(false);
                }
                loading_more.set(false);
                return;
            }

            let page_source = if is_single_src {
                VertsSessionSource::Discover
            } else {
                src
            };
            let until = *oldest_timestamp.peek();
            let res = load_verts_window_deep(&page_source, until, wot).await;
            if request_guard.current() != token {
                return;
            }
            match res {
                VertsLoadResult::Ready(VertsWindow {
                    items: new_items,
                    raw_timestamps,
                }) => {
                    let existing_ids: HashSet<EventId> =
                        items.peek().iter().map(|it| it.event.id).collect();
                    let existing_keys: HashSet<String> = items
                        .peek()
                        .iter()
                        .map(|it| video_identity_key(&it.event))
                        .collect();
                    let unique: Vec<VertsFeedItem> = new_items
                        .into_iter()
                        .filter(|it| {
                            !is_likely_future(it.event.created_at)
                                && !existing_ids.contains(&it.event.id)
                                && !existing_keys.contains(&video_identity_key(&it.event))
                        })
                        .collect();
                    let ts: Vec<u64> = raw_timestamps
                        .iter()
                        .copied()
                        .filter(|t| !is_likely_future_secs(*t))
                        .collect();
                    let next_cursor = safe_cursor_from_timestamps(&ts);
                    let more = raw_timestamps.len() >= VERTS_WINDOW_LIMIT && next_cursor.is_some();
                    if let Some(c) = next_cursor {
                        oldest_timestamp.set(Some(c));
                    }
                    has_more.set(more);
                    if !unique.is_empty() {
                        let (ordered_page, _) = partition_unseen_first(unique, apply_unseen);
                        let mut cur = (**items.peek()).clone();
                        cur.extend(ordered_page);
                        items.set(Rc::new(cur));
                    }
                }
                VertsLoadResult::Empty(_) | VertsLoadResult::Error(_) => {
                    has_more.set(false);
                }
            }
            loading_more.set(false);
        });
    };

    use_effect(use_reactive((&active_idx_val, &total_len), move |(idx, len)| {
        if len == 0 {
            return;
        }
        let remaining = len.saturating_sub(idx + 1);
        let src_is_single = matches!(*source.peek(), VertsSessionSource::SingleVideo { .. });
        let up_next_done = *up_next_loaded.peek();
        if (src_is_single && !up_next_done && len == 1)
            || ((!src_is_single || up_next_done)
                && remaining <= PROACTIVE_LOAD_MORE_REMAINING
                && *has_more.peek())
        {
            trigger_load_more();
        }
    }));

    let mut note_swipe_cadence = move || {
        let now = now_millis();
        let prev = *last_swipe_ms.peek();
        last_swipe_ms.set(now);
        if prev > 0 && now.saturating_sub(prev) < RAPID_SWIPE_THRESHOLD_MS {
            rapid_swipe.set(true);
            verts_prefetch::cancel_in_flight_prefetch();
        }
        let tok = rapid_settle_guard.bump();
        spawn(async move {
            sleep_ms(RAPID_SWIPE_SETTLE_MS).await;
            if !rapid_settle_guard.is_stale(tok) {
                rapid_swipe.set(false);
            }
        });
    };

    let mut step_next = move |manual: bool| {
        if manual {
            unattended_advances.set(0);
            consecutive_broken_skips.set(0);
            show_still_watching.set(false);
            note_swipe_cadence();
        }
        let idx = *current_index.peek();
        let len = items.peek().len();
        if idx + 1 < len {
            if !*active_first_frame_painted.peek() {
                abandoned_prev_idx.set(Some(idx));
            } else {
                abandoned_prev_idx.set(None);
            }
            warm_next_ready.set(false);
            current_index.set(idx + 1);
        } else if *has_more.peek() {
            trigger_load_more();
        }
    };
    let mut step_prev = move || {
        unattended_advances.set(0);
        consecutive_broken_skips.set(0);
        show_still_watching.set(false);
        note_swipe_cadence();
        let idx = *current_index.peek();
        if idx > 0 {
            abandoned_prev_idx.set(None);
            warm_next_ready.set(false);
            current_index.set(idx - 1);
        }
    };

    // Helper to read/populate bandwidth-aware memoized `Rc<ParsedVideo>`.
    let active_bw_tier = *bandwidth_tier_sig.read();
    let get_parsed = |ev: &Event| -> Rc<ParsedVideo> {
        let mut cache = parsed_cache.borrow_mut();
        let key = (ev.id, active_bw_tier);
        if let Some(hit) = cache.get(&key) {
            return Rc::clone(hit);
        }
        let parsed = Rc::new(parse_video_event_with_bandwidth(
            ev,
            PlaybackPreference::ShortLoop,
            Some(active_bw_tier),
        ));
        cache.put(key, Rc::clone(&parsed));
        parsed
    };

    // Active video item, metadata & dual-pointer interactions
    let items_rc = items.read().clone();
    let active_item = items_rc.get(active_idx_val).cloned();
    let active_event = active_item.as_ref().map(|it| it.event.clone());
    let active_reposter_pk = active_item
        .as_ref()
        .and_then(|it| it.reposter_pubkey.map(|pk| pk.to_hex()));
    let active_parsed = active_event.as_ref().map(get_parsed);
    let active_author_pk = active_event
        .as_ref()
        .map(|ev| ev.pubkey.to_hex())
        .unwrap_or_default();
    let author_meta = use_author_metadata(active_author_pk.clone());
    let follow_action = use_follow_action(active_author_pk.clone());

    let mut active_event_id_sig: Signal<Option<EventId>> =
        use_signal(|| active_event.as_ref().map(|e| e.id));
    let mut active_coord_sig: Signal<Option<Coordinate>> =
        use_signal(|| active_event.as_ref().and_then(|e| e.coordinate()));
    let next_eid = active_event.as_ref().map(|e| e.id);
    let next_coord = active_event.as_ref().and_then(|e| e.coordinate());
    use_effect(use_reactive((&next_eid, &next_coord), move |(eid, coord)| {
        if *active_event_id_sig.peek() != eid {
            active_event_id_sig.set(eid);
        }
        if *active_coord_sig.peek() != coord {
            active_coord_sig.set(coord);
        }
    }));

    let mut pending_comment_reply = use_signal(|| None::<Event>);
    let mut thread_comment_total = use_signal(|| 0usize);
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    // Dual-pointer `#e` + `#a` interaction summary for the active short.
    let mut interaction = use_signal(VideoInteractionSummary::default);
    let mut liking = use_signal(|| false);
    let mut reposting = use_signal(|| false);
    let interaction_guard = use_stale_guard();
    let active_ev_for_int = active_event.clone();
    let active_id_hex = active_event
        .as_ref()
        .map(|e| e.id.to_hex())
        .unwrap_or_default();
    use_effect(use_reactive(&active_id_hex, move |_| {
        interaction.set(VideoInteractionSummary::default());
        thread_comment_total.set(0);
        let Some(ev) = active_ev_for_int.clone() else {
            return;
        };
        let token = interaction_guard.bump();
        spawn(async move {
            let summary = fetch_video_interaction_summary(&ev).await;
            if !interaction_guard.is_stale(token) {
                interaction.set(summary);
            }
        });
    }));

    // Toggleable Like / Unlike (button passes `allow_unlike = true`; double-tap passes `false`).
    let mut trigger_like = move |allow_unlike: bool| {
        let Some(ev) = items
            .peek()
            .get(*current_index.peek())
            .map(|i| i.event.clone())
        else {
            return;
        };
        if !*nostr_client::HAS_SIGNER.peek() || *liking.peek() {
            if !*nostr_client::HAS_SIGNER.peek() {
                toast.info("Sign in to like shorts".to_string(), ToastOptions::new());
            }
            return;
        }
        let already_liked = interaction.peek().user_liked;
        if already_liked && !allow_unlike {
            return;
        }
        liking.set(true);
        let token = interaction_guard.current();
        if already_liked {
            let prev_id = interaction.peek().user_like_event_id.clone();
            interaction.with_mut(|s| {
                s.user_liked = false;
                s.likes = s.likes.saturating_sub(1);
                s.user_like_event_id = None;
            });
            spawn(async move {
                let prev_eid = prev_id.as_deref().and_then(|s| EventId::from_hex(s).ok());
                if let Err(e) =
                    nostr_client::delete_reaction_for_event_tracked(&ev, prev_eid).await
                {
                    log::warn!("Failed to unlike short: {e}");
                    if !interaction_guard.is_stale(token) {
                        interaction.with_mut(|s| {
                            s.user_liked = true;
                            s.likes = s.likes.saturating_add(1);
                            s.user_like_event_id = prev_id;
                        });
                    }
                    toast.error(e, ToastOptions::new());
                }
                liking.set(false);
            });
        } else {
            interaction.with_mut(|s| {
                s.user_liked = true;
                s.likes = s.likes.saturating_add(1);
            });
            spawn(async move {
                match nostr_client::publish_reaction_for_event_tracked(&ev, "+".to_string(), None)
                    .await
                {
                    Ok(res) => {
                        if !interaction_guard.is_stale(token) {
                            interaction.with_mut(|s| s.user_like_event_id = Some(res.event_id));
                        }
                    }
                    Err(e) => {
                        log::warn!("Failed to like short: {e}");
                        if !interaction_guard.is_stale(token) {
                            interaction.with_mut(|s| {
                                s.user_liked = false;
                                s.likes = s.likes.saturating_sub(1);
                            });
                        }
                        toast.error(e, ToastOptions::new());
                    }
                }
                liking.set(false);
            });
        }
    };

    // Toggleable Repost / Unrepost (NIP-09 deletion with `Kind::GenericRepost` fallback).
    let mut trigger_repost = move || {
        let Some(ev) = items
            .peek()
            .get(*current_index.peek())
            .map(|i| i.event.clone())
        else {
            return;
        };
        if !*nostr_client::HAS_SIGNER.peek() || *reposting.peek() {
            if !*nostr_client::HAS_SIGNER.peek() {
                toast.info("Sign in to repost shorts".to_string(), ToastOptions::new());
            }
            return;
        }
        let already_reposted = interaction.peek().user_reposted;
        let token = interaction_guard.current();
        if already_reposted {
            let Some(prev_repost_id) = interaction.peek().user_repost_id.clone() else {
                toast.info(
                    "Repost event is still syncing; try again shortly".to_string(),
                    ToastOptions::new(),
                );
                return;
            };
            reposting.set(true);
            interaction.with_mut(|s| {
                s.user_reposted = false;
                s.reposts = s.reposts.saturating_sub(1);
                s.user_repost_id = None;
            });
            spawn(async move {
                match nostr_client::delete_repost_with_fallback_kind(
                    prev_repost_id.clone(),
                    Kind::GenericRepost,
                )
                .await
                {
                    Ok(_) => {
                        toast.success("Removed repost".to_string(), ToastOptions::new());
                    }
                    Err(e) => {
                        if !interaction_guard.is_stale(token) {
                            interaction.with_mut(|s| {
                                s.user_reposted = true;
                                s.reposts = s.reposts.saturating_add(1);
                                s.user_repost_id = Some(prev_repost_id);
                            });
                        }
                        toast.error(e, ToastOptions::new());
                    }
                }
                reposting.set(false);
            });
            return;
        }
        reposting.set(true);
        interaction.with_mut(|s| {
            s.user_reposted = true;
            s.reposts = s.reposts.saturating_add(1);
        });
        spawn(async move {
            match nostr_client::publish_repost_for_event_tracked(&ev, None).await {
                Ok(res) => {
                    if !interaction_guard.is_stale(token) {
                        interaction.with_mut(|s| s.user_repost_id = Some(res.event_id));
                    }
                    toast.success("Reposted short".to_string(), ToastOptions::new());
                }
                Err(e) => {
                    if !interaction_guard.is_stale(token) {
                        interaction.with_mut(|s| {
                            s.user_reposted = false;
                            s.reposts = s.reposts.saturating_sub(1);
                        });
                    }
                    toast.error(e, ToastOptions::new());
                }
            }
            reposting.set(false);
        });
    };

    let schedule_seen_flush = move || {
        let tok = seen_flush_guard.bump();
        spawn(async move {
            sleep_ms(SEEN_FLUSH_DEBOUNCE_MS).await;
            if !seen_flush_guard.is_stale(tok) {
                flush_seen_verts();
            }
        });
    };

    let mut trigger_unpause_flash = move || {
        show_unpause_flash.set(true);
        let tok = unpause_flash_guard.bump();
        spawn(async move {
            sleep_ms(400).await;
            if !unpause_flash_guard.is_stale(tok) {
                show_unpause_flash.set(false);
            }
        });
    };

    let mut set_paused_state = move |paused: bool| {
        let was_paused = *is_paused_indicator.peek();
        is_paused_indicator.set(paused);
        if paused {
            let tok = pause_badge_guard.bump();
            spawn(async move {
                sleep_ms(PAUSE_BADGE_DEBOUNCE_MS).await;
                if !pause_badge_guard.is_stale(tok) && *is_paused_indicator.peek() {
                    show_paused_badge.set(true);
                }
            });
        } else {
            let _ = pause_badge_guard.bump();
            show_paused_badge.set(false);
            if was_paused {
                trigger_unpause_flash();
            }
        }
    };

    // Pause active playback whenever a modal or mobile bottom sheet opens.
    // Desktop side panel (`is_desktop_viewport == true`) never pauses playback.
    let is_desktop_vp = *is_desktop_viewport.read();
    let panel_open_val = *panel_open.read();
    let mobile_sheet_active = panel_open_val && !is_desktop_vp;
    let modal_blocks_playback = mobile_sheet_active
        || *show_comment_composer.read()
        || *show_zap_modal.read()
        || *show_share_modal.read()
        || *show_report_modal.read()
        || *show_save_list_modal.read()
        || pending_delete_event.read().is_some()
        || *show_cw_details.read()
        || *show_still_watching.read();

    // Suppress Auto-Advance whenever modals, mobile sheet, desktop Comments, or Peek mode are active.
    let hold_auto_advance_now = move || {
        let open = *panel_open.peek();
        let desktop = *is_desktop_viewport.peek();
        (open && (!desktop || *panel_tab.peek() == SidePanelTab::Comments))
            || *show_comment_composer.peek()
            || *show_zap_modal.peek()
            || *show_share_modal.peek()
            || *show_report_modal.peek()
            || *show_save_list_modal.peek()
            || pending_delete_event.peek().is_some()
            || *show_cw_details.peek()
            || *show_still_watching.peek()
            || *peek_mode.peek()
    };

    // Mount single streaming `document::Eval` bridge once when stage enters DOM.
    let bridge_inst_id = stage_instance_id.clone();
    let bridge_cont_id = stage_container_id.clone();
    let open_panel_default_desktop = props.open_panel_by_default_on_desktop;
    use_effect(move || {
        let inst = bridge_inst_id.clone();
        let cont = bridge_cont_id.clone();
        spawn(async move {
            if let Err(e) = ensure_verts_stage_script().await {
                log::warn!("Verts stage script unavailable ({e}); using fallback mode");
                return;
            }
            let mut eval = open_stage_bridge(&inst, &cont);
            stage_bridge.set(Some(eval));
            bridge_ready.set(true);
            while let Ok(evt) = eval.recv::<StageEvent>().await {
                match evt {
                    StageEvent::SwipeStep { delta } => {
                        if delta > 0 {
                            step_next(true);
                        } else if delta < 0 {
                            step_prev();
                        }
                    }
                    StageEvent::PullRefresh => {
                        manual_refresh_count.with_mut(|n| *n = n.saturating_add(1));
                    }
                    StageEvent::PinchToggleImmersive => {
                        pinned_immersive.with_mut(|p| *p = !*p);
                    }
                    StageEvent::PeekChange { active } => {
                        peek_mode.set(active);
                    }
                    StageEvent::EditableFocus { active } => {
                        editable_focus_active.set(active);
                    }
                    StageEvent::VisibilityChange { hidden } => {
                        stage_hidden.set(hidden);
                    }
                    StageEvent::NetworkInfo {
                        save_data,
                        effective_type,
                    } => {
                        web_save_data.set(save_data);
                        web_effective_type.set(effective_type);
                    }
                    StageEvent::ViewportChange { is_desktop } => {
                        if *is_desktop_viewport.peek() != is_desktop {
                            is_desktop_viewport.set(is_desktop);
                        }
                        if !*panel_user_toggled.peek() {
                            let want_default = open_panel_default_desktop && is_desktop;
                            if *panel_open.peek() != want_default {
                                panel_open.set(want_default);
                            }
                        }
                    }
                    StageEvent::SlotObjectUrl { url, object_url } => {
                        verts_prefetch::set_slot_override_url(url, object_url);
                    }
                    StageEvent::SlotBlobRevoked { url, blob_url } => {
                        verts_prefetch::remove_slot_override_if_matches(&url, &blob_url);
                    }
                    StageEvent::PrefetchMetric { bytes, elapsed_ms } => {
                        verts_prefetch::record_prefetch_sample(bytes, elapsed_ms);
                        bandwidth_tier_sig.set(verts_prefetch::current_bandwidth_tier());
                    }
                    StageEvent::Metadata {
                        dom_id,
                        width,
                        height,
                        ..
                    } => {
                        if width > 0 && height > 0 {
                            detected_dims_by_dom.with_mut(|m| {
                                if m.len() > 16 {
                                    m.clear();
                                }
                                m.insert(dom_id, (width, height));
                            });
                        }
                    }
                    StageEvent::PlayOutcome { outcome, .. } => match outcome.as_str() {
                        "paused" => set_paused_state(true),
                        "playing" => {
                            set_paused_state(false);
                            active_first_frame_painted.set(true);
                            warm_next_ready.set(true);
                            consecutive_broken_skips.set(0);
                        }
                        "muted-autoplay" | "blocked" => {
                            is_muted.set(true);
                            autoplay_blocked_notice.set(true);
                        }
                        _ => {}
                    },
                    StageEvent::StaleFailover { dom_id } => {
                        stale_failover_by_dom.with_mut(|m| {
                            let next = m.get(&dom_id).copied().unwrap_or(0).saturating_add(1);
                            m.insert(dom_id, next);
                        });
                    }
                    StageEvent::LoopCompleted { .. } => {
                        if let Some(cur_item) = items.peek().get(*current_index.peek()).cloned() {
                            mark_vert_seen(&video_identity_key(&cur_item.event));
                            schedule_seen_flush();
                            let cur_id = cur_item.event.id.to_hex();
                            if *show_top_comment_pref.peek()
                                && !*auto_advance.peek()
                                && !*peek_mode.peek()
                                && !*pinned_immersive.peek()
                                && *top_comment_dismissed_id.peek() != cur_id
                            {
                                top_comment_visible.set(true);
                            }
                        }
                        if *auto_advance.peek() && !hold_auto_advance_now() {
                            let count = *unattended_advances.peek() + 1;
                            if count >= AUTO_ADVANCE_BUDGET {
                                show_still_watching.set(true);
                            } else {
                                unattended_advances.set(count);
                                step_next(false);
                            }
                        }
                    }
                    StageEvent::CaptionCue { dom_id, text } => {
                        let cur_dom = items
                            .peek()
                            .get(*current_index.peek())
                            .map(|it| format!("verts-slot-{}", &it.event.id.to_hex()[..12]))
                            .unwrap_or_default();
                        if dom_id == cur_dom {
                            active_caption_cue.set(text);
                        }
                    }
                    StageEvent::MediaSessionAction { action } => match action.as_str() {
                        "next" => step_next(true),
                        "prev" => step_prev(),
                        "play" | "pause" => {
                            let dom = items
                                .peek()
                                .get(*current_index.peek())
                                .map(|it| format!("verts-slot-{}", &it.event.id.to_hex()[..12]))
                                .unwrap_or_default();
                            if !dom.is_empty() {
                                send_stage_cmd(StageCmd::TogglePlayPause { dom_id: dom });
                            }
                        }
                        _ => {}
                    },
                    StageEvent::ProbeResult { .. } | StageEvent::AuthBlobResult { .. } => {}
                }
            }
        });
    });

    // Single-tap play/pause vs double-tap Like detector.
    let mut last_tap_ms = use_signal(|| 0u64);
    let tap_guard = use_stale_guard();

    let active_dom_id = active_event
        .as_ref()
        .map(|ev| format!("verts-slot-{}", &ev.id.to_hex()[..12]))
        .unwrap_or_default();
    let prev_event = active_idx_val
        .checked_sub(1)
        .and_then(|i| items_rc.get(i))
        .map(|it| it.event.clone());
    let next_event = items_rc
        .get(active_idx_val + 1)
        .map(|it| it.event.clone());
    let prev_dom_id = prev_event
        .as_ref()
        .map(|ev| format!("verts-slot-{}", &ev.id.to_hex()[..12]))
        .unwrap_or_default();
    let next_dom_id = next_event
        .as_ref()
        .map(|ev| format!("verts-slot-{}", &ev.id.to_hex()[..12]))
        .unwrap_or_default();
    let prev_parsed = prev_event.as_ref().map(get_parsed);
    let next_parsed = next_event.as_ref().map(get_parsed);
    let slot_is_hls_snap = slot_is_hls_by_dom.read().clone();
    let active_is_hls = slot_is_hls_snap
        .get(&active_dom_id)
        .copied()
        .unwrap_or_else(|| active_parsed.as_ref().is_some_and(|p| p.primary_is_hls));
    let prev_is_hls = slot_is_hls_snap
        .get(&prev_dom_id)
        .copied()
        .unwrap_or_else(|| prev_parsed.as_ref().is_some_and(|p| p.primary_is_hls));
    let next_is_hls = slot_is_hls_snap
        .get(&next_dom_id)
        .copied()
        .unwrap_or_else(|| next_parsed.as_ref().is_some_and(|p| p.primary_is_hls));
    let active_override_url = active_parsed
        .as_ref()
        .and_then(|p| p.primary_url.as_deref())
        .and_then(verts_prefetch::lookup_slot_override_url);
    let stage_remount_val = *stage_remount_count.read();
    let active_has_cw = active_parsed
        .as_ref()
        .is_some_and(|p| p.content_warning.is_some());
    let active_cw_locked = active_has_cw
        && cw_policy != SensitiveContentPolicy::Show
        && !revealed_cw_ids.read().contains(&active_id_hex);
    let active_should_play = !modal_blocks_playback && !active_cw_locked && !*stage_hidden.read();
    let is_muted_val = *is_muted.read();
    let speed_pct_val = *playback_speed_pct.read();
    let playback_rate_val = speed_pct_to_rate(speed_pct_val);
    let bridge_ready_val = *bridge_ready.read();

    let active_identity = active_event
        .as_ref()
        .map(video_identity_key)
        .unwrap_or_default();

    // Mark active short as seen after 1.5s of active playback.
    let is_paused_val = *is_paused_indicator.read();
    use_effect(use_reactive(
        (&active_identity, &active_should_play, &is_paused_val),
        move |(ident, should_play, paused)| {
            let tok = seen_playback_guard.bump();
            if ident.is_empty() || !should_play || paused {
                return;
            }
            spawn(async move {
                sleep_ms(SEEN_PLAYBACK_THRESHOLD_MS).await;
                if !seen_playback_guard.is_stale(tok) && !*is_paused_indicator.peek() {
                    mark_vert_seen(&ident);
                    schedule_seen_flush();
                }
            });
        },
    ));

    // Push stage metadata & batched slot configuration in 1 IPC turn per change.
    let at_top = active_idx_val == 0;
    let at_bottom = active_idx_val + 1 >= items_rc.len() && !*has_more.read();
    let stage_sync_key = StageSyncKey {
        bridge_ready: bridge_ready_val,
        active_dom_id: active_dom_id.clone(),
        prev_dom_id: prev_dom_id.clone(),
        next_dom_id: next_dom_id.clone(),
        active_is_hls,
        prev_is_hls,
        next_is_hls,
        active_override_url,
        stage_remount_count: stage_remount_val,
        active_should_play,
        modal_blocks_playback,
        at_top,
        at_bottom,
    };
    use_effect(use_reactive(&stage_sync_key, move |key: StageSyncKey| {
        if !key.bridge_ready {
            return;
        }
        send_stage_cmd(StageCmd::SetStageMeta {
            active_dom_id: key.active_dom_id.clone(),
            next_dom_id: key.next_dom_id.clone(),
            prev_dom_id: key.prev_dom_id.clone(),
            at_top: key.at_top,
            at_bottom: key.at_bottom,
            modal_open: key.modal_blocks_playback,
        });
        if !key.prev_dom_id.is_empty() {
            send_stage_cmd(StageCmd::ConfigureSlot {
                dom_id: key.prev_dom_id,
                is_active: false,
                is_hls: key.prev_is_hls,
                preserve_hls: key.prev_is_hls,
                muted: true,
                playback_rate: 1.0,
                resume_secs: None,
                should_play: false,
            });
        }
        if !key.next_dom_id.is_empty() {
            send_stage_cmd(StageCmd::ConfigureSlot {
                dom_id: key.next_dom_id,
                is_active: false,
                is_hls: key.next_is_hls,
                preserve_hls: key.next_is_hls,
                muted: true,
                playback_rate: 1.0,
                resume_secs: None,
                should_play: false,
            });
        }
        if !key.active_dom_id.is_empty() && !key.active_is_hls {
            send_stage_cmd(StageCmd::ConfigureSlot {
                dom_id: key.active_dom_id,
                is_active: true,
                is_hls: false,
                preserve_hls: false,
                muted: *is_muted.peek(),
                playback_rate: speed_pct_to_rate(*playback_speed_pct.peek()),
                resume_secs: None,
                should_play: key.active_should_play,
            });
        }
    }));

    // Live mute & playback-rate sync over the single streaming bridge.
    use_effect(use_reactive(
        (&bridge_ready_val, &active_dom_id, &is_muted_val),
        move |(ready, dom, muted)| {
            if ready && !dom.is_empty() {
                send_stage_cmd(StageCmd::SetMuted { dom_id: dom, muted });
            }
        },
    ));
    use_effect(use_reactive(
        (&bridge_ready_val, &active_dom_id, &speed_pct_val),
        move |(ready, dom, pct)| {
            if ready && !dom.is_empty() {
                send_stage_cmd(StageCmd::SetPlaybackRate {
                    dom_id: dom,
                    rate: speed_pct_to_rate(pct),
                });
            }
        },
    ));

    // Rust-parsed WebVTT cue loader -> boundary-only JS subtitle events.
    let captions_enabled_val = *captions_enabled.read();
    let active_tracks_for_dom: Vec<CaptionTrack> = resolved_caption_tracks
        .read()
        .get(&active_dom_id)
        .cloned()
        .unwrap_or_else(|| {
            active_parsed
                .as_ref()
                .map(|p| p.captions.direct.clone())
                .unwrap_or_default()
        });
    let active_tracks_count = active_tracks_for_dom.len();
    use_effect(use_reactive(
        (
            &bridge_ready_val,
            &active_dom_id,
            &captions_enabled_val,
            &active_tracks_count,
        ),
        move |(ready, dom, enabled, _count)| {
            let tok = caption_fetch_guard.bump();
            if !ready || dom.is_empty() {
                return;
            }
            if !enabled {
                active_caption_cue.set(String::new());
                send_stage_cmd(StageCmd::SetCues {
                    dom_id: dom,
                    cues: Vec::new(),
                });
                return;
            }
            let tracks = active_tracks_for_dom.clone();
            if tracks.is_empty() {
                active_caption_cue.set(String::new());
                return;
            }
            spawn(async move {
                let cues = load_webvtt_cues_from_tracks(&tracks).await;
                if !caption_fetch_guard.is_stale(tok) {
                    send_stage_cmd(StageCmd::SetCues { dom_id: dom, cues });
                }
            });
        },
    ));

    // Adaptive cross-platform Lookahead Prefetch scheduler (Tier 0 -> Tier 1 -> Tier 2).
    let warm_next_val = *warm_next_ready.read();
    let rapid_swipe_val = *rapid_swipe.read();
    let hidden_val = *stage_hidden.read();
    let prefetch_mode_val = *prefetch_mode.read();
    let save_data_val = *web_save_data.read();
    let eff_type_val = web_effective_type.read().clone();
    let metered_val = *android_metered.read();
    let prefetch_sync_key = (
        active_idx_val,
        total_len,
        warm_next_val,
        rapid_swipe_val,
        hidden_val,
        prefetch_mode_val,
        save_data_val,
        eff_type_val,
        metered_val,
        bridge_ready_val,
    );
    use_effect(use_reactive(
        &prefetch_sync_key,
        move |(idx, len, warm, rapid, hidden, mode, save_data, eff_type, metered, b_ready)| {
            if len == 0 {
                return;
            }
            let policy = verts_prefetch::evaluate_prefetch_policy(
                mode,
                metered,
                save_data,
                &eff_type,
                verts_prefetch::estimated_bandwidth_mbps(),
                crate::platform::http::is_full_proxy_active(),
                !hidden,
            );
            let snapshot = items.peek().clone();
            let bw = verts_prefetch::current_bandwidth_tier();
            let parse_url = |i: usize| -> Option<(String, bool, Option<u64>)> {
                let item = snapshot.get(i)?;
                let parsed = parse_video_event_with_bandwidth(
                    &item.event,
                    PlaybackPreference::ShortLoop,
                    Some(bw),
                );
                Some((
                    parsed.primary_url?,
                    parsed.primary_is_hls,
                    parsed.size_bytes,
                ))
            };

            #[cfg(feature = "web")]
            if b_ready {
                let active_url = parse_url(idx).and_then(|(u, hls, _)| (!hls && !u.is_empty()).then_some(u));
                let next_url = parse_url(idx + 1).and_then(|(u, hls, _)| (!hls && !u.is_empty()).then_some(u));
                let mut keep_urls: Vec<String> = Vec::with_capacity(2);
                if let Some(ref u) = active_url {
                    keep_urls.push(u.clone());
                    send_stage_cmd(StageCmd::EnsureSlotUrl { url: u.clone() });
                }
                if let Some(ref u) = next_url {
                    if !keep_urls.contains(u) {
                        keep_urls.push(u.clone());
                    }
                    send_stage_cmd(StageCmd::EnsureSlotUrl { url: u.clone() });
                }
                let old_urls = live_slot_urls.peek().clone();
                for old in old_urls {
                    if !keep_urls.contains(&old) {
                        send_stage_cmd(StageCmd::ReleaseSlotUrl { url: old.clone() });
                        verts_prefetch::remove_slot_override_url(&old);
                    }
                }
                live_slot_urls.set(keep_urls);

                if !policy.enabled || rapid || !warm {
                    send_stage_cmd(StageCmd::PrefetchSync {
                        paused: true,
                        abort_in_flight: rapid || !policy.enabled || hidden,
                        max_clip_bytes: policy.max_clip_bytes,
                        jobs: Vec::new(),
                    });
                } else {
                    let mut jobs: Vec<WebPrefetchJob> = Vec::with_capacity(policy.lookahead_depth);
                    for offset in 1..=policy.lookahead_depth {
                        if let Some((u, is_hls, sz)) = parse_url(idx + offset) {
                            if is_hls || u.is_empty() {
                                continue;
                            }
                            if sz.is_some_and(|b| b > policy.max_clip_bytes as u64) {
                                continue;
                            }
                            jobs.push(WebPrefetchJob {
                                url: u,
                                max_bytes: policy.max_clip_bytes,
                                materialize_slot: offset == 1,
                            });
                        }
                    }
                    send_stage_cmd(StageCmd::PrefetchSync {
                        paused: false,
                        abort_in_flight: false,
                        max_clip_bytes: policy.max_clip_bytes,
                        jobs,
                    });
                }
            }

            #[cfg(feature = "native")]
            {
                let _ = b_ready;
                if !policy.enabled || rapid || !warm {
                    verts_prefetch::sync_native_prefetch(
                        Vec::new(),
                        true,
                        rapid || !policy.enabled || hidden,
                    );
                } else {
                    let mut targets: Vec<PrefetchTarget> = Vec::with_capacity(policy.lookahead_depth);
                    for offset in 1..=policy.lookahead_depth {
                        if let Some((u, is_hls, sz)) = parse_url(idx + offset) {
                            if is_hls || u.is_empty() {
                                continue;
                            }
                            targets.push(PrefetchTarget {
                                url: u,
                                declared_size_bytes: sz,
                                max_clip_bytes: policy.max_clip_bytes,
                            });
                        }
                    }
                    verts_prefetch::sync_native_prefetch(targets, false, false);
                }
            }
        },
    ));

    // Screen Wake Lock sync (Web + Android AOSP).
    let wake_sup_val = *wake_lock_supported.read();
    let keep_on_val = *keep_screen_on.read();
    let auto_adv_val = *auto_advance.read();
    use_effect(use_reactive(
        (
            &wake_sup_val,
            &keep_on_val,
            &auto_adv_val,
            &active_should_play,
            &is_paused_val,
        ),
        move |(supported, user_keep, auto_adv, should_play, paused)| {
            if !supported {
                return;
            }
            let want = should_play && !paused && (user_keep || auto_adv);
            spawn(async move {
                let _ = crate::platform::wake_lock::set_keep_screen_on(want).await;
            });
        },
    ));

    let display_name = author_meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&active_author_pk));
    let author_picture = author_meta.read().as_ref().and_then(|m| m.picture.clone());
    let author_lud16 = author_meta.read().as_ref().and_then(|m| m.lud16.clone());
    let author_lud06 = author_meta.read().as_ref().and_then(|m| m.lud06.clone());
    let is_own_short = auth_store::get_pubkey()
        .is_some_and(|me| me.eq_ignore_ascii_case(&active_author_pk));

    // Web OS Media Session metadata & transport sync (`web` only).
    #[cfg(feature = "web")]
    {
        let ms_title = active_parsed
            .as_ref()
            .map(|p| p.display_title())
            .unwrap_or_else(|| "Short".to_string());
        let ms_art = active_parsed.as_ref().and_then(|p| p.thumbnail.clone());
        let ms_playing = active_should_play && !is_paused_val;
        let ms_artist = display_name.clone();
        use_effect(use_reactive(
            (
                &bridge_ready_val,
                &active_id_hex,
                &ms_title,
                &ms_artist,
                &ms_playing,
            ),
            move |(ready, id_hex, title, artist, playing)| {
                if !ready {
                    return;
                }
                if id_hex.is_empty() {
                    send_stage_cmd(StageCmd::ClearMediaSession);
                } else {
                    send_stage_cmd(StageCmd::SetMediaSession {
                        title,
                        artist,
                        artwork: ms_art.clone(),
                        playing,
                    });
                }
            },
        ));
    }

    let is_bookmarked = !active_identity.is_empty()
        && (bookmarks::is_bookmarked(&active_identity) || bookmarks::is_bookmarked(&active_id_hex));
    let mut active_has_captions_sig = use_signal(|| false);
    let active_has_captions = *active_has_captions_sig.read()
        || active_parsed
            .as_ref()
            .is_some_and(|p| !p.captions.direct.is_empty() || !p.captions.pending.is_empty());

    let interaction_snap = interaction.read().clone();
    let displayed_comments = interaction_snap.comments.max(*thread_comment_total.read());
    let source_snapshot = source.read().clone();
    let supports_unseen = source_supports_unseen_first(&source_snapshot);
    let is_open_source = matches!(
        source_snapshot,
        VertsSessionSource::Discover
            | VertsSessionSource::HubShelf { .. }
            | VertsSessionSource::Relay { .. }
            | VertsSessionSource::Hashtag { .. }
            | VertsSessionSource::Hashtags { .. }
            | VertsSessionSource::AudioRef { .. }
    );
    let favorite_relays = crate::stores::relay::nip65::FAVORITE_RELAYS.read().clone();
    let circles: Vec<crate::hooks::UserList> = people_lists
        .read()
        .iter()
        .filter(|l| {
            l.kind == nostrblue_protocol::close_friends::KIND_FOLLOW_SET
                && l.identifier != CLOSE_FRIENDS_D_TAG
        })
        .cloned()
        .collect();
    let followed_hashtags: Vec<String> = {
        let mut seen_tags: HashSet<String> = HashSet::new();
        let mut out = Vec::new();
        for list in people_lists.read().iter() {
            if list.kind != INTEREST_LIST && list.kind != INTEREST_SET {
                continue;
            }
            for tag in list.event.tags.iter() {
                if tag.kind() == "t"
                    && let Some(val) = tag.content()
                {
                    let norm = val.trim().trim_start_matches('#').to_ascii_lowercase();
                    if !norm.is_empty() && seen_tags.insert(norm.clone()) {
                        out.push(norm);
                        if out.len() >= 16 {
                            break;
                        }
                    }
                }
            }
            if out.len() >= 16 {
                break;
            }
        }
        out
    };

    // 3-slot warm window indices (`prev`, `current`, `next`).
    let mut visible_slots: Vec<(isize, usize, Event)> = Vec::with_capacity(3);
    if active_idx_val > 0
        && let Some(prev_it) = items_rc.get(active_idx_val - 1)
    {
        visible_slots.push((-1, active_idx_val - 1, prev_it.event.clone()));
    }
    if let Some(cur_it) = items_rc.get(active_idx_val) {
        visible_slots.push((0, active_idx_val, cur_it.event.clone()));
    }
    if let Some(next_it) = items_rc.get(active_idx_val + 1) {
        visible_slots.push((1, active_idx_val + 1, next_it.event.clone()));
    }

    let mut toggle_mute_fn = move || {
        let next = !*is_muted.peek();
        is_muted.set(next);
        autoplay_blocked_notice.set(false);
        spawn(async move {
            update_video_settings(|v| v.verts_muted = next).await;
        });
    };
    let mut toggle_auto_advance_fn = move || {
        let next = !*auto_advance.peek();
        auto_advance.set(next);
        unattended_advances.set(0);
        show_still_watching.set(false);
        if next && *show_top_comment_pref.peek() {
            show_top_comment_pref.set(false);
            top_comment_visible.set(false);
        }
        spawn(async move {
            update_video_settings(|v| {
                v.verts_auto_advance = next;
                if next {
                    v.verts_show_top_comment = false;
                }
            })
            .await;
        });
    };
    let mut toggle_top_comment_fn = move || {
        let next = !*show_top_comment_pref.peek();
        show_top_comment_pref.set(next);
        if !next {
            top_comment_visible.set(false);
        } else if *auto_advance.peek() {
            auto_advance.set(false);
        }
        spawn(async move {
            update_video_settings(|v| {
                v.verts_show_top_comment = next;
                if next {
                    v.verts_auto_advance = false;
                }
            })
            .await;
        });
    };
    let mut toggle_captions_fn = move || {
        let next = !*captions_enabled.peek();
        captions_enabled.set(next);
        if !next {
            active_caption_cue.set(String::new());
        }
        spawn(async move {
            update_video_settings(|v| v.captions_enabled = next).await;
        });
    };
    let mut set_speed_pct_fn = move |pct: u16| {
        playback_speed_pct.set(pct);
        spawn(async move {
            update_video_settings(|v| v.verts_playback_speed_pct = pct).await;
        });
    };
    let mut step_speed_fn = move |delta: isize| {
        let cur = *playback_speed_pct.peek();
        let pos = SPEED_STEPS_PCT
            .iter()
            .position(|&p| p == cur)
            .unwrap_or(2) as isize;
        let next_pos = (pos + delta).clamp(0, (SPEED_STEPS_PCT.len() - 1) as isize) as usize;
        let next_pct = SPEED_STEPS_PCT[next_pos];
        set_speed_pct_fn(next_pct);
        toast.info(
            format!("Speed {}", format_speed_short(next_pct)),
            ToastOptions::new(),
        );
    };
    let mut set_prefetch_mode_fn = move |mode: VertsPrefetchMode| {
        prefetch_mode.set(mode);
        spawn(async move {
            update_video_settings(|v| v.verts_prefetch_mode = mode).await;
        });
    };
    let mut toggle_unseen_first_fn = move || {
        let next = !*unseen_first.peek();
        unseen_first.set(next);
        caught_up_dismissed.set(false);
        // Live tail-only reorder so active playback is never interrupted!
        let src_ok = source_supports_unseen_first(&source.peek());
        let cur_idx = *current_index.peek();
        let cur_items = (**items.peek()).clone();
        if src_ok && cur_idx + 1 < cur_items.len() {
            let mut prefix = cur_items[..=cur_idx].to_vec();
            let mut tail = cur_items[cur_idx + 1..].to_vec();
            if next {
                let (ordered_tail, tail_boundary) = partition_unseen_first(tail, true);
                prefix.extend(ordered_tail);
                seen_boundary_index.set(tail_boundary.map(|b| cur_idx + 1 + b));
            } else {
                tail.sort_compact_by_key(|it| std::cmp::Reverse(it.sort_timestamp()));
                prefix.extend(tail);
                seen_boundary_index.set(None);
            }
            items.set(Rc::new(prefix));
        } else if !next {
            seen_boundary_index.set(None);
        }
        spawn(async move {
            update_video_settings(|v| v.verts_unseen_first = next).await;
        });
    };
    let mut reset_seen_history_fn = move || {
        clear_seen_verts();
        seen_boundary_index.set(None);
        caught_up_dismissed.set(false);
        toast.success(
            "Cleared watched shorts history".to_string(),
            ToastOptions::new(),
        );
        if *unseen_first.peek() {
            manual_refresh_count.with_mut(|n| *n = n.saturating_add(1));
        }
    };
    let toggle_play_pause_active = move || {
        let target_id = items
            .peek()
            .get(*current_index.peek())
            .map(|it| format!("verts-slot-{}", &it.event.id.to_hex()[..12]))
            .unwrap_or_default();
        if target_id.is_empty() {
            return;
        }
        if *bridge_ready.peek() {
            send_stage_cmd(StageCmd::TogglePlayPause { dom_id: target_id });
        } else {
            spawn(async move {
                let res = crate::components::video::video_toggle_play_pause(&target_id).await;
                set_paused_state(res == "paused");
            });
        }
    };

    let toggle_bookmark_fn = {
        let b_ref = active_identity.clone();
        move || {
            if !*nostr_client::HAS_SIGNER.peek() || b_ref.is_empty() {
                return;
            }
            let target = b_ref.clone();
            let currently = bookmarks::is_bookmarked(&target);
            spawn(async move {
                let res = if currently {
                    bookmarks::unbookmark_event(target).await
                } else {
                    bookmarks::bookmark_event(target).await
                };
                match res {
                    Ok(()) => toast.success(
                        if currently {
                            "Removed bookmark".to_string()
                        } else {
                            "Bookmarked short".to_string()
                        },
                        ToastOptions::new(),
                    ),
                    Err(e) => toast.error(e, ToastOptions::new()),
                }
            });
        }
    };

    let mut switch_source = move |next_src: VertsSessionSource| {
        source_menu_open.set(false);
        settings_menu_open.set(false);
        context_menu_pos.set(None);
        skip_initial_fetch.set(false);
        up_next_loaded.set(false);
        warm_next_ready.set(false);
        seen_boundary_index.set(None);
        caught_up_dismissed.set(false);
        items.set(Rc::new(Vec::new()));
        current_index.set(0);
        source.set(next_src.clone());
        if matches!(
            next_src,
            VertsSessionSource::Following | VertsSessionSource::Discover
        ) {
            let pref_key = if matches!(next_src, VertsSessionSource::Following) {
                "following"
            } else {
                "discover"
            };
            spawn(async move {
                update_video_settings(|v| v.verts_default_source = pref_key.to_string()).await;
            });
        }
    };

    let mut hide_short_session = move |target_ev: Event| {
        let mut cur = (**items.peek()).clone();
        let Some(pos) = cur.iter().position(|it| it.event.id == target_ev.id) else {
            return;
        };
        let removed = cur.remove(pos);
        let cur_idx = *current_index.peek();
        let next_idx = if cur.is_empty() {
            0
        } else if pos < cur_idx {
            cur_idx.saturating_sub(1)
        } else {
            cur_idx.min(cur.len().saturating_sub(1))
        };
        items.set(Rc::new(cur));
        current_index.set(next_idx);
        if !*is_desktop_viewport.peek() {
            panel_user_toggled.set(true);
            panel_open.set(false);
        }
        last_hidden_item.set(Some((pos, removed)));
        let tok = undo_hide_guard.bump();
        spawn(async move {
            sleep_ms(6000).await;
            if !undo_hide_guard.is_stale(tok) {
                last_hidden_item.set(None);
            }
        });
    };

    let mut undo_hide_short = move || {
        let _ = undo_hide_guard.bump();
        let Some((orig_pos, item)) = last_hidden_item.peek().clone() else {
            return;
        };
        last_hidden_item.set(None);
        let mut cur = (**items.peek()).clone();
        let insert_at = orig_pos.min(cur.len());
        cur.insert(insert_at, item);
        items.set(Rc::new(cur));
        current_index.set(insert_at);
    };

    let confirm_delete_short = move |del_ev: Event| {
        if *deleting_short.peek() {
            return;
        }
        deleting_short.set(true);
        spawn(async move {
            let mut req = EventDeletionRequest::new().id(del_ev.id);
            if let Some(coord) = del_ev.coordinate() {
                req = req.coordinate(coord);
            }
            let builder = req
                .into_event_builder()
                .tag(Tag::custom("k", vec![del_ev.kind.as_u16().to_string()]));
            match crate::stores::publish_queue::enqueue_builder_tracked(
                builder,
                crate::stores::publish_queue::types::QueueEventType::Other(
                    "delete_video".to_string(),
                ),
            )
            .await
            {
                Ok(_) => {
                    let mut cur = (**items.peek()).clone();
                    if let Some(pos) = cur.iter().position(|it| it.event.id == del_ev.id) {
                        cur.remove(pos);
                        let cur_idx = *current_index.peek();
                        let next_idx = if cur.is_empty() {
                            0
                        } else {
                            cur_idx.min(cur.len().saturating_sub(1))
                        };
                        items.set(Rc::new(cur));
                        current_index.set(next_idx);
                    }
                    pending_delete_event.set(None);
                    if !*is_desktop_viewport.peek() {
                        panel_user_toggled.set(true);
                        panel_open.set(false);
                    }
                    toast.success("Deletion request sent".to_string(), ToastOptions::new());
                }
                Err(e) => {
                    toast.error(format!("Failed to delete short: {e}"), ToastOptions::new());
                }
            }
            deleting_short.set(false);
        });
    };

    let go_back_action = {
        let fallback = back_route.clone();
        move |_| {
            if nav.can_go_back() {
                nav.go_back();
            } else if let Some(ref target) = fallback {
                nav.push(target.clone());
            } else {
                nav.push(crate::route_paths::videos());
            }
        }
    };

    let handle_stage_tap = move |evt: MouseEvent| {
        if context_menu_pos.peek().is_some() {
            context_menu_pos.set(None);
            return;
        }
        if *pinned_immersive.peek() {
            pinned_immersive.set(false);
            return;
        }
        if *peek_mode.peek() {
            peek_mode.set(false);
            return;
        }
        unattended_advances.set(0);
        show_still_watching.set(false);
        let now = now_millis();
        let prev = *last_tap_ms.peek();
        if now.saturating_sub(prev) <= DOUBLE_TAP_WINDOW_MS {
            last_tap_ms.set(0);
            let _ = tap_guard.bump();
            // Double-tap always likes and never accidentally unlikes!
            trigger_like(false);
            let coords = evt.element_coordinates();
            let seq = *heart_burst_seq.peek() + 1;
            heart_burst_seq.set(seq);
            heart_bursts.with_mut(|v| {
                if v.len() >= 6 {
                    v.remove(0);
                }
                v.push((seq, coords.x, coords.y));
            });
            spawn(async move {
                sleep_ms(740).await;
                heart_bursts.with_mut(|v| v.retain(|(id, _, _)| *id != seq));
            });
        } else {
            last_tap_ms.set(now);
            let tok = tap_guard.bump();
            spawn(async move {
                sleep_ms(DOUBLE_TAP_WINDOW_MS as u32).await;
                if !tap_guard.is_stale(tok) {
                    toggle_play_pause_active();
                }
            });
        }
    };

    let chrome_hidden = *peek_mode.read() || *pinned_immersive.read();
    let loop_video_val = !auto_adv_val;
    let revealed_cw_snapshot = revealed_cw_ids.read().clone();
    let stale_map = stale_failover_by_dom.read().clone();
    let dims_map = detected_dims_by_dom.read().clone();
    let abandoned_prev = *abandoned_prev_idx.read();
    let active_frame_dims = dims_map
        .get(&active_dom_id)
        .copied()
        .or_else(|| active_parsed.as_ref().and_then(|p| p.dimensions));

    let rendered_slots: Vec<VertsSlotRender> = visible_slots
        .into_iter()
        .map(|(rel_offset, slot_idx, slot_ev)| {
            let is_cur = rel_offset == 0;
            let slot_parsed = get_parsed(&slot_ev);
            let slot_id_hex = slot_ev.id.to_hex();
            let slot_dom_id = format!("verts-slot-{}", &slot_id_hex[..12]);
            let slot_ident = video_identity_key(&slot_ev);
            let cw_reason = slot_parsed.content_warning.clone();
            let cw_labels = slot_parsed.content_warning_labels.clone();
            let cw_locked = cw_reason.is_some()
                && cw_policy != SensitiveContentPolicy::Show
                && !revealed_cw_snapshot.contains(&slot_id_hex);
            let slot_active = is_cur && !modal_blocks_playback && !cw_locked && !hidden_val;
            let preload_mode = if hidden_val && !is_cur {
                VideoPreloadMode::MetadataOnly
            } else {
                match rel_offset {
                    0 => VideoPreloadMode::Active,
                    1 if warm_next_val && !rapid_swipe_val => VideoPreloadMode::WarmNext,
                    // On Android (`mobile_platform`) or abandoned skips, demote `prev`
                    // immediately to `MetadataOnly` so <= 2 decoders remain bound.
                    -1 if !cfg!(feature = "mobile_platform")
                        && abandoned_prev != Some(slot_idx) =>
                    {
                        VideoPreloadMode::WarmPrev
                    }
                    _ => VideoPreloadMode::MetadataOnly,
                }
            };
            let override_url = slot_parsed
                .primary_url
                .as_deref()
                .and_then(verts_prefetch::lookup_slot_override_url);
            let stale_nonce = stale_map.get(&slot_dom_id).copied().unwrap_or(0);
            let detected_dim = dims_map.get(&slot_dom_id).copied();
            VertsSlotRender {
                rel_offset,
                is_cur,
                cw_id: slot_id_hex.clone(),
                slot_id_hex,
                slot_dom_id,
                slot_ident,
                slot_parsed,
                cw_reason,
                cw_labels,
                cw_policy,
                cw_locked,
                slot_active,
                preload_mode,
                override_url,
                stale_failover_nonce: stale_nonce,
                detected_dimensions_override: detected_dim,
            }
        })
        .collect();

    let unseen_first_val = *unseen_first.read();
    let show_caught_up_banner = supports_unseen
        && unseen_first_val
        && !*caught_up_dismissed.read()
        && !chrome_hidden
        && seen_boundary_index
            .read()
            .is_some_and(|boundary| active_idx_val >= boundary);
    let can_zap_active = author_lud16.is_some() || author_lud06.is_some();
    let active_route_id = active_event
        .as_ref()
        .map(|ev| video_route_id(ev, &[]))
        .unwrap_or_default();
    let ambient_thumb = active_parsed.as_ref().and_then(|p| p.thumbnail.clone());
    let top_comment_vis_val = *top_comment_visible.read() && !chrome_hidden;

    let active_dom_for_keys = active_dom_id.clone();
    let stage_cont_for_fs = stage_container_id.clone();
    let toggle_bm_keys = toggle_bookmark_fn.clone();

    rsx! {
        div {
            class: "fixed inset-x-0 top-0 bottom-verts-chrome sm:bottom-[var(--persistent-player-offset,0px)] z-40 bg-black text-white flex overflow-hidden select-none outline-none",
            "data-verts-stage": "true",
            tabindex: "0",
            onkeydown: move |e: KeyboardEvent| {
                if e.is_auto_repeating()
                    || *editable_focus_active.peek()
                    || *show_comment_composer.peek()
                    || *show_save_list_modal.peek()
                {
                    return;
                }
                match e.key() {
                    Key::ArrowDown => {
                        e.prevent_default();
                        e.stop_propagation();
                        step_next(true);
                    }
                    Key::ArrowUp => {
                        e.prevent_default();
                        e.stop_propagation();
                        step_prev();
                    }
                    Key::ArrowLeft => {
                        e.prevent_default();
                        e.stop_propagation();
                        if !active_dom_for_keys.is_empty() {
                            send_stage_cmd(StageCmd::Seek {
                                dom_id: active_dom_for_keys.clone(),
                                fraction: None,
                                delta_secs: Some(-5.0),
                                secs: None,
                            });
                        }
                    }
                    Key::ArrowRight => {
                        e.prevent_default();
                        e.stop_propagation();
                        if !active_dom_for_keys.is_empty() {
                            send_stage_cmd(StageCmd::Seek {
                                dom_id: active_dom_for_keys.clone(),
                                fraction: None,
                                delta_secs: Some(5.0),
                                secs: None,
                            });
                        }
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("j") => {
                        e.prevent_default();
                        e.stop_propagation();
                        step_next(true);
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("k") => {
                        e.prevent_default();
                        e.stop_propagation();
                        step_prev();
                    }
                    Key::Character(ref s) if s == " " => {
                        e.prevent_default();
                        e.stop_propagation();
                        toggle_play_pause_active();
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("m") => {
                        e.prevent_default();
                        e.stop_propagation();
                        toggle_mute_fn();
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("l") => {
                        e.prevent_default();
                        e.stop_propagation();
                        trigger_like(true);
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("r") => {
                        e.prevent_default();
                        e.stop_propagation();
                        trigger_repost();
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("z") && can_zap_active => {
                        e.prevent_default();
                        e.stop_propagation();
                        show_zap_modal.set(true);
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("s") => {
                        e.prevent_default();
                        e.stop_propagation();
                        show_share_modal.set(true);
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("b") => {
                        e.prevent_default();
                        e.stop_propagation();
                        toggle_bm_keys();
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("a") => {
                        e.prevent_default();
                        e.stop_propagation();
                        toggle_auto_advance_fn();
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("c") => {
                        e.prevent_default();
                        e.stop_propagation();
                        panel_user_toggled.set(true);
                        panel_open.with_mut(|v| *v = !*v);
                    }
                    Key::Character(ref s) if s == "[" => {
                        e.prevent_default();
                        e.stop_propagation();
                        step_speed_fn(-1);
                    }
                    Key::Character(ref s) if s == "]" => {
                        e.prevent_default();
                        e.stop_propagation();
                        step_speed_fn(1);
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("f") => {
                        e.prevent_default();
                        e.stop_propagation();
                        let cid = stage_cont_for_fs.clone();
                        let vid = active_dom_for_keys.clone();
                        spawn(async move {
                            let _ = video_toggle_fullscreen(Some(&cid), &vid).await;
                        });
                    }
                    Key::Escape => {
                        if context_menu_pos.peek().is_some() {
                            e.stop_propagation();
                            context_menu_pos.set(None);
                        } else if *settings_menu_open.peek() {
                            e.stop_propagation();
                            settings_menu_open.set(false);
                        } else if *source_menu_open.peek() {
                            e.stop_propagation();
                            source_menu_open.set(false);
                        } else if *panel_open.peek() {
                            e.stop_propagation();
                            panel_user_toggled.set(true);
                            panel_open.set(false);
                        } else if *pinned_immersive.peek() {
                            e.stop_propagation();
                            pinned_immersive.set(false);
                        }
                    }
                    _ => {}
                }
            },

            // Left / Primary Stage Column
            div {
                id: "{stage_container_id}",
                class: "relative flex-1 h-full flex items-center justify-center bg-black overflow-hidden touch-none",
                onwheel: move |evt: WheelEvent| {
                    evt.prevent_default();
                    let delta_y = evt.delta().strip_units().y;
                    let step = scroll_pager.write().add(delta_y, now_millis(), 55.0, true);
                    if step > 0 {
                        step_next(true);
                    } else if step < 0 {
                        step_prev();
                    }
                },
                oncontextmenu: move |evt: MouseEvent| {
                    if cfg!(feature = "mobile_platform") {
                        return;
                    }
                    evt.prevent_default();
                    let pt = evt.client_coordinates();
                    source_menu_open.set(false);
                    settings_menu_open.set(false);
                    context_menu_pos.set(Some((pt.x, pt.y)));
                },

                // Desktop ambient dimmed blurred backdrop (respects `prefers-reduced-motion`)
                if let Some(ref thumb) = ambient_thumb {
                    div {
                        class: "hidden lg:block motion-reduce:hidden absolute inset-0 overflow-hidden pointer-events-none select-none",
                        aria_hidden: "true",
                        img {
                            src: "{thumb}",
                            alt: "",
                            class: "w-full h-full object-cover opacity-35 blur-3xl scale-110 transition-opacity duration-300",
                        }
                        div { class: "absolute inset-0 bg-black/45" }
                    }
                }

                VertsTopChrome {
                    hidden: chrome_hidden,
                    is_authenticated,
                    is_open_source,
                    supports_unseen_first: supports_unseen,
                    wot_only,
                    unseen_first: unseen_first_val,
                    auto_advance: auto_adv_val,
                    show_top_comment: *show_top_comment_pref.read(),
                    prefetch_mode: prefetch_mode_val,
                    playback_speed_pct: speed_pct_val,
                    captions_enabled: captions_enabled_val,
                    active_has_captions,
                    is_muted: is_muted_val,
                    wake_lock_supported: wake_sup_val,
                    keep_screen_on: keep_on_val,
                    source_snapshot: source_snapshot.clone(),
                    source_menu_open,
                    settings_menu_open,
                    user_video_lists: user_video_lists.read().clone(),
                    circles,
                    followed_hashtags,
                    favorite_relays,
                    on_back: go_back_action,
                    on_switch_source: switch_source,
                    on_refresh: move |_| {
                        manual_refresh_count.with_mut(|n| *n = n.saturating_add(1))
                    },
                    on_toggle_unseen_first: move |_| toggle_unseen_first_fn(),
                    on_reset_seen_history: move |_| reset_seen_history_fn(),
                    on_set_prefetch_mode: set_prefetch_mode_fn,
                    on_set_speed_pct: set_speed_pct_fn,
                    on_toggle_auto_advance: move |_| toggle_auto_advance_fn(),
                    on_toggle_top_comment: move |_| toggle_top_comment_fn(),
                    on_toggle_captions: move |_| toggle_captions_fn(),
                    on_toggle_keep_screen_on: move |_| keep_screen_on.with_mut(|v| *v = !*v),
                    on_toggle_mute: move |_| toggle_mute_fn(),
                }

                // Quiet dismissible "All caught up" banner when entering already-seen shorts
                if show_caught_up_banner {
                    div {
                        class: "absolute top-[calc(var(--safe-area-top,env(safe-area-inset-top,0px))+60px)] inset-x-3 z-25 flex justify-center pointer-events-none",
                        "data-verts-no-swipe": "",
                        div {
                            class: "pointer-events-auto inline-flex items-center gap-2 px-3 py-1.5 rounded-full bg-zinc-950/85 border border-white/15 text-xs text-white/90 backdrop-blur-md shadow-lg max-w-full",
                            onclick: move |e| e.stop_propagation(),
                            span { class: "truncate", "All caught up — showing earlier shorts" }
                            button {
                                r#type: "button",
                                class: "px-2 py-0.5 rounded-full bg-white/15 hover:bg-white/25 text-white font-semibold transition shrink-0 cursor-pointer",
                                onclick: move |_| {
                                    caught_up_dismissed.set(true);
                                    manual_refresh_count.with_mut(|n| *n = n.saturating_add(1));
                                },
                                "Refresh"
                            }
                            button {
                                r#type: "button",
                                class: "px-2 py-0.5 rounded-full bg-white/10 hover:bg-white/20 text-white/85 font-medium transition shrink-0 cursor-pointer",
                                onclick: move |_| toggle_unseen_first_fn(),
                                "Newest"
                            }
                            button {
                                r#type: "button",
                                aria_label: "Dismiss caught up notice",
                                class: "p-0.5 rounded-full text-white/60 hover:text-white transition shrink-0 cursor-pointer",
                                onclick: move |_| caught_up_dismissed.set(true),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                }

                // Main Stage Content (Loading / Error / Empty / Theatre Stage + Beside Rail)
                if *loading.read() && items_rc.is_empty() {
                    div { class: "relative z-10 flex flex-col items-center justify-center gap-3 text-white/80",
                        SpinnerIcon { class: "w-8 h-8 animate-spin".to_string() }
                        p { class: "text-sm", "Loading shorts..." }
                    }
                } else if let Some(err) = load_error.read().as_ref() {
                    div { class: "relative z-10 max-w-sm px-6 text-center space-y-3",
                        div { class: "w-14 h-14 mx-auto rounded-full bg-white/10 flex items-center justify-center",
                            AlertTriangleIcon { class: "w-7 h-7 text-amber-400".to_string() }
                        }
                        h3 { class: "text-lg font-semibold", "Unable to load shorts" }
                        p { class: "text-sm text-white/70", "{err}" }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-2 px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium cursor-pointer",
                            onclick: move |_| switch_source(source_snapshot.clone()),
                            RefreshIcon { class: "w-4 h-4".to_string() }
                            span { "Try Again" }
                        }
                    }
                } else if items_rc.is_empty() {
                    div { class: "relative z-10 max-w-sm px-6 text-center space-y-3",
                        div { class: "w-14 h-14 mx-auto rounded-full bg-white/10 flex items-center justify-center",
                            VideoIcon { class: "w-7 h-7 text-white/60".to_string() }
                        }
                        h3 { class: "text-lg font-semibold", "No shorts available" }
                        if let Some(msg) = empty_message.read().as_ref() {
                            p { class: "text-sm text-white/70", "{msg}" }
                        }
                        if matches!(source_snapshot, VertsSessionSource::Following) {
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium cursor-pointer",
                                onclick: move |_| switch_source(VertsSessionSource::Discover),
                                "Browse Discover"
                            }
                        }
                    }
                } else {
                    // Centered Theatre Row: Aspect-adaptive stage frame + dedicated Desktop Action Rail gutter
                    div { class: "relative z-10 w-full h-full flex items-center justify-center lg:gap-4 lg:px-4",
                        div { class: stage_frame_class(active_frame_dims),
                            VertsSlotStage {
                                slots: rendered_slots,
                                is_muted: is_muted_val,
                                loop_video: loop_video_val,
                                captions_enabled: captions_enabled_val,
                                playback_rate: playback_rate_val,
                                external_bridge: bridge_ready_val,
                                on_stage_tap: handle_stage_tap,
                                on_playing: move |is_cur| {
                                    if is_cur {
                                        active_first_frame_painted.set(true);
                                        warm_next_ready.set(true);
                                        consecutive_broken_skips.set(0);
                                        set_paused_state(false);
                                    }
                                },
                                on_pause: move |is_cur| {
                                    if is_cur {
                                        set_paused_state(true);
                                    }
                                },
                                on_ended: move |is_cur| {
                                    if is_cur && *auto_advance.peek() && !hold_auto_advance_now() {
                                        let count = *unattended_advances.peek() + 1;
                                        if count >= AUTO_ADVANCE_BUDGET {
                                            show_still_watching.set(true);
                                        } else {
                                            unattended_advances.set(count);
                                            step_next(false);
                                        }
                                    }
                                },
                                on_autoplay_blocked: move |is_cur| {
                                    if is_cur {
                                        is_muted.set(true);
                                        autoplay_blocked_notice.set(true);
                                    }
                                },
                                on_all_failed: move |(is_cur, reason): (bool, String)| {
                                    // Session-only confirmed 404/410 auto-skip (never on 401/403),
                                    // guarded one-shot per active video so duplicate errors never double-skip.
                                    if is_cur
                                        && *auto_advance.peek()
                                        && !hold_auto_advance_now()
                                        && reason.starts_with("404:")
                                    {
                                        let Some(cur_id) = items
                                            .peek()
                                            .get(*current_index.peek())
                                            .map(|it| it.event.id.to_hex())
                                        else {
                                            return;
                                        };
                                        if !session_404_skipped_ids.write().insert(cur_id.clone()) {
                                            return;
                                        }
                                        let count = *consecutive_broken_skips.peek();
                                        if count < MAX_CONSECUTIVE_BROKEN_SKIPS {
                                            consecutive_broken_skips.set(count + 1);
                                            let tok = broken_skip_guard.bump();
                                            spawn(async move {
                                                sleep_ms(1500).await;
                                                let still_same_active = items
                                                    .peek()
                                                    .get(*current_index.peek())
                                                    .is_some_and(|it| it.event.id.to_hex() == cur_id);
                                                if still_same_active
                                                    && !broken_skip_guard.is_stale(tok)
                                                    && *auto_advance.peek()
                                                    && !hold_auto_advance_now()
                                                {
                                                    step_next(false);
                                                }
                                            });
                                        }
                                    }
                                },
                                on_skip: move |_| step_next(true),
                                on_reveal_cw: move |cw_id| {
                                    revealed_cw_ids.write().insert(cw_id);
                                },
                                on_captions_available: move |avail| {
                                    active_has_captions_sig.set(avail);
                                },
                                on_captions_resolved: move |(dom_id, tracks)| {
                                    resolved_caption_tracks.with_mut(|m| {
                                        if m.len() > 12 {
                                            m.clear();
                                        }
                                        m.insert(dom_id, tracks);
                                    });
                                },
                            }

                            // Persistent clickable amber CW pill after revealing a sensitive short
                            if active_has_cw && !active_cw_locked && !chrome_hidden {
                                button {
                                    r#type: "button",
                                    "data-verts-no-swipe": "",
                                    class: "absolute top-[calc(var(--safe-area-top,env(safe-area-inset-top,0px))+64px)] left-3 z-25 inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-amber-500/20 hover:bg-amber-500/35 border border-amber-400/40 text-amber-200 text-[11px] font-semibold backdrop-blur-md transition cursor-pointer",
                                    onclick: move |e| {
                                        e.stop_propagation();
                                        show_cw_details.set(true);
                                    },
                                    EyeOffIcon { class: "w-3 h-3".to_string() }
                                    span { "CW" }
                                }
                            }

                            // Opt-in dismissible Top-Comment loop overlay
                            if let Some(ref ev) = active_event {
                                VertsTopCommentOverlay {
                                    event: ev.clone(),
                                    visible: top_comment_vis_val,
                                    on_open_comments: move |_| {
                                        top_comment_visible.set(false);
                                        panel_tab.set(SidePanelTab::Comments);
                                        panel_user_toggled.set(true);
                                        panel_open.set(true);
                                    },
                                    on_dismiss: {
                                        let dismiss_id = active_id_hex.clone();
                                        move |_| {
                                            top_comment_visible.set(false);
                                            top_comment_dismissed_id.set(dismiss_id.clone());
                                        }
                                    },
                                }
                            }

                            // 300ms debounced center Pause badge + quick-toggles
                            if *show_paused_badge.read() && !chrome_hidden {
                                div {
                                    class: "absolute inset-0 z-15 flex flex-col items-center justify-center gap-3 pointer-events-none",
                                    div {
                                        class: "pointer-events-auto inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-black/65 border border-white/15 backdrop-blur-md text-xs",
                                        "data-verts-no-swipe": "",
                                        onclick: move |e| e.stop_propagation(),
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full hover:bg-white/15 transition cursor-pointer",
                                            onclick: move |_| toggle_mute_fn(),
                                            if is_muted_val {
                                                VolumeXIcon { class: "w-3.5 h-3.5".to_string() }
                                                span { "Muted" }
                                            } else {
                                                VolumeIcon { class: "w-3.5 h-3.5".to_string() }
                                                span { "Sound" }
                                            }
                                        }
                                        span { class: "text-white/25", "·" }
                                        button {
                                            r#type: "button",
                                            class: "px-2 py-0.5 rounded-full hover:bg-white/15 font-semibold tabular-nums transition cursor-pointer",
                                            onclick: move |_| step_speed_fn(1),
                                            "{format_speed_short(speed_pct_val)}"
                                        }
                                        if active_has_captions {
                                            span { class: "text-white/25", "·" }
                                            button {
                                                r#type: "button",
                                                class: if captions_enabled_val {
                                                    "px-2 py-0.5 rounded-full bg-white text-black font-bold transition cursor-pointer"
                                                } else {
                                                    "px-2 py-0.5 rounded-full hover:bg-white/15 font-semibold transition cursor-pointer"
                                                },
                                                onclick: move |_| toggle_captions_fn(),
                                                "CC"
                                            }
                                        }
                                    }
                                    div { class: "w-16 h-16 rounded-full bg-black/55 backdrop-blur-md flex items-center justify-center text-white shadow-xl",
                                        PlayIcon { class: "w-8 h-8 ml-0.5".to_string() }
                                    }
                                }
                            } else if *show_unpause_flash.read() && !chrome_hidden {
                                div { class: "absolute inset-0 z-15 flex items-center justify-center pointer-events-none",
                                    div { class: "w-14 h-14 rounded-full bg-black/45 backdrop-blur-md flex items-center justify-center text-white nb-unpause-flash",
                                        PauseIcon { class: "w-7 h-7".to_string() }
                                    }
                                }
                            }

                            // Tap-position-anchored elastic double-tap heart bursts
                            for (burst_id, bx, by) in heart_bursts.read().iter().copied() {
                                div {
                                    key: "hb-{burst_id}",
                                    class: "absolute z-25 pointer-events-none nb-heart-burst",
                                    style: format!("left: {bx:.0}px; top: {by:.0}px;"),
                                    HeartIcon {
                                        class: "w-20 h-20 text-red-500 drop-shadow-lg".to_string(),
                                        filled: true,
                                    }
                                }
                            }

                            // Tap-to-unmute pill when browser blocks unmuted autoplay
                            if *autoplay_blocked_notice.read() && is_muted_val && !chrome_hidden {
                                button {
                                    r#type: "button",
                                    "data-verts-no-swipe": "",
                                    class: "absolute top-[calc(var(--safe-area-top,env(safe-area-inset-top,0px))+64px)] left-1/2 -translate-x-1/2 z-25 inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-black/70 hover:bg-black/85 border border-white/20 text-white text-xs font-medium backdrop-blur-md transition cursor-pointer",
                                    onclick: move |e| {
                                        e.stop_propagation();
                                        toggle_mute_fn();
                                    },
                                    VolumeXIcon { class: "w-3.5 h-3.5".to_string() }
                                    span { "Tap for sound" }
                                }
                            }

                            // "Still watching?" unattended auto-advance guardrail pill
                            if *show_still_watching.read() {
                                div {
                                    class: "absolute inset-0 z-30 bg-black/70 backdrop-blur-md flex flex-col items-center justify-center p-6 text-center gap-3",
                                    "data-verts-no-swipe": "",
                                    onclick: move |e| e.stop_propagation(),
                                    PauseIcon { class: "w-10 h-10 text-white/80".to_string() }
                                    p { class: "text-base font-semibold", "Still watching?" }
                                    p { class: "text-xs text-white/70", "Auto-advance paused after 10 shorts." }
                                    button {
                                        r#type: "button",
                                        class: "px-5 py-2 rounded-full bg-primary text-primary-foreground text-sm font-semibold cursor-pointer",
                                        onclick: move |_| step_next(true),
                                        "Keep watching"
                                    }
                                }
                            }

                            // High-contrast frosted WebVTT subtitle pill (positioned cleanly above metadata)
                            VertsSubtitlePill {
                                cue_text: active_caption_cue.read().clone(),
                                hidden: chrome_hidden || !captions_enabled_val,
                                top_comment_visible: top_comment_vis_val,
                            }

                            // Bottom Metadata Overlay & Mobile-Only Action Rail
                            if let Some(ref parsed) = active_parsed {
                                div {
                                    class: if chrome_hidden {
                                        "absolute inset-x-0 bottom-0 z-20 px-4 pb-8 sm:pb-6 pt-20 bg-gradient-to-t from-black/85 via-black/40 to-transparent opacity-0 pointer-events-none transition-opacity duration-200"
                                    } else {
                                        "absolute inset-x-0 bottom-0 z-20 px-4 pb-8 sm:pb-6 pt-20 bg-gradient-to-t from-black/85 via-black/40 to-transparent opacity-100 transition-opacity duration-200 pointer-events-none"
                                    },
                                    div { class: "flex items-end justify-between gap-3",
                                        VertsMetadataOverlay {
                                            active_event_id_hex: active_id_hex.clone(),
                                            active_author_pk: active_author_pk.clone(),
                                            display_name: display_name.clone(),
                                            author_picture: author_picture.clone(),
                                            reposter_pubkey: active_reposter_pk.clone(),
                                            parsed: Rc::clone(parsed),
                                            is_open_source,
                                            is_own_short,
                                            show_follow_badge: has_signer
                                                && !is_own_short
                                                && !*follow_action.is_following.read()
                                                && !*follow_action.is_loading.read(),
                                            just_followed: just_followed_pk
                                                .read()
                                                .as_deref()
                                                == Some(active_author_pk.as_str()),
                                            follow_disabled: follow_action.disabled(),
                                            on_follow: {
                                                let pk_to_follow = active_author_pk.clone();
                                                move |_| {
                                                    follow_action.toggle.call(());
                                                    just_followed_pk.set(Some(pk_to_follow.clone()));
                                                    let tok = follow_badge_guard.bump();
                                                    spawn(async move {
                                                        sleep_ms(1000).await;
                                                        if !follow_badge_guard.is_stale(tok) {
                                                            just_followed_pk.set(None);
                                                        }
                                                    });
                                                }
                                            },
                                            on_open_creator: move |_| {
                                                panel_tab.set(SidePanelTab::Creator);
                                                panel_user_toggled.set(true);
                                                panel_open.set(true);
                                            },
                                            on_select_hashtag: move |tag| {
                                                switch_source(VertsSessionSource::Hashtag { tag });
                                            },
                                            on_open_series: move |coord: String| {
                                                spawn(async move {
                                                    if let Some(set) =
                                                        fetch_video_curation_set_by_coord(&coord)
                                                            .await
                                                    {
                                                        switch_source(
                                                            VertsSessionSource::VideoList {
                                                                naddr: set.naddr,
                                                                title: set.title,
                                                                coords: set.video_coords,
                                                                event_ids: set.video_event_ids,
                                                            },
                                                        );
                                                    } else {
                                                        toast.info(
                                                            "Series list could not be loaded"
                                                                .to_string(),
                                                            ToastOptions::new(),
                                                        );
                                                    }
                                                });
                                            },
                                            on_select_audio_ref: move |aref: VideoAudioRef| {
                                                switch_source(VertsSessionSource::AudioRef {
                                                    event_id: aref.event_id,
                                                    label: "Original Sound".to_string(),
                                                });
                                            },
                                            on_open_details: move |_| {
                                                panel_tab.set(SidePanelTab::Details);
                                                panel_user_toggled.set(true);
                                                panel_open.set(true);
                                            },
                                        }

                                        // Mobile `< 1024px` overlaid action rail
                                        div { class: "lg:hidden shrink-0",
                                            VertsActionRail {
                                                interaction: interaction_snap.clone(),
                                                displayed_comments,
                                                has_signer,
                                                can_zap: can_zap_active,
                                                is_bookmarked,
                                                active_identity: active_identity.clone(),
                                                active_id_hex: active_id_hex.clone(),
                                                parsed: Rc::clone(parsed),
                                                desktop_beside: false,
                                                on_like: move |_| trigger_like(true),
                                                on_open_comments: move |_| {
                                                    panel_tab.set(SidePanelTab::Comments);
                                                    panel_user_toggled.set(true);
                                                    panel_open.set(true);
                                                },
                                                on_repost: move |_| trigger_repost(),
                                                on_open_zap: move |_| show_zap_modal.set(true),
                                                on_toggle_bookmark: {
                                                    let bm = toggle_bookmark_fn.clone();
                                                    move |_| bm()
                                                },
                                                on_open_share: move |_| show_share_modal.set(true),
                                                on_open_details: move |_| {
                                                    panel_tab.set(SidePanelTab::Details);
                                                    panel_user_toggled.set(true);
                                                    panel_open.set(true);
                                                },
                                            }
                                        }
                                    }
                                }

                                VertsScrubber {
                                    hidden: chrome_hidden,
                                    on_seek_fraction: {
                                        let dom = active_dom_id.clone();
                                        move |frac| {
                                            if !dom.is_empty() {
                                                send_stage_cmd(StageCmd::Seek {
                                                    dom_id: dom.clone(),
                                                    fraction: Some(frac),
                                                    delta_secs: None,
                                                    secs: None,
                                                });
                                            }
                                        }
                                    },
                                    on_scrub_state: move |scrubbing| {
                                        send_stage_cmd(StageCmd::SetScrubbing { scrubbing });
                                    },
                                }
                            }

                            // Inline bottom pagination pill when reaching tail while loading more
                            if *loading_more.read() && active_idx_val + 1 >= items_rc.len() {
                                div {
                                    class: "absolute bottom-6 left-1/2 -translate-x-1/2 z-30 inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-black/75 border border-white/15 text-xs text-white/90 backdrop-blur-md pointer-events-none",
                                    SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                    span { "Loading more shorts..." }
                                }
                            }
                        }

                        // Desktop (`lg+`) dedicated 64px Action Rail gutter BESIDE the video frame
                        if let Some(ref parsed) = active_parsed
                            && !chrome_hidden
                        {
                            div { class: "hidden lg:flex w-16 self-end pb-8 justify-center shrink-0",
                                VertsActionRail {
                                    interaction: interaction_snap.clone(),
                                    displayed_comments,
                                    has_signer,
                                    can_zap: can_zap_active,
                                    is_bookmarked,
                                    active_identity: active_identity.clone(),
                                    active_id_hex: active_id_hex.clone(),
                                    parsed: Rc::clone(parsed),
                                    desktop_beside: true,
                                    on_like: move |_| trigger_like(true),
                                    on_open_comments: move |_| {
                                        panel_tab.set(SidePanelTab::Comments);
                                        panel_user_toggled.set(true);
                                        panel_open.set(true);
                                    },
                                    on_repost: move |_| trigger_repost(),
                                    on_open_zap: move |_| show_zap_modal.set(true),
                                    on_toggle_bookmark: {
                                        let bm = toggle_bookmark_fn.clone();
                                        move |_| bm()
                                    },
                                    on_open_share: move |_| show_share_modal.set(true),
                                    on_open_details: move |_| {
                                        panel_tab.set(SidePanelTab::Details);
                                        panel_user_toggled.set(true);
                                        panel_open.set(true);
                                    },
                                }
                            }
                        }
                    }

                    // Desktop Prev / Next navigation arrows outside the theatre stage
                    div {
                        class: "hidden lg:flex flex-col gap-3 absolute right-5 top-1/2 -translate-y-1/2 z-30",
                        "data-verts-no-swipe": "",
                        if active_idx_val > 0 {
                            button {
                                r#type: "button",
                                aria_label: "Previous short",
                                title: "Previous short (↑ / K)",
                                class: "w-11 h-11 rounded-full bg-white/15 hover:bg-white/25 backdrop-blur-md flex items-center justify-center text-white transition cursor-pointer",
                                onclick: move |_| step_prev(),
                                ChevronUpIcon { class: "w-5 h-5".to_string() }
                            }
                        }
                        if active_idx_val + 1 < items_rc.len() || *has_more.read() {
                            button {
                                r#type: "button",
                                aria_label: "Next short",
                                title: "Next short (↓ / J)",
                                class: "w-11 h-11 rounded-full bg-white/15 hover:bg-white/25 backdrop-blur-md flex items-center justify-center text-white transition cursor-pointer",
                                onclick: move |_| step_next(true),
                                if *loading_more.read() && active_idx_val + 1 >= items_rc.len() {
                                    SpinnerIcon { class: "w-5 h-5 animate-spin".to_string() }
                                } else {
                                    ChevronDownIcon { class: "w-5 h-5".to_string() }
                                }
                            }
                        }
                    }
                }

                // Undo pill for session "Show less / Hide"
                if last_hidden_item.read().is_some() {
                    div {
                        class: "absolute bottom-6 left-1/2 -translate-x-1/2 z-35 inline-flex items-center gap-3 px-4 py-2 rounded-full bg-zinc-950/95 border border-white/15 text-xs text-white shadow-2xl backdrop-blur-xl",
                        "data-verts-no-swipe": "",
                        onclick: move |e| e.stop_propagation(),
                        span { "Hidden from this session" }
                        button {
                            r#type: "button",
                            class: "font-semibold text-primary hover:underline cursor-pointer",
                            onclick: move |_| undo_hide_short(),
                            "Undo"
                        }
                    }
                }

                // Desktop right-click context menu (`!mobile_platform`)
                if !cfg!(feature = "mobile_platform")
                    && let Some((cx, cy)) = *context_menu_pos.read()
                {
                    VertsContextMenu {
                        open: true,
                        x: cx,
                        y: cy,
                        is_paused: is_paused_val,
                        is_muted: is_muted_val,
                        playback_speed_pct: speed_pct_val,
                        captions_enabled: captions_enabled_val,
                        supports_unseen_first: supports_unseen,
                        unseen_first: unseen_first_val,
                        prefetch_mode: prefetch_mode_val,
                        has_signer,
                        is_own_short,
                        route_id: active_route_id.clone(),
                        on_close: move |_| context_menu_pos.set(None),
                        on_toggle_play: move |_| toggle_play_pause_active(),
                        on_toggle_mute: move |_| toggle_mute_fn(),
                        on_cycle_speed: move |_| step_speed_fn(1),
                        on_toggle_captions: move |_| toggle_captions_fn(),
                        on_toggle_unseen_first: move |_| toggle_unseen_first_fn(),
                        on_cycle_prefetch: move |_| {
                            let next = match *prefetch_mode.peek() {
                                VertsPrefetchMode::Auto => VertsPrefetchMode::WifiOnly,
                                VertsPrefetchMode::WifiOnly => VertsPrefetchMode::Off,
                                VertsPrefetchMode::Off => VertsPrefetchMode::Auto,
                            };
                            set_prefetch_mode_fn(next);
                        },
                        on_open_save_list: move |_| show_save_list_modal.set(true),
                        on_hide_short: {
                            let ev_opt = active_event.clone();
                            move |_| {
                                if let Some(ref ev) = ev_opt {
                                    hide_short_session(ev.clone());
                                }
                            }
                        },
                        on_open_report: move |_| show_report_modal.set(true),
                    }
                }
            }

            // Desktop Side-Docked 3-Tab Panel (`>= 1024px`)
            if panel_open_val && is_desktop_vp {
                if let (Some(ev), Some(parsed)) = (&active_event, &active_parsed) {
                    aside {
                        class: "hidden lg:flex flex-col w-[380px] xl:w-[400px] h-full bg-background text-foreground border-l border-border shrink-0",
                        "data-verts-no-swipe": "",
                        VertsSidePanelBody {
                            event: ev.clone(),
                            parsed: Rc::clone(parsed),
                            interaction: interaction_snap.clone(),
                            displayed_comments,
                            active_tab: *panel_tab.read(),
                            pending_comment_reply,
                            on_comment_count: move |total| thread_comment_total.set(total),
                            cached_muted_posts: cached_muted_posts.read().clone(),
                            cached_blocked_users: cached_blocked_users.read().clone(),
                            cached_muted_words: cached_muted_words.read().clone(),
                            on_tab_change: move |t| panel_tab.set(t),
                            on_close: move |_| {
                                panel_user_toggled.set(true);
                                panel_open.set(false);
                            },
                            on_open_composer: move |_| show_comment_composer.set(true),
                            on_open_save_list: move |_| show_save_list_modal.set(true),
                            on_open_report: move |_| show_report_modal.set(true),
                            on_open_zap: move |_| show_zap_modal.set(true),
                            on_edit_short: move |edit_ev: Event| {
                                set_verts_edit_draft(edit_ev);
                                nav.push(crate::route_paths::video_new_portrait());
                            },
                            on_request_delete_short: move |del_ev: Event| {
                                pending_delete_event.set(Some(del_ev));
                            },
                            on_hide_short: move |hide_ev: Event| hide_short_session(hide_ev),
                            on_select_hashtag: move |tag| {
                                switch_source(VertsSessionSource::Hashtag { tag });
                            },
                            on_select_creator_video: move |(pk, name, list, idx)| {
                                skip_initial_fetch.set(true);
                                source.set(VertsSessionSource::Author {
                                    pubkey: pk,
                                    display_name: name,
                                });
                                items.set(Rc::new(list));
                                current_index.set(idx);
                                has_more.set(true);
                                loading.set(false);
                            },
                        }
                    }
                }
            }

            // Mobile & Tablet Bottom Sheet (`< 1024px`) synced with `VERTS_OVERLAY_OPEN`
            if mobile_sheet_active {
                if let (Some(ev), Some(parsed)) = (&active_event, &active_parsed) {
                    Sheet {
                        open: true,
                        class: "lg:hidden",
                        on_open_change: move |next: bool| {
                            if !next {
                                panel_user_toggled.set(true);
                                panel_open.set(false);
                            }
                        },
                        SheetContent {
                            side: SheetSide::Bottom,
                            class: "bg-background text-foreground rounded-t-2xl border-t border-border max-h-[80dvh] h-[75dvh] p-0 flex flex-col overflow-hidden lg:hidden".to_string(),
                            aria_label: "Short comments and details",
                            VertsSidePanelBody {
                                event: ev.clone(),
                                parsed: Rc::clone(parsed),
                                interaction: interaction_snap.clone(),
                                displayed_comments,
                                active_tab: *panel_tab.read(),
                                pending_comment_reply,
                                on_comment_count: move |total| thread_comment_total.set(total),
                                cached_muted_posts: cached_muted_posts.read().clone(),
                                cached_blocked_users: cached_blocked_users.read().clone(),
                                cached_muted_words: cached_muted_words.read().clone(),
                                on_tab_change: move |t| panel_tab.set(t),
                                on_close: move |_| {
                                    panel_user_toggled.set(true);
                                    panel_open.set(false);
                                },
                                on_open_composer: move |_| {
                                    panel_user_toggled.set(true);
                                    panel_open.set(false);
                                    show_comment_composer.set(true);
                                },
                                on_open_save_list: move |_| {
                                    panel_user_toggled.set(true);
                                    panel_open.set(false);
                                    show_save_list_modal.set(true);
                                },
                                on_open_report: move |_| {
                                    panel_user_toggled.set(true);
                                    panel_open.set(false);
                                    show_report_modal.set(true);
                                },
                                on_open_zap: move |_| {
                                    panel_user_toggled.set(true);
                                    panel_open.set(false);
                                    show_zap_modal.set(true);
                                },
                                on_edit_short: move |edit_ev: Event| {
                                    panel_user_toggled.set(true);
                                    panel_open.set(false);
                                    set_verts_edit_draft(edit_ev);
                                    nav.push(crate::route_paths::video_new_portrait());
                                },
                                on_request_delete_short: move |del_ev: Event| {
                                    panel_user_toggled.set(true);
                                    panel_open.set(false);
                                    pending_delete_event.set(Some(del_ev));
                                },
                                on_hide_short: move |hide_ev: Event| hide_short_session(hide_ev),
                                on_select_hashtag: move |tag| {
                                    panel_user_toggled.set(true);
                                    panel_open.set(false);
                                    switch_source(VertsSessionSource::Hashtag { tag });
                                },
                                on_select_creator_video: move |(pk, name, list, idx)| {
                                    panel_user_toggled.set(true);
                                    panel_open.set(false);
                                    skip_initial_fetch.set(true);
                                    source.set(VertsSessionSource::Author {
                                        pubkey: pk,
                                        display_name: name,
                                    });
                                    items.set(Rc::new(list));
                                    current_index.set(idx);
                                    has_more.set(true);
                                    loading.set(false);
                                },
                            }
                        }
                    }
                }
            }

            // Modals bound to the active short
            if let Some(ev) = active_event {
                VertsModals {
                    active_event: ev,
                    active_parsed,
                    active_author_pk,
                    display_name,
                    author_lud16,
                    author_lud06,
                    show_comment_composer: *show_comment_composer.read(),
                    show_zap_modal: *show_zap_modal.read(),
                    show_share_modal: *show_share_modal.read(),
                    show_report_modal: *show_report_modal.read(),
                    show_save_list_modal: *show_save_list_modal.read(),
                    pending_delete_event: pending_delete_event.read().clone(),
                    deleting_short: *deleting_short.read(),
                    show_cw_details: *show_cw_details.read(),
                    on_close_comment_composer: move |_| show_comment_composer.set(false),
                    on_comment_created: move |new_comment: Event| {
                        show_comment_composer.set(false);
                        pending_comment_reply.set(Some(new_comment));
                        interaction.with_mut(|s| s.comments = s.comments.saturating_add(1));
                    },
                    on_close_zap: move |_| show_zap_modal.set(false),
                    on_close_share: move |_| show_share_modal.set(false),
                    on_close_report: move |_| show_report_modal.set(false),
                    on_close_save_list: move |_| show_save_list_modal.set(false),
                    on_cancel_delete: move |_| pending_delete_event.set(None),
                    on_confirm_delete: confirm_delete_short,
                    on_close_cw_details: move |_| show_cw_details.set(false),
                }
            }
        }
    }
}
