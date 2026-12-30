//! Unified 3-mode short-form vertical video player (`VertsPlayer`):
//! - **Mode A (Main Verts Feed, `/videos/verts`)**: Integrated frosted top chrome
//!   with Feed Switcher (`Following`, `Discover`, People Lists, Video Lists, Favorite
//!   Relays), 1-tap `WotTogglePill`, persisted `Auto` auto-advance toggle (default off =
//!   classic Shorts/TikTok loop), `CC` captions toggle, and Mute toggle.
//! - **Mode B (Contextual Playlist Handoff)**: 0ms launch from `/videos` Shorts,
//!   `/profile` Verts tab, `#hashtag`, or `Kind 30005` Video List via `VERTS_PLAYLIST_HANDOFF`.
//! - **Mode C (Individual Short Permalink — `ShortDetailView`)**: Anchor pinned at
//!   index 0 (never overwritten/reordered), desktop 2-pane layout (`9:16` stage +
//!   right Comments/Details panel open by default), mobile `Sheet`, and lazy Up-Next
//!   continuation on swipe.

use super::loaders::{
    format_count, load_single_video_up_next, load_verts_window_deep, VertsLoadResult, VertsWindow,
    VERTS_WINDOW_LIMIT,
};
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, BookmarkIcon, CheckIcon, ChevronDownIcon, ChevronUpIcon,
    CompassIcon, CopyIcon, ExternalLinkIcon, EyeOffIcon, FilmIcon, FlagIcon, GlobeIcon, HashIcon,
    HeartIcon, ListIcon, MessageCircleIcon, MoreHorizontalIcon, PauseIcon, PlayIcon, PlusIcon,
    RefreshIcon, Repeat2Icon, ShareIcon, SpinnerIcon, UsersIcon, VideoIcon, VolumeIcon,
    VolumeXIcon, XIcon, ZapIcon,
};
use crate::components::video::{
    video_seek_to, video_toggle_play_pause, SaveToVideoListModal, VideoPlaybackSnapshot,
    VideoPreloadMode, VideoSurface, VideoSurfaceMode,
};
use crate::components::{
    CoordinateCommentsSection, PinSaveButton, PopoverBackdrop, ReplyComposer, ReportModal,
    ShareModal, ShareTarget, Sheet, SheetContent, SheetSide, UserAvatar, WotTogglePill, ZapModal,
};
use crate::hooks::{
    use_author_metadata, use_follow_action, use_long_press, use_mute_block_cache,
    use_stale_guard, use_user_lists,
};
use crate::lifecycle::{engagement_port, VideoFeedCacheScope};
use crate::platform::clipboard::copy_to_clipboard;
use crate::platform::timer::sleep_ms;
use crate::platform::timestamp::now_millis;
use crate::stores::social::wot_store;
use crate::stores::ui::back_navigation::{VERTS_OVERLAY_OPEN, VIDEO_CUSTOM_HEADER_ACTIVE};
use crate::stores::ui::settings_store::{update_video_settings, SETTINGS};
use crate::stores::video_store::{
    fetch_user_video_lists, fetch_video_interaction_summary, video_identity_key, VideoCurationSet,
    VideoInteractionSummary, VertsPlaylistHandoff, VertsSessionSource, VIDEO_OPEN_FEED_WOT_ONLY,
};
use crate::stores::{auth_store, bookmarks, nostr_client};
use crate::utils::format::{format_relative_time_or, format_sats_compact, truncate_pubkey};
use crate::utils::list_encryption::get_all_list_members;
use crate::utils::nips::nip19_urls::{profile_route_id, video_route_id};
use crate::utils::pagination::{is_likely_future, is_likely_future_secs, safe_cursor_from_timestamps};
use crate::utils::video_kinds::{
    dedupe_video_events, format_video_duration, is_vertical_video, parse_video_event, ParsedVideo,
    PlaybackPreference, PointerScrollPager, VideoCreditTarget,
};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::{Coordinate, Event, EventId};
use nostrblue_protocol::close_friends::CLOSE_FRIENDS_D_TAG;
use std::collections::HashSet;

const AUTO_ADVANCE_BUDGET: u32 = 10;
const DOUBLE_TAP_WINDOW_MS: u64 = 260;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidePanelTab {
    Comments,
    Details,
}

/// Precomputed per-slot view model so `div { key: "slot-{slot.slot_id_hex}", ... }`
/// sits directly as the root element of `for slot in rendered_slots` (preserving
/// Dioxus keyed diffing instead of wrapping it in a `{ ... rsx! { ... } }` block,
/// which loses `TemplateBody::implicit_key()` and unmounts/remounts every slide).
struct VertsSlotRender {
    is_cur: bool,
    slot_id_hex: String,
    cw_id: String,
    slot_dom_id: String,
    slot_ident: String,
    slot_parsed: ParsedVideo,
    cw_reason: Option<Option<String>>,
    cw_locked: bool,
    slot_active: bool,
    preload_mode: VideoPreloadMode,
    translate_style: String,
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

    // Suppress mobile shell header while full-bleed VertsPlayer is mounted.
    use_effect(move || {
        *VIDEO_CUSTOM_HEADER_ACTIVE.write() = true;
    });
    use_drop(move || {
        *VIDEO_CUSTOM_HEADER_ACTIVE.write() = false;
        *VERTS_OVERLAY_OPEN.write() = false;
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

    let initial_events: Vec<Event> = if let Some(ref ev) = props.single_event {
        vec![ev.clone()]
    } else if let Some(ref ho) = props.handoff {
        ho.events.clone()
    } else {
        Vec::new()
    };
    let initial_idx = props
        .handoff
        .as_ref()
        .map(|h| h.initial_index.min(initial_events.len().saturating_sub(1)))
        .unwrap_or(0);
    let initial_has_more = if is_single_mode {
        true
    } else if let Some(ref ho) = props.handoff {
        ho.has_more
    } else {
        true
    };
    let initial_oldest = props.handoff.as_ref().and_then(|h| h.oldest_timestamp);
    let seeded_from_handoff = props.handoff.is_some() && !initial_events.is_empty();
    let back_route = props
        .handoff
        .as_ref()
        .and_then(|h| h.back_route.clone())
        .or_else(|| props.fallback_back_route.clone());

    let mut source: Signal<VertsSessionSource> = use_signal(move || initial_source);
    let mut events: Signal<Vec<Event>> = use_signal(move || initial_events);
    let mut current_index: Signal<usize> = use_signal(move || initial_idx);
    let mut loading = use_signal(move || !is_single_mode && !seeded_from_handoff);
    let mut loading_more = use_signal(|| false);
    let mut has_more = use_signal(move || initial_has_more);
    let mut oldest_timestamp: Signal<Option<u64>> = use_signal(move || initial_oldest);
    let mut load_error: Signal<Option<String>> = use_signal(|| None);
    let mut empty_message: Signal<Option<String>> = use_signal(|| None);
    let mut skip_initial_fetch = use_signal(move || seeded_from_handoff || is_single_mode);
    let mut up_next_loaded = use_signal(|| false);

    // Persisted playback preferences
    let mut is_muted = use_signal(move || video_prefs.verts_muted);
    let mut auto_advance = use_signal(move || video_prefs.verts_auto_advance);
    let mut captions_enabled = use_signal(move || video_prefs.captions_enabled);
    let mut autoplay_blocked_notice = use_signal(|| false);
    let mut unattended_advances = use_signal(|| 0u32);
    let mut show_still_watching = use_signal(|| false);

    // Warm-next stagger: warm slide `current + 1` once `current` plays or 2.5s elapses.
    let mut warm_next_ready = use_signal(|| false);
    let warm_guard = use_stale_guard();

    // Navigation & gesture state
    let mut drag_offset_y = use_signal(|| 0.0f64);
    let mut touch_start_y = use_signal(|| None::<f64>);
    let mut touch_start_ms = use_signal(|| 0u64);
    let mut scroll_pager = use_signal(PointerScrollPager::default);
    let mut peek_mode = use_signal(|| false);
    let mut is_paused_indicator = use_signal(|| false);
    let mut show_heart_burst = use_signal(|| false);
    let mut revealed_cw_ids: Signal<HashSet<String>> = use_signal(HashSet::new);
    let mut active_snap = use_signal(VideoPlaybackSnapshot::default);

    // Chrome overlays: source menu, mobile bottom Sheet, desktop side panel
    let mut source_menu_open = use_signal(|| false);
    let mut desktop_panel_open = use_signal(move || props.open_panel_by_default_on_desktop);
    let mut mobile_sheet_open = use_signal(|| false);
    let mut panel_tab = use_signal(|| SidePanelTab::Comments);
    let mut show_comment_composer = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);
    let mut show_save_list_modal = use_signal(|| false);

    // Sync mobile sheet with `VERTS_OVERLAY_OPEN` so Escape / Android Back closes it first.
    use_effect(move || {
        let open = *mobile_sheet_open.read();
        if *VERTS_OVERLAY_OPEN.peek() != open {
            *VERTS_OVERLAY_OPEN.write() = open;
        }
    });
    use_effect(move || {
        let global_open = *VERTS_OVERLAY_OPEN.read();
        if !global_open && *mobile_sheet_open.peek() {
            mobile_sheet_open.set(false);
        }
    });

    // User lists for Mode A source switcher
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

    // Primary feed loader (runs on Mode A/B source switches or WoT toggle; skipped when
    // Mode B handoff or Mode C SingleVideo already painted index 0 at 0ms).
    let current_source_val = source.read().clone();
    let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive(
        (&current_source_val, &wot_only, &client_ready, &relays_applied),
        move |(src, wot, ready, r_applied)| {
            if !ready || (*nostr_client::HAS_SIGNER.peek() && !r_applied) {
                return;
            }
            if *skip_initial_fetch.peek() {
                skip_initial_fetch.set(false);
                return;
            }
            if matches!(src, VertsSessionSource::SingleVideo { .. }) {
                return;
            }

            let token = request_guard.bump();
            current_index.set(0);
            has_more.set(true);
            oldest_timestamp.set(None);
            load_error.set(None);
            empty_message.set(None);
            loading.set(true);
            scroll_pager.write().reset();

            let cache_scope: Option<VideoFeedCacheScope> = match &src {
                VertsSessionSource::Following => auth_store::get_pubkey()
                    .map(|pk| VideoFeedCacheScope::VertsFollowing { pubkey: pk }),
                VertsSessionSource::Discover => Some(VideoFeedCacheScope::VertsGlobal {
                    wot_only: wot && wot_store::is_wot_active(),
                }),
                _ => None,
            };

            spawn(async move {
                if let Some(ref scope) = cache_scope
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
                        events.set(dedupe_video_events(cached_evs));
                        loading.set(false);
                    }
                }

                let res = load_verts_window_deep(&src, None, wot).await;
                if request_guard.is_stale(token) {
                    return;
                }
                match res {
                    VertsLoadResult::Ready(VertsWindow {
                        events: fetched,
                        raw_timestamps,
                    }) => {
                        let ts: Vec<u64> = raw_timestamps
                            .iter()
                            .copied()
                            .filter(|t| !is_likely_future_secs(*t))
                            .collect();
                        oldest_timestamp.set(safe_cursor_from_timestamps(&ts));
                        has_more.set(raw_timestamps.len() >= VERTS_WINDOW_LIMIT);
                        if fetched.is_empty() {
                            empty_message.set(Some("No vertical videos available in this feed.".to_string()));
                        } else {
                            events.set(fetched.clone());
                            if let Some(scope) = cache_scope
                                && let Some(port) = engagement_port()
                            {
                                spawn(async move {
                                    port.store_cached_video_feed(scope, fetched).await;
                                });
                            }
                        }
                        loading.set(false);
                    }
                    VertsLoadResult::Empty(msg) => {
                        has_more.set(false);
                        if events.peek().is_empty() {
                            empty_message.set(Some(msg));
                        }
                        loading.set(false);
                    }
                    VertsLoadResult::Error(msg) => {
                        has_more.set(false);
                        if events.peek().is_empty() {
                            load_error.set(Some(msg));
                        }
                        loading.set(false);
                    }
                }
            });
        },
    ));

    // Warm-next stagger timer: whenever current slide changes, hold WarmNext until
    // `on_playing` fires or 2.5s elapses.
    let active_idx_val = *current_index.read();
    use_effect(use_reactive(&active_idx_val, move |_| {
        warm_next_ready.set(false);
        is_paused_indicator.set(false);
        active_snap.set(VideoPlaybackSnapshot::default());
        let token = warm_guard.bump();
        spawn(async move {
            sleep_ms(2500).await;
            if !warm_guard.is_stale(token) {
                warm_next_ready.set(true);
            }
        });
    }));

    // Proactive background pagination when `remaining <= 5` (or lazy Up-Next for Mode C).
    let total_len = events.read().len();
    let mut trigger_load_more = move || {
        if *loading_more.peek() || !*has_more.peek() {
            return;
        }
        let src = source.peek().clone();
        let wot = *VIDEO_OPEN_FEED_WOT_ONLY.peek();
        let token = request_guard.current();
        loading_more.set(true);
        spawn(async move {
            let is_single_src = matches!(src, VertsSessionSource::SingleVideo { .. });
            if is_single_src && !*up_next_loaded.peek() {
                let anchor_opt = events.peek().first().cloned();
                if let Some(anchor) = anchor_opt {
                    let existing: HashSet<EventId> =
                        events.peek().iter().map(|e| e.id).collect();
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
                        let mut cur = events.peek().clone();
                        // SingleVideoSession invariant: index 0 stays pinned to the
                        // anchored permalink short; never overwrite `source` to
                        // `Discover` (which would re-trigger the primary loader and
                        // replace index 0).
                        cur.extend(next_batch);
                        events.set(cur);
                        oldest_timestamp.set(next_cursor);
                        has_more.set(next_cursor.is_some());
                    } else {
                        // Allow subsequent pagination to continue into Discover below
                        // the anchored video if Up-Next returned no author/hashtag hits.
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

            // For `SingleVideo` after batch 1 (`up_next_loaded == true`), paginate
            // Discover windows and append them strictly AFTER index 0.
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
                    events: new_evs,
                    raw_timestamps,
                }) => {
                    let existing_ids: HashSet<EventId> =
                        events.peek().iter().map(|e| e.id).collect();
                    let unique: Vec<Event> = new_evs
                        .into_iter()
                        .filter(|e| !is_likely_future(e.created_at) && !existing_ids.contains(&e.id))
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
                        let mut cur = events.peek().clone();
                        cur.extend(unique);
                        events.set(cur);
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
            || ((!src_is_single || up_next_done) && remaining <= 5 && *has_more.peek())
        {
            trigger_load_more();
        }
    }));

    let mut step_next = move |manual: bool| {
        if manual {
            unattended_advances.set(0);
            show_still_watching.set(false);
        }
        let idx = *current_index.peek();
        let len = events.peek().len();
        if idx + 1 < len {
            warm_next_ready.set(false);
            current_index.set(idx + 1);
        } else if *has_more.peek() {
            trigger_load_more();
        }
    };
    let mut step_prev = move || {
        unattended_advances.set(0);
        show_still_watching.set(false);
        let idx = *current_index.peek();
        if idx > 0 {
            warm_next_ready.set(false);
            current_index.set(idx - 1);
        }
    };

    // Active video event + metadata + dual-pointer interactions + coordinate comments.
    let active_event = events.read().get(active_idx_val).cloned();
    let active_parsed = active_event
        .as_ref()
        .map(|ev| parse_video_event(ev, PlaybackPreference::ShortLoop));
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

    let mut trigger_like = move || {
        let Some(ev) = events.peek().get(*current_index.peek()).cloned() else {
            return;
        };
        if !*nostr_client::HAS_SIGNER.peek() || *liking.peek() {
            if !*nostr_client::HAS_SIGNER.peek() {
                toast.info("Sign in to like shorts".to_string(), ToastOptions::new());
            }
            return;
        }
        if interaction.peek().user_liked {
            return;
        }
        liking.set(true);
        let token = interaction_guard.current();
        interaction.with_mut(|s| {
            s.user_liked = true;
            s.likes = s.likes.saturating_add(1);
        });
        spawn(async move {
            if let Err(e) =
                nostr_client::publish_reaction_for_event_tracked(&ev, "+".to_string(), None)
                    .await
            {
                log::warn!("Failed to like short: {e}");
                if !interaction_guard.is_stale(token) {
                    interaction.with_mut(|s| {
                        s.user_liked = false;
                        s.likes = s.likes.saturating_sub(1);
                    });
                }
                toast.error(e, ToastOptions::new());
            }
            liking.set(false);
        });
    };

    let mut trigger_repost = {
        let ev_opt = active_event.clone();
        move || {
            let Some(ev) = ev_opt.clone() else { return };
            if !*nostr_client::HAS_SIGNER.peek() || *reposting.peek() {
                if !*nostr_client::HAS_SIGNER.peek() {
                    toast.info("Sign in to repost shorts".to_string(), ToastOptions::new());
                }
                return;
            }
            if interaction.peek().user_reposted {
                return;
            }
            reposting.set(true);
            let token = interaction_guard.current();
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
        }
    };

    // Single-tap play/pause vs double-tap Like detector.
    let mut last_tap_ms = use_signal(|| 0u64);
    let tap_guard = use_stale_guard();

    // Long-press (`200ms`) Immersive Peek Mode.
    let on_long_press = use_callback(move |_| {
        peek_mode.set(true);
    });
    let (mut lp_start, mut lp_move, mut lp_end, mut lp_cancel) = use_long_press(
        on_long_press,
        200,
    );

    // Pause active playback whenever a modal or mobile bottom sheet opens.
    let modal_blocks_playback = *mobile_sheet_open.read()
        || *show_comment_composer.read()
        || *show_zap_modal.read()
        || *show_share_modal.read()
        || *show_report_modal.read()
        || *show_save_list_modal.read()
        || *show_still_watching.read();

    let active_dom_id = active_event
        .as_ref()
        .map(|ev| format!("verts-slot-{}", &ev.id.to_hex()[..12]))
        .unwrap_or_default();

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

    let active_identity = active_event
        .as_ref()
        .map(video_identity_key)
        .unwrap_or_default();
    let is_bookmarked = !active_identity.is_empty()
        && (bookmarks::is_bookmarked(&active_identity) || bookmarks::is_bookmarked(&active_id_hex));
    let active_has_captions = active_parsed
        .as_ref()
        .is_some_and(|p| !p.captions.direct.is_empty() || !p.captions.pending.is_empty());

    let interaction_snap = interaction.read().clone();
    let displayed_comments = interaction_snap.comments.max(*thread_comment_total.read());
    let events_snapshot = events.read().clone();
    let source_snapshot = source.read().clone();
    let is_open_source = matches!(
        source_snapshot,
        VertsSessionSource::Discover
            | VertsSessionSource::HubShelf { .. }
            | VertsSessionSource::Relay { .. }
            | VertsSessionSource::Hashtag { .. }
            | VertsSessionSource::Hashtags { .. }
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

    // 3-slot warm window indices (`prev`, `current`, `next`).
    let mut visible_slots: Vec<(isize, usize, Event)> = Vec::with_capacity(3);
    if active_idx_val > 0
        && let Some(prev_ev) = events_snapshot.get(active_idx_val - 1)
    {
        visible_slots.push((-1, active_idx_val - 1, prev_ev.clone()));
    }
    if let Some(cur_ev) = events_snapshot.get(active_idx_val) {
        visible_slots.push((0, active_idx_val, cur_ev.clone()));
    }
    if let Some(next_ev) = events_snapshot.get(active_idx_val + 1) {
        visible_slots.push((1, active_idx_val + 1, next_ev.clone()));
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
        spawn(async move {
            update_video_settings(|v| v.verts_auto_advance = next).await;
        });
    };
    let mut toggle_captions_fn = move || {
        let next = !*captions_enabled.peek();
        captions_enabled.set(next);
        spawn(async move {
            update_video_settings(|v| v.captions_enabled = next).await;
        });
    };

    let mut switch_source = move |next_src: VertsSessionSource| {
        source_menu_open.set(false);
        skip_initial_fetch.set(false);
        up_next_loaded.set(false);
        warm_next_ready.set(false);
        events.set(Vec::new());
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

    let mut handle_stage_tap = move || {
        if *peek_mode.peek() {
            peek_mode.set(false);
            return;
        }
        unattended_advances.set(0);
        show_still_watching.set(false);
        let now = now_millis();
        let prev = *last_tap_ms.peek();
        if now.saturating_sub(prev) <= DOUBLE_TAP_WINDOW_MS {
            // Double-tap -> optimistic Like + heart burst!
            last_tap_ms.set(0);
            let _ = tap_guard.bump();
            trigger_like();
            show_heart_burst.set(true);
            spawn(async move {
                sleep_ms(650).await;
                show_heart_burst.set(false);
            });
        } else {
            last_tap_ms.set(now);
            let tok = tap_guard.bump();
            let target_id = events
                .peek()
                .get(*current_index.peek())
                .map(|ev| format!("verts-slot-{}", &ev.id.to_hex()[..12]))
                .unwrap_or_default();
            spawn(async move {
                sleep_ms(DOUBLE_TAP_WINDOW_MS as u32).await;
                if !tap_guard.is_stale(tok) && !target_id.is_empty() {
                    let outcome = video_toggle_play_pause(&target_id).await;
                    is_paused_indicator.set(outcome == "paused");
                }
            });
        }
    };

    let active_dom_for_keys = active_dom_id.clone();
    let is_muted_val = *is_muted.read();
    let loop_video_val = !*auto_advance.read();
    let captions_enabled_val = *captions_enabled.read();
    let warm_next_val = *warm_next_ready.read();
    let dy_val = *drag_offset_y.read();
    let revealed_cw_snapshot = revealed_cw_ids.read().clone();
    let rendered_slots: Vec<VertsSlotRender> = visible_slots
        .into_iter()
        .map(|(rel_offset, _slot_idx, slot_ev)| {
            let is_cur = rel_offset == 0;
            let slot_parsed = parse_video_event(&slot_ev, PlaybackPreference::ShortLoop);
            let slot_id_hex = slot_ev.id.to_hex();
            let slot_dom_id = format!("verts-slot-{}", &slot_id_hex[..12]);
            let slot_ident = video_identity_key(&slot_ev);
            let cw_reason = slot_parsed.content_warning.clone();
            let cw_locked = cw_reason.is_some() && !revealed_cw_snapshot.contains(&slot_id_hex);
            let slot_active = is_cur && !modal_blocks_playback && !cw_locked;
            let preload_mode = match rel_offset {
                0 => VideoPreloadMode::Active,
                1 if warm_next_val => VideoPreloadMode::WarmNext,
                -1 => VideoPreloadMode::WarmPrev,
                _ => VideoPreloadMode::MetadataOnly,
            };
            let translate_style = format!(
                "transform: translate3d(0, calc({}% + {:.1}px), 0);",
                rel_offset * 100,
                dy_val
            );
            VertsSlotRender {
                is_cur,
                cw_id: slot_id_hex.clone(),
                slot_id_hex,
                slot_dom_id,
                slot_ident,
                slot_parsed,
                cw_reason,
                cw_locked,
                slot_active,
                preload_mode,
                translate_style,
            }
        })
        .collect();

    rsx! {
        div {
            class: "fixed inset-x-0 top-0 bottom-verts-chrome sm:bottom-[var(--persistent-player-offset,0px)] z-40 bg-black text-white flex overflow-hidden select-none outline-none",
            tabindex: "0",
            onkeydown: move |e: KeyboardEvent| {
                if *show_comment_composer.peek() || *show_save_list_modal.peek() {
                    return;
                }
                match e.key() {
                    Key::ArrowDown => {
                        e.prevent_default();
                        step_next(true);
                    }
                    Key::ArrowUp => {
                        e.prevent_default();
                        step_prev();
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("j") => {
                        e.prevent_default();
                        step_next(true);
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("k") => {
                        e.prevent_default();
                        step_prev();
                    }
                    Key::Character(ref s) if s == " " => {
                        e.prevent_default();
                        let id = active_dom_for_keys.clone();
                        spawn(async move {
                            let res = video_toggle_play_pause(&id).await;
                            is_paused_indicator.set(res == "paused");
                        });
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("m") => {
                        toggle_mute_fn();
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("l") => {
                        trigger_like();
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("a") => {
                        toggle_auto_advance_fn();
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("c") => {
                        desktop_panel_open.with_mut(|v| *v = !*v);
                    }
                    Key::Escape => {
                        if *source_menu_open.peek() {
                            source_menu_open.set(false);
                        } else if *mobile_sheet_open.peek() {
                            mobile_sheet_open.set(false);
                        }
                    }
                    _ => {}
                }
            },

            // Left / Primary Stage Column
            div {
                class: "relative flex-1 h-full flex items-center justify-center bg-black overflow-hidden touch-none",
                ontouchstart: move |evt| {
                    lp_start(evt.clone());
                    if let Some(touch) = evt.touches().first() {
                        touch_start_y.set(Some(touch.client_coordinates().y));
                        touch_start_ms.set(now_millis());
                        drag_offset_y.set(0.0);
                    }
                },
                ontouchmove: move |evt| {
                    if let Some(start_y) = *touch_start_y.peek()
                        && let Some(touch) = evt.touches().first()
                    {
                        let dy = touch.client_coordinates().y - start_y;
                        if dy.abs() > 10.0 {
                            lp_move(evt.clone());
                            peek_mode.set(false);
                        }
                        // Soft rubber-band when dragging past edges
                        let at_top = *current_index.peek() == 0 && dy > 0.0;
                        let at_bottom = *current_index.peek() + 1 >= events.peek().len()
                            && !*has_more.peek()
                            && dy < 0.0;
                        let clamped = if at_top || at_bottom { dy * 0.25 } else { dy.clamp(-240.0, 240.0) };
                        drag_offset_y.set(clamped);
                    }
                },
                ontouchend: move |evt| {
                    lp_end(evt.clone());
                    if *peek_mode.peek() {
                        peek_mode.set(false);
                    }
                    let start_y = match *touch_start_y.peek() {
                        Some(y) => y,
                        None => return,
                    };
                    touch_start_y.set(None);
                    drag_offset_y.set(0.0);
                    let changed = evt.touches_changed();
                    let Some(touch) = changed.first() else {
                        return;
                    };
                    let dy = touch.client_coordinates().y - start_y;
                    let dt = now_millis().saturating_sub(*touch_start_ms.peek()).max(1) as f64;
                    let velocity = dy.abs() / dt; // px/ms
                    if dy <= -64.0 || (dy <= -32.0 && velocity >= 0.45) {
                        step_next(true);
                    } else if dy >= 64.0 || (dy >= 32.0 && velocity >= 0.45) {
                        step_prev();
                    }
                },
                ontouchcancel: move |evt| {
                    lp_cancel(evt);
                    touch_start_y.set(None);
                    drag_offset_y.set(0.0);
                    peek_mode.set(false);
                },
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

                // Top Frosted Chrome (hidden in Immersive Peek Mode)
                div {
                    class: if *peek_mode.read() {
                        "absolute top-0 inset-x-0 z-30 pt-safe-top bg-gradient-to-b from-black/75 via-black/35 to-transparent opacity-0 pointer-events-none transition-opacity duration-200"
                    } else {
                        "absolute top-0 inset-x-0 z-30 pt-safe-top bg-gradient-to-b from-black/75 via-black/35 to-transparent opacity-100 transition-opacity duration-200"
                    },
                    div { class: "h-[56px] px-3 sm:px-5 flex items-center justify-between gap-2",
                        // Left: Back button + Feed/Context Switcher
                        div { class: "flex items-center gap-2 min-w-0",
                            button {
                                r#type: "button",
                                aria_label: "Back",
                                class: "w-9 h-9 rounded-full bg-white/15 hover:bg-white/25 backdrop-blur-md flex items-center justify-center text-white transition shrink-0 cursor-pointer",
                                onclick: go_back_action,
                                ArrowLeftIcon { class: "w-5 h-5".to_string() }
                            }
                            div { class: "relative min-w-0",
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-white/15 hover:bg-white/25 backdrop-blur-md text-white text-sm font-semibold transition max-w-[180px] sm:max-w-[240px] cursor-pointer",
                                    aria_haspopup: "menu",
                                    aria_expanded: "{source_menu_open}",
                                    onclick: move |e| {
                                        e.stop_propagation();
                                        source_menu_open.with_mut(|o| *o = !*o);
                                    },
                                    span { class: "truncate", "{source_snapshot.display_label()}" }
                                    ChevronDownIcon { class: "w-4 h-4 shrink-0 opacity-80".to_string() }
                                }
                                if *source_menu_open.read() {
                                    PopoverBackdrop {
                                        on_close: move |_| source_menu_open.set(false),
                                    }
                                    div {
                                        class: "absolute left-0 mt-2 w-68 max-h-[70vh] overflow-y-auto scrollbar-styled bg-zinc-950/95 text-white border border-white/15 rounded-2xl shadow-2xl backdrop-blur-xl z-50 py-1.5",
                                        role: "menu",
                                        onclick: move |e| e.stop_propagation(),
                                        div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-white/50",
                                            "Verts Feeds"
                                        }
                                        if is_authenticated {
                                            VertsSourceRow {
                                                label: "Following".to_string(),
                                                selected: matches!(source_snapshot, VertsSessionSource::Following),
                                                icon: rsx! { UsersIcon { class: "w-4 h-4".to_string() } },
                                                onclick: move |_| switch_source(VertsSessionSource::Following),
                                            }
                                        }
                                        VertsSourceRow {
                                            label: "Discover".to_string(),
                                            selected: matches!(source_snapshot, VertsSessionSource::Discover),
                                            icon: rsx! { CompassIcon { class: "w-4 h-4".to_string() } },
                                            onclick: move |_| switch_source(VertsSessionSource::Discover),
                                        }
                                        if !user_video_lists.read().is_empty() {
                                            div { class: "my-1.5 border-t border-white/10" }
                                            div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-white/50",
                                                "Your Video Lists"
                                            }
                                            for set in user_video_lists.read().iter() {
                                                {
                                                    let s = set.clone();
                                                    let sel = matches!(
                                                        &source_snapshot,
                                                        VertsSessionSource::VideoList { naddr, .. } if naddr == &s.naddr
                                                    );
                                                    rsx! {
                                                        VertsSourceRow {
                                                            key: "vvl-{s.naddr}",
                                                            label: s.title.clone(),
                                                            selected: sel,
                                                            icon: rsx! { FilmIcon { class: "w-4 h-4".to_string() } },
                                                            onclick: move |_| switch_source(VertsSessionSource::VideoList {
                                                                naddr: s.naddr.clone(),
                                                                title: s.title.clone(),
                                                                coords: s.video_coords.clone(),
                                                                event_ids: s.video_event_ids.clone(),
                                                            }),
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        if !circles.is_empty() {
                                            div { class: "my-1.5 border-t border-white/10" }
                                            div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-white/50",
                                                "People Lists"
                                            }
                                            for list in circles.iter().take(8) {
                                                {
                                                    let l = list.clone();
                                                    let sel = matches!(
                                                        &source_snapshot,
                                                        VertsSessionSource::PeopleList { id, .. } if id == &l.id
                                                    );
                                                    rsx! {
                                                        VertsSourceRow {
                                                            key: "vpl-{l.id}",
                                                            label: l.name.clone(),
                                                            selected: sel,
                                                            icon: rsx! { ListIcon { class: "w-4 h-4".to_string() } },
                                                            onclick: move |_| {
                                                                let list_ev = l.event.clone();
                                                                let lid = l.id.clone();
                                                                let lname = l.name.clone();
                                                                source_menu_open.set(false);
                                                                spawn(async move {
                                                                    let members = get_all_list_members(&list_ev)
                                                                        .await
                                                                        .unwrap_or_default()
                                                                        .into_iter()
                                                                        .map(|pk| pk.to_hex())
                                                                        .collect();
                                                                    switch_source(VertsSessionSource::PeopleList {
                                                                        id: lid,
                                                                        name: lname,
                                                                        authors: members,
                                                                    });
                                                                });
                                                            },
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        if !favorite_relays.is_empty() {
                                            div { class: "my-1.5 border-t border-white/10" }
                                            div { class: "px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-white/50",
                                                "Favorite Relays"
                                            }
                                            for url in favorite_relays.iter().take(6) {
                                                {
                                                    let u = url.clone();
                                                    let label = url
                                                        .trim_start_matches("wss://")
                                                        .trim_start_matches("ws://")
                                                        .trim_end_matches('/')
                                                        .to_string();
                                                    let sel = matches!(
                                                        &source_snapshot,
                                                        VertsSessionSource::Relay { url: cur, .. } if cur == &u
                                                    );
                                                    rsx! {
                                                        VertsSourceRow {
                                                            key: "vrel-{u}",
                                                            label: label.clone(),
                                                            selected: sel,
                                                            icon: rsx! { GlobeIcon { class: "w-4 h-4".to_string() } },
                                                            onclick: move |_| switch_source(VertsSessionSource::Relay {
                                                                url: u.clone(),
                                                                label: label.clone(),
                                                            }),
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Right: WoT pill (open sources), Auto-Advance toggle, CC, Mute
                        div { class: "flex items-center gap-1.5 shrink-0",
                            if is_open_source {
                                WotTogglePill {
                                    active: wot_only,
                                    compact: true,
                                    extra_class: "!bg-black/45 !text-white !border-white/20 backdrop-blur-md".to_string(),
                                    on_toggle: move |_| {
                                        VIDEO_OPEN_FEED_WOT_ONLY.with_mut(|v| *v = !*v);
                                    },
                                }
                            }
                            button {
                                r#type: "button",
                                aria_pressed: *auto_advance.read(),
                                title: if *auto_advance.read() {
                                    "Auto-advance ON (advances to next short when finished)"
                                } else {
                                    "Loop mode ON (click to enable Auto-advance)"
                                },
                                class: if *auto_advance.read() {
                                    "px-2.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground transition cursor-pointer"
                                } else {
                                    "px-2.5 py-1.5 rounded-full text-xs font-medium bg-white/15 hover:bg-white/25 text-white/90 backdrop-blur-md transition cursor-pointer"
                                },
                                onclick: move |e| {
                                    e.stop_propagation();
                                    toggle_auto_advance_fn();
                                },
                                "Auto"
                            }
                            if active_has_captions {
                                button {
                                    r#type: "button",
                                    aria_pressed: *captions_enabled.read(),
                                    title: "Toggle closed captions",
                                    class: if *captions_enabled.read() {
                                        "px-2 py-1.5 rounded-full text-xs font-bold bg-white text-black transition cursor-pointer"
                                    } else {
                                        "px-2 py-1.5 rounded-full text-xs font-semibold bg-white/15 hover:bg-white/25 text-white/90 backdrop-blur-md transition cursor-pointer"
                                    },
                                    onclick: move |e| {
                                        e.stop_propagation();
                                        toggle_captions_fn();
                                    },
                                    "CC"
                                }
                            }
                            button {
                                r#type: "button",
                                aria_label: if *is_muted.read() { "Unmute" } else { "Mute" },
                                class: "w-9 h-9 rounded-full bg-white/15 hover:bg-white/25 backdrop-blur-md flex items-center justify-center text-white transition cursor-pointer",
                                onclick: move |e| {
                                    e.stop_propagation();
                                    toggle_mute_fn();
                                },
                                if *is_muted.read() {
                                    VolumeXIcon { class: "w-4 h-4".to_string() }
                                } else {
                                    VolumeIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                        }
                    }
                }

                // Main Stage Content (Loading / Error / Empty / 3-Slot Carousel)
                if *loading.read() && events_snapshot.is_empty() {
                    div { class: "flex flex-col items-center justify-center gap-3 text-white/80",
                        SpinnerIcon { class: "w-8 h-8 animate-spin".to_string() }
                        p { class: "text-sm", "Loading shorts..." }
                    }
                } else if let Some(err) = load_error.read().as_ref() {
                    div { class: "max-w-sm px-6 text-center space-y-3",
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
                } else if events_snapshot.is_empty() {
                    div { class: "max-w-sm px-6 text-center space-y-3",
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
                    // Centered 9:16 theatre container on desktop (`lg+`), full-bleed above bottom chrome on mobile
                    div { class: "relative w-full h-full lg:h-[calc(100%-2rem)] lg:aspect-[9/16] lg:w-auto lg:max-w-full lg:rounded-2xl overflow-hidden bg-black shadow-2xl",
                        for slot in rendered_slots {
                            div {
                                key: "slot-{slot.slot_id_hex}",
                                class: "absolute inset-0 w-full h-full transition-transform duration-200 ease-out motion-reduce:transition-none",
                                style: "{slot.translate_style}",
                                onclick: move |e| {
                                    if slot.is_cur && !slot.cw_locked {
                                        e.stop_propagation();
                                        handle_stage_tap();
                                    }
                                },
                                VideoSurface {
                                    video_dom_id: slot.slot_dom_id,
                                    parsed: slot.slot_parsed,
                                    identity_key: slot.slot_ident,
                                    active: slot.slot_active,
                                    preload_mode: slot.preload_mode,
                                    mode: VideoSurfaceMode::ShortLoop,
                                    muted: is_muted_val,
                                    loop_video: loop_video_val,
                                    native_controls: false,
                                    smart_aspect_fit: true,
                                    captions_enabled: captions_enabled_val,
                                    on_playing: move |_| {
                                        if slot.is_cur {
                                            warm_next_ready.set(true);
                                            is_paused_indicator.set(false);
                                        }
                                    },
                                    on_pause: move |_| {
                                        if slot.is_cur {
                                            is_paused_indicator.set(true);
                                        }
                                    },
                                    on_ended: move |_| {
                                        if slot.is_cur && *auto_advance.peek() && !modal_blocks_playback {
                                            let count = *unattended_advances.peek() + 1;
                                            if count >= AUTO_ADVANCE_BUDGET {
                                                show_still_watching.set(true);
                                            } else {
                                                unattended_advances.set(count);
                                                step_next(false);
                                            }
                                        }
                                    },
                                    on_time_update: move |snap| {
                                        if slot.is_cur {
                                            active_snap.set(snap);
                                        }
                                    },
                                    on_autoplay_blocked: move |_| {
                                        if slot.is_cur {
                                            is_muted.set(true);
                                            autoplay_blocked_notice.set(true);
                                        }
                                    },
                                }

                                // CW Gate blocking autoplay until explicit reveal
                                if slot.cw_locked {
                                    div {
                                        class: "absolute inset-0 z-20 bg-black/80 backdrop-blur-xl flex flex-col items-center justify-center p-6 text-center gap-3",
                                        onclick: move |e| e.stop_propagation(),
                                        div { class: "w-12 h-12 rounded-full bg-white/10 flex items-center justify-center",
                                            EyeOffIcon { class: "w-6 h-6 text-amber-400".to_string() }
                                        }
                                        p { class: "text-sm font-semibold", "Sensitive content" }
                                        if let Some(Some(reason_text)) = slot.cw_reason {
                                            p { class: "text-xs text-white/75 max-w-xs", "{reason_text}" }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-4 py-2 rounded-full bg-white text-black text-xs font-semibold hover:bg-white/90 transition cursor-pointer",
                                            onclick: move |_| {
                                                revealed_cw_ids.write().insert(slot.cw_id.clone());
                                            },
                                            "Show video"
                                        }
                                    }
                                }
                            }
                        }

                        // Center tap Play/Pause feedback badge
                        if *is_paused_indicator.read() && !*peek_mode.read() {
                            div { class: "absolute inset-0 z-10 flex items-center justify-center pointer-events-none",
                                div { class: "w-16 h-16 rounded-full bg-black/50 backdrop-blur-md flex items-center justify-center text-white",
                                    PlayIcon { class: "w-8 h-8 ml-0.5".to_string() }
                                }
                            }
                        }

                        // Double-tap heart burst feedback
                        if *show_heart_burst.read() {
                            div { class: "absolute inset-0 z-20 flex items-center justify-center pointer-events-none animate-ping",
                                HeartIcon { class: "w-20 h-20 text-red-500 drop-shadow-lg".to_string(), filled: true }
                            }
                        }

                        // Tap-to-unmute pill when browser blocks unmuted autoplay
                        if *autoplay_blocked_notice.read() && *is_muted.read() && !*peek_mode.read() {
                            button {
                                r#type: "button",
                                class: "absolute top-16 left-1/2 -translate-x-1/2 z-20 inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-black/70 hover:bg-black/85 border border-white/20 text-white text-xs font-medium backdrop-blur-md transition cursor-pointer",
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

                        // Bottom Metadata Overlay & Right Action Rail (hidden in Immersive Peek Mode)
                        if let (Some(ev), Some(parsed)) = (&active_event, &active_parsed) {
                            div {
                                class: if *peek_mode.read() {
                                    "absolute inset-x-0 bottom-0 z-20 px-4 pb-8 sm:pb-6 pt-20 bg-gradient-to-t from-black/85 via-black/40 to-transparent opacity-0 pointer-events-none transition-opacity duration-200"
                                } else {
                                    "absolute inset-x-0 bottom-0 z-20 px-4 pb-8 sm:pb-6 pt-20 bg-gradient-to-t from-black/85 via-black/40 to-transparent opacity-100 transition-opacity duration-200 pointer-events-none"
                                },
                                div { class: "flex items-end justify-between gap-3",
                                    // Bottom-left creator & description
                                    div {
                                        class: "min-w-0 flex-1 space-y-2 pointer-events-auto",
                                        onclick: move |e| e.stop_propagation(),
                                        div { class: "flex items-center gap-2.5",
                                            Link {
                                                to: crate::route_paths::address(&(profile_route_id(&active_author_pk))),
                                                class: "flex items-center gap-2 min-w-0",
                                                UserAvatar {
                                                    picture: author_picture.clone(),
                                                    name: display_name.clone(),
                                                    class: "w-9 h-9 rounded-full ring-2 ring-white/80".to_string(),
                                                    author_pubkey: Some(active_author_pk.clone()),
                                                }
                                                span { class: "font-semibold text-sm text-white truncate drop-shadow",
                                                    "{display_name}"
                                                }
                                            }
                                            if has_signer && !is_own_short && !*follow_action.is_following.read() && !*follow_action.is_loading.read() {
                                                button {
                                                    r#type: "button",
                                                    disabled: follow_action.disabled(),
                                                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-white text-black hover:bg-white/90 text-xs font-semibold transition shrink-0 cursor-pointer",
                                                    onclick: move |_| follow_action.toggle.call(()),
                                                    PlusIcon { class: "w-3 h-3".to_string() }
                                                    span { "Follow" }
                                                }
                                            }
                                        }

                                        if let Some(ref title) = parsed.title {
                                            h2 { class: "text-sm sm:text-base font-semibold text-white line-clamp-2 drop-shadow",
                                                "{title}"
                                            }
                                        }
                                        if !parsed.description.trim().is_empty() {
                                            p { class: "text-xs sm:text-sm text-white/85 line-clamp-2 drop-shadow",
                                                "{parsed.description}"
                                            }
                                        }

                                        if !parsed.hashtags.is_empty() {
                                            div { class: "flex flex-wrap gap-1.5 pt-0.5",
                                                for tag in parsed.hashtags.iter().take(4) {
                                                    {
                                                        let tag_clone = tag.clone();
                                                        rsx! {
                                                            button {
                                                                key: "ht-{tag}",
                                                                r#type: "button",
                                                                class: "text-xs font-medium text-white/90 hover:text-primary bg-white/10 hover:bg-white/20 px-2 py-0.5 rounded-full backdrop-blur-xs transition cursor-pointer",
                                                                onclick: move |_| switch_source(VertsSessionSource::Hashtag {
                                                                    tag: tag_clone.clone(),
                                                                }),
                                                                "#{tag}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Bottom-right vertical SVG action rail
                                    div {
                                        class: "flex flex-col items-center gap-3.5 shrink-0 pointer-events-auto",
                                        onclick: move |e| e.stop_propagation(),
                                        // Like
                                        button {
                                            r#type: "button",
                                            aria_label: "Like",
                                            class: "flex flex-col items-center gap-0.5 group cursor-pointer",
                                            onclick: move |_| trigger_like(),
                                            div {
                                                class: if interaction_snap.user_liked {
                                                    "w-11 h-11 rounded-full bg-red-500/25 text-red-500 flex items-center justify-center backdrop-blur-md transition"
                                                } else {
                                                    "w-11 h-11 rounded-full bg-black/45 hover:bg-white/20 text-white flex items-center justify-center backdrop-blur-md transition"
                                                },
                                                HeartIcon { class: "w-5 h-5".to_string(), filled: interaction_snap.user_liked }
                                            }
                                            if interaction_snap.likes > 0 {
                                                span { class: "text-[11px] font-semibold tabular-nums drop-shadow",
                                                    "{format_count(interaction_snap.likes)}"
                                                }
                                            }
                                        }
                                        // Comments
                                        button {
                                            r#type: "button",
                                            aria_label: "Comments",
                                            class: "flex flex-col items-center gap-0.5 cursor-pointer",
                                            onclick: move |_| {
                                                panel_tab.set(SidePanelTab::Comments);
                                                desktop_panel_open.set(true);
                                                mobile_sheet_open.set(true);
                                            },
                                            div { class: "w-11 h-11 rounded-full bg-black/45 hover:bg-white/20 text-white flex items-center justify-center backdrop-blur-md transition",
                                                MessageCircleIcon { class: "w-5 h-5".to_string(), filled: false }
                                            }
                                            if displayed_comments > 0 {
                                                span { class: "text-[11px] font-semibold tabular-nums drop-shadow",
                                                    "{format_count(displayed_comments)}"
                                                }
                                            }
                                        }
                                        // Repost (Kind 16)
                                        button {
                                            r#type: "button",
                                            aria_label: "Repost",
                                            class: "flex flex-col items-center gap-0.5 cursor-pointer",
                                            onclick: move |_| trigger_repost(),
                                            div {
                                                class: if interaction_snap.user_reposted {
                                                    "w-11 h-11 rounded-full bg-emerald-500/25 text-emerald-400 flex items-center justify-center backdrop-blur-md transition"
                                                } else {
                                                    "w-11 h-11 rounded-full bg-black/45 hover:bg-white/20 text-white flex items-center justify-center backdrop-blur-md transition"
                                                },
                                                Repeat2Icon { class: "w-5 h-5".to_string() }
                                            }
                                            if interaction_snap.reposts > 0 {
                                                span { class: "text-[11px] font-semibold tabular-nums drop-shadow",
                                                    "{format_count(interaction_snap.reposts)}"
                                                }
                                            }
                                        }
                                        // Zap
                                        if author_lud16.is_some() || author_lud06.is_some() {
                                            button {
                                                r#type: "button",
                                                aria_label: "Zap",
                                                class: "flex flex-col items-center gap-0.5 cursor-pointer",
                                                onclick: move |_| show_zap_modal.set(true),
                                                div {
                                                    class: if interaction_snap.user_zapped {
                                                        "w-11 h-11 rounded-full bg-amber-500/25 text-amber-400 flex items-center justify-center backdrop-blur-md transition"
                                                    } else {
                                                        "w-11 h-11 rounded-full bg-black/45 hover:bg-amber-500/25 hover:text-amber-400 text-white flex items-center justify-center backdrop-blur-md transition"
                                                    },
                                                    ZapIcon { class: "w-5 h-5".to_string(), filled: interaction_snap.user_zapped }
                                                }
                                                if interaction_snap.zap_sats > 0 {
                                                    span { class: "text-[11px] font-semibold text-amber-300 tabular-nums drop-shadow",
                                                        "{format_sats_compact(interaction_snap.zap_sats)}"
                                                    }
                                                }
                                            }
                                        }
                                        // Bookmark
                                        if has_signer {
                                            button {
                                                r#type: "button",
                                                aria_label: "Bookmark",
                                                class: "flex flex-col items-center gap-0.5 cursor-pointer",
                                                onclick: {
                                                    let b_ref = active_identity.clone();
                                                    move |_| {
                                                        let target = b_ref.clone();
                                                        let currently = is_bookmarked;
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
                                                },
                                                div {
                                                    class: if is_bookmarked {
                                                        "w-11 h-11 rounded-full bg-primary/30 text-primary flex items-center justify-center backdrop-blur-md transition"
                                                    } else {
                                                        "w-11 h-11 rounded-full bg-black/45 hover:bg-white/20 text-white flex items-center justify-center backdrop-blur-md transition"
                                                    },
                                                    BookmarkIcon { class: "w-5 h-5".to_string(), filled: is_bookmarked }
                                                }
                                            }
                                            if !active_identity.is_empty() {
                                                {
                                                    let pin_ref = if active_identity.contains(':') {
                                                        crate::stores::pin_boards_store::PinReference::Coordinate {
                                                            address: active_identity.clone(),
                                                            relay_hint: None,
                                                        }
                                                    } else {
                                                        crate::stores::pin_boards_store::PinReference::Event {
                                                            id: active_id_hex.clone(),
                                                            relay_hint: None,
                                                        }
                                                    };
                                                    rsx! {
                                                        PinSaveButton {
                                                            content_type: crate::stores::pin_boards_store::PinContentType::Video,
                                                            reference: pin_ref,
                                                            title: active_parsed.as_ref().and_then(|p| p.title.clone()),
                                                            image: active_parsed.as_ref().and_then(|p| p.thumbnail.clone()),
                                                            label: Some("Save to Board".to_string()),
                                                            icon_only: true,
                                                            class: Some("w-11 h-11 rounded-full bg-black/45 hover:bg-white/20 text-white flex items-center justify-center backdrop-blur-md transition cursor-pointer".to_string()),
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        // Share (always active slide!)
                                        button {
                                            r#type: "button",
                                            aria_label: "Share",
                                            class: "flex flex-col items-center gap-0.5 cursor-pointer",
                                            onclick: move |_| show_share_modal.set(true),
                                            div { class: "w-11 h-11 rounded-full bg-black/45 hover:bg-white/20 text-white flex items-center justify-center backdrop-blur-md transition",
                                                ShareIcon { class: "w-5 h-5".to_string() }
                                            }
                                        }
                                        // More / Details
                                        button {
                                            r#type: "button",
                                            aria_label: "Details & more actions",
                                            class: "flex flex-col items-center gap-0.5 cursor-pointer",
                                            onclick: move |_| {
                                                panel_tab.set(SidePanelTab::Details);
                                                desktop_panel_open.set(true);
                                                mobile_sheet_open.set(true);
                                            },
                                            div { class: "w-11 h-11 rounded-full bg-black/45 hover:bg-white/20 text-white flex items-center justify-center backdrop-blur-md transition",
                                                MoreHorizontalIcon { class: "w-5 h-5".to_string(), filled: false }
                                            }
                                        }
                                    }
                                }
                            }

                            // Interactive bottom progress scrubber
                            {
                                let snap = *active_snap.read();
                                let dur = snap.duration.max(parsed.duration_secs.unwrap_or(0.0));
                                let progress_pct = if dur > 0.0 {
                                    ((snap.current_time / dur) * 100.0).clamp(0.0, 100.0)
                                } else {
                                    0.0
                                };
                                let dom_for_seek = active_dom_id.clone();
                                let _ev_ref = ev;
                                rsx! {
                                    div {
                                        class: "absolute inset-x-0 bottom-0 z-30 px-2 pb-1.5 pt-3 group/scrub cursor-pointer",
                                        onclick: move |e| e.stop_propagation(),
                                        input {
                                            r#type: "range",
                                            aria_label: "Seek video",
                                            min: "0",
                                            max: "{dur.max(1.0):.2}",
                                            step: "0.1",
                                            value: "{snap.current_time:.2}",
                                            class: "w-full h-1.5 accent-white cursor-pointer opacity-75 group-hover/scrub:opacity-100 transition-opacity",
                                            style: format!(
                                                "background: linear-gradient(to right, rgba(255,255,255,0.95) {:.1}%, rgba(255,255,255,0.25) {:.1}%);",
                                                progress_pct, progress_pct
                                            ),
                                            oninput: move |e| {
                                                if let Ok(target_secs) = e.value().parse::<f64>() {
                                                    let id = dom_for_seek.clone();
                                                    spawn(async move {
                                                        video_seek_to(&id, target_secs).await;
                                                    });
                                                }
                                            },
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Desktop Prev / Next navigation arrows outside the 9:16 theatre stage
                    div { class: "hidden lg:flex flex-col gap-3 absolute right-5 top-1/2 -translate-y-1/2 z-30",
                        if active_idx_val > 0 {
                            button {
                                r#type: "button",
                                aria_label: "Previous short",
                                class: "w-11 h-11 rounded-full bg-white/15 hover:bg-white/25 backdrop-blur-md flex items-center justify-center text-white transition cursor-pointer",
                                onclick: move |_| step_prev(),
                                ChevronUpIcon { class: "w-5 h-5".to_string() }
                            }
                        }
                        if active_idx_val + 1 < events_snapshot.len() || *has_more.read() {
                            button {
                                r#type: "button",
                                aria_label: "Next short",
                                class: "w-11 h-11 rounded-full bg-white/15 hover:bg-white/25 backdrop-blur-md flex items-center justify-center text-white transition cursor-pointer",
                                onclick: move |_| step_next(true),
                                if *loading_more.read() && active_idx_val + 1 >= events_snapshot.len() {
                                    SpinnerIcon { class: "w-5 h-5 animate-spin".to_string() }
                                } else {
                                    ChevronDownIcon { class: "w-5 h-5".to_string() }
                                }
                            }
                        }
                    }
                }
            }

            // Desktop Side-Docked Panel (`>= 1024px`, open by default on ShortDetailView permalinks)
            if *desktop_panel_open.read() {
                if let (Some(ev), Some(parsed)) = (&active_event, &active_parsed) {
                    aside {
                        class: "hidden lg:flex flex-col w-[380px] xl:w-[400px] h-full bg-background text-foreground border-l border-border shrink-0",
                        VertsSidePanelBody {
                            event: ev.clone(),
                            parsed: parsed.clone(),
                            active_tab: *panel_tab.read(),
                            pending_comment_reply,
                            on_comment_count: move |total| thread_comment_total.set(total),
                            cached_muted_posts: cached_muted_posts.read().clone(),
                            cached_blocked_users: cached_blocked_users.read().clone(),
                            cached_muted_words: cached_muted_words.read().clone(),
                            on_tab_change: move |t| panel_tab.set(t),
                            on_close: move |_| desktop_panel_open.set(false),
                            on_open_composer: move |_| show_comment_composer.set(true),
                            on_open_save_list: move |_| show_save_list_modal.set(true),
                            on_open_report: move |_| show_report_modal.set(true),
                            on_select_hashtag: move |tag| {
                                switch_source(VertsSessionSource::Hashtag { tag });
                            },
                        }
                    }
                }
            }

            // Mobile & Tablet Bottom Sheet (`< 1024px`) synced with `VERTS_OVERLAY_OPEN`
            if *mobile_sheet_open.read() {
                if let (Some(ev), Some(parsed)) = (&active_event, &active_parsed) {
                    Sheet {
                        open: true,
                        class: "lg:hidden",
                        on_open_change: move |next: bool| {
                            if !next {
                                mobile_sheet_open.set(false);
                            }
                        },
                        SheetContent {
                            side: SheetSide::Bottom,
                            class: "bg-background text-foreground rounded-t-2xl border-t border-border max-h-[80dvh] h-[75dvh] p-0 flex flex-col overflow-hidden lg:hidden".to_string(),
                            aria_label: "Short comments and details",
                            VertsSidePanelBody {
                                event: ev.clone(),
                                parsed: parsed.clone(),
                                active_tab: *panel_tab.read(),
                                pending_comment_reply,
                                on_comment_count: move |total| thread_comment_total.set(total),
                                cached_muted_posts: cached_muted_posts.read().clone(),
                                cached_blocked_users: cached_blocked_users.read().clone(),
                                cached_muted_words: cached_muted_words.read().clone(),
                                on_tab_change: move |t| panel_tab.set(t),
                                on_close: move |_| mobile_sheet_open.set(false),
                                on_open_composer: move |_| {
                                    mobile_sheet_open.set(false);
                                    show_comment_composer.set(true);
                                },
                                on_open_save_list: move |_| {
                                    mobile_sheet_open.set(false);
                                    show_save_list_modal.set(true);
                                },
                                on_open_report: move |_| {
                                    mobile_sheet_open.set(false);
                                    show_report_modal.set(true);
                                },
                                on_select_hashtag: move |tag| {
                                    mobile_sheet_open.set(false);
                                    switch_source(VertsSessionSource::Hashtag { tag });
                                },
                            }
                        }
                    }
                }
            }

            // Modals bound to the active short
            if let Some(ref ev) = active_event {
                if *show_comment_composer.read() {
                    ReplyComposer {
                        target: ev.clone(),
                        root_event: None,
                        on_close: move |_| show_comment_composer.set(false),
                        on_success: move |new_comment: Event| {
                            show_comment_composer.set(false);
                            pending_comment_reply.set(Some(new_comment));
                            interaction.with_mut(|s| s.comments = s.comments.saturating_add(1));
                        },
                    }
                }
                if *show_zap_modal.read() {
                    ZapModal {
                        recipient_pubkey: active_author_pk.clone(),
                        recipient_name: display_name.clone(),
                        lud16: author_lud16.clone(),
                        lud06: author_lud06.clone(),
                        event_id: Some(ev.id.to_hex()),
                        zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(ev.tags.as_slice()),
                        zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(ev.tags.as_slice()),
                        on_close: move |_| show_zap_modal.set(false),
                    }
                }
                if *show_share_modal.read() {
                    ShareModal {
                        target: ShareTarget::event(ev, None),
                        on_close: move |_| show_share_modal.set(false),
                    }
                }
                if *show_report_modal.read() {
                    ReportModal {
                        event_id: ev.id.to_hex(),
                        author_pubkey: active_author_pk.clone(),
                        blob_hashes: active_parsed
                            .as_ref()
                            .and_then(|p| p.sha256.clone())
                            .into_iter()
                            .collect(),
                        on_close: move |_| show_report_modal.set(false),
                    }
                }
                if *show_save_list_modal.read() {
                    SaveToVideoListModal {
                        event: ev.clone(),
                        on_close: move |_| show_save_list_modal.set(false),
                    }
                }
            }
        }
    }
}

#[component]
fn VertsSourceRow(
    label: String,
    selected: bool,
    icon: Element,
    onclick: EventHandler<MouseEvent>,
) -> Element {
    rsx! {
        button {
            r#type: "button",
            role: "menuitem",
            class: "w-full px-3 py-2 flex items-center gap-2.5 text-left hover:bg-white/10 transition cursor-pointer",
            onclick: move |e| onclick.call(e),
            span { class: "text-white/80 shrink-0", {icon} }
            span { class: "text-sm font-medium truncate flex-1", "{label}" }
            if selected {
                CheckIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
            }
        }
    }
}

#[component]
fn VertsSidePanelBody(
    event: Event,
    parsed: crate::utils::video_kinds::ParsedVideo,
    active_tab: SidePanelTab,
    pending_comment_reply: Signal<Option<Event>>,
    on_comment_count: EventHandler<usize>,
    cached_muted_posts: Option<std::rc::Rc<HashSet<String>>>,
    cached_blocked_users: Option<std::rc::Rc<HashSet<String>>>,
    cached_muted_words: Option<std::rc::Rc<HashSet<String>>>,
    on_tab_change: EventHandler<SidePanelTab>,
    on_close: EventHandler<()>,
    on_open_composer: EventHandler<()>,
    on_open_save_list: EventHandler<()>,
    on_open_report: EventHandler<()>,
    on_select_hashtag: EventHandler<String>,
) -> Element {
    let toast = consume_toast();
    let nav = navigator();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let route_id = video_route_id(&event, &[]);
    let author_pk = event.pubkey.to_hex();
    let event_id_hex = event.id.to_hex();

    rsx! {
        // Panel header with Comments / Details tabs
        div { class: "px-4 py-3 border-b border-border flex items-center justify-between gap-2 shrink-0",
            div { class: "inline-flex items-center gap-1 p-0.5 rounded-full bg-muted",
                button {
                    r#type: "button",
                    class: if active_tab == SidePanelTab::Comments {
                        "px-3 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-xs transition cursor-pointer"
                    } else {
                        "px-3 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                    },
                    onclick: move |_| on_tab_change.call(SidePanelTab::Comments),
                    "Comments"
                }
                button {
                    r#type: "button",
                    class: if active_tab == SidePanelTab::Details {
                        "px-3 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-xs transition cursor-pointer"
                    } else {
                        "px-3 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                    },
                    onclick: move |_| on_tab_change.call(SidePanelTab::Details),
                    "Details"
                }
            }
            button {
                r#type: "button",
                aria_label: "Close panel",
                class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                onclick: move |_| on_close.call(()),
                XIcon { class: "w-4 h-4".to_string() }
            }
        }

        // Scrollable content area
        div { class: "flex-1 overflow-y-auto scrollbar-styled",
            if active_tab == SidePanelTab::Comments {
                div { class: "pb-6",
                    CoordinateCommentsSection {
                        root: event.clone(),
                        coordinate: event.coordinate(),
                        pending_reply: Some(pending_comment_reply),
                        on_count_change: Some(on_comment_count),
                        cached_muted_posts,
                        cached_blocked_users,
                        cached_muted_words,
                        trailing: Some(rsx! {
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 bg-primary text-primary-foreground rounded-full text-xs font-semibold hover:bg-primary/90 transition inline-flex items-center gap-1.5 cursor-pointer",
                                onclick: move |_| on_open_composer.call(()),
                                MessageCircleIcon { class: "w-3.5 h-3.5".to_string(), filled: false }
                                span { "Comment" }
                            }
                        }),
                    }
                }
            } else {
                div { class: "p-4 space-y-5 text-sm",
                    div { class: "space-y-1.5",
                        h3 { class: "font-semibold text-base", "{parsed.display_title()}" }
                        if !parsed.description.trim().is_empty() {
                            p { class: "text-muted-foreground whitespace-pre-wrap break-words",
                                "{parsed.description}"
                            }
                        }
                        div { class: "flex flex-wrap items-center gap-3 text-xs text-muted-foreground pt-1",
                            span { {format_relative_time_or(parsed.published_at, "just now")} }
                            if let Some(dur) = parsed.duration_secs.and_then(format_video_duration) {
                                span { "· {dur}" }
                            }
                            if let Some((w, h)) = parsed.dimensions {
                                span { "· {w}×{h}" }
                            }
                        }
                    }

                    if !parsed.hashtags.is_empty() {
                        div { class: "space-y-2",
                            h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Topics"
                            }
                            div { class: "flex flex-wrap gap-1.5",
                                for tag in parsed.hashtags.iter() {
                                    {
                                        let t = tag.clone();
                                        rsx! {
                                            button {
                                                key: "dt-{tag}",
                                                r#type: "button",
                                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-muted hover:bg-accent text-xs font-medium transition cursor-pointer",
                                                onclick: move |_| on_select_hashtag.call(t.clone()),
                                                HashIcon { class: "w-3 h-3 text-muted-foreground".to_string() }
                                                span { "{tag}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if !parsed.credits.is_empty() {
                        div { class: "space-y-2",
                            h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Credits & References"
                            }
                            div { class: "space-y-1.5",
                                for (idx, credit) in parsed.credits.iter().enumerate() {
                                    {
                                        let target_route = match &credit.target {
                                            VideoCreditTarget::Person { pubkey_hex } => {
                                                crate::route_paths::address(&(profile_route_id(pubkey_hex)))
                                            }
                                            VideoCreditTarget::Video { coordinate } => {
                                                crate::route_paths::address(&(coordinate.clone()))
                                            }
                                            VideoCreditTarget::Event { event_id } => {
                                                crate::route_paths::address(&(event_id.clone()))
                                            }
                                        };
                                        rsx! {
                                            Link {
                                                key: "cred-{idx}",
                                                to: target_route,
                                                class: "flex items-center justify-between px-3 py-2 rounded-lg bg-muted/60 hover:bg-accent transition text-xs",
                                                span { class: "font-medium truncate", "{credit.label}" }
                                                ExternalLinkIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Actions list
                    div { class: "pt-3 border-t border-border space-y-1.5",
                        button {
                            r#type: "button",
                            class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left transition cursor-pointer",
                            onclick: {
                                let addr = route_id.clone();
                                move |_| {
                                    let uri = format!("nostr:{addr}");
                                    spawn(async move {
                                        if copy_to_clipboard(&uri).await.is_ok() {
                                            toast.success("Copied Nostr link".to_string(), ToastOptions::new());
                                        }
                                    });
                                }
                            },
                            CopyIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                            span { "Copy Nostr Link" }
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left transition cursor-pointer",
                            onclick: {
                                let addr = route_id.clone();
                                move |_| {
                                    nav.push(crate::route_paths::address(&(addr.clone())));
                                }
                            },
                            ExternalLinkIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                            span { "Open Direct Permalink" }
                        }
                        if has_signer {
                            button {
                                r#type: "button",
                                class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left transition cursor-pointer",
                                onclick: move |_| on_open_save_list.call(()),
                                ListIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                span { "Save to Video List" }
                            }
                            button {
                                r#type: "button",
                                class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left transition cursor-pointer",
                                onclick: {
                                    let eid = event_id_hex.clone();
                                    move |_| {
                                        let id = eid.clone();
                                        spawn(async move {
                                            match nostr_client::mute_post(id).await {
                                                Ok(()) => toast.success("Muted short".to_string(), ToastOptions::new()),
                                                Err(e) => toast.error(e, ToastOptions::new()),
                                            }
                                        });
                                    }
                                },
                                EyeOffIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                span { "Mute Short" }
                            }
                            button {
                                r#type: "button",
                                class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left text-destructive transition cursor-pointer",
                                onclick: {
                                    let pk = author_pk.clone();
                                    move |_| {
                                        let target = pk.clone();
                                        spawn(async move {
                                            match nostr_client::block_user(target).await {
                                                Ok(()) => toast.success("Blocked author".to_string(), ToastOptions::new()),
                                                Err(e) => toast.error(e, ToastOptions::new()),
                                            }
                                        });
                                    }
                                },
                                EyeOffIcon { class: "w-4 h-4".to_string() }
                                span { "Block Author" }
                            }
                            button {
                                r#type: "button",
                                class: "w-full px-3 py-2 rounded-lg hover:bg-accent flex items-center gap-2.5 text-left text-destructive transition cursor-pointer",
                                onclick: move |_| on_open_report.call(()),
                                FlagIcon { class: "w-4 h-4".to_string() }
                                span { "Report Content" }
                            }
                        }
                    }
                }
            }
        }
    }
}
