//! Podcast Episode Card Component
//!
//! Displays a single podcast episode with play controls, passive progress &
//! offline status badges, and a compact overflow action menu matching
//! [`crate::components::music::TrackCard`].
use dioxus::prelude::*;
#[cfg(all(feature = "web", target_arch = "wasm32"))]
use dioxus::web::WebEventExt;
/// Default episode artwork fallback URL (local asset)
const DEFAULT_EPISODE_ARTWORK: &str = "/icons/icon-512.svg";

use crate::components::downloads::DownloadMenuItem;
use crate::components::{
    icons, is_target_pinned_reactive, ActionMenuPanel, ActionMenuTrigger, PinReferencePort,
    PinToBoardModal,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::services::podcast_rss::format_duration;
pub use crate::stores::audio::podcast_episode::DisplayEpisode;
use crate::stores::downloads::model::{DownloadStatus, PlaybackPosition};
use crate::stores::downloads::progress;
use crate::stores::downloads::store as downloads_store;
use crate::stores::music_library;
use crate::stores::music_player::{self, MusicPlayerStateStoreExt, MusicTrack};
use crate::stores::nostr_client;
use crate::stores::nostr_music::{PodcastAddr, TrackSource};
use nostrblue_protocol::nips::nip73::ExternalContentId;
use nostrblue_protocol::pinboards::{BoardDomainId, PinContentType};
use nostrblue_ui::action_menu::MENU_ITEM_CLASS;
use nostrblue_ui::{ToastOptions, Toasts};

impl DisplayEpisode {
    /// Get route to the podcast show page
    pub fn get_show_route(&self) -> Option<crate::route_paths::RoutePath> {
        match &self.source {
            TrackSource::NostrPodcast { pubkey, addr, .. } => {
                if let Some(naddr) = crate::stores::nostr_music::show_share_bech32(pubkey, addr) {
                    return Some(crate::route_paths::podcast_nostr_detail(&(naddr)));
                }
                None
            }
            TrackSource::RssPodcast { podcast_id, .. } => {
                podcast_id.map(|id| crate::route_paths::podcast_rss_feed_detail(&(id.to_string())))
            }
            _ => None,
        }
    }
    /// Get route to the episode detail page
    pub fn get_episode_route(&self) -> Option<crate::route_paths::RoutePath> {
        match &self.source {
            TrackSource::NostrPodcast { pubkey, addr, .. } => {
                if let Some(naddr) = crate::stores::nostr_music::episode_share_bech32(pubkey, addr) {
                    return Some(crate::route_paths::podcast_nostr_episode_detail(&(naddr)));
                }
                None
            }
            TrackSource::RssPodcast {
                podcast_id,
                episode_guid,
                ..
            } => podcast_id.map(|id| {
                crate::route_paths::podcast_rss_episode_detail(
                    &id.to_string(),
                    urlencoding::encode(episode_guid).as_ref(),
                )
            }),
            _ => None,
        }
    }
}

/// Resolve the pinboard target reference for a podcast episode (Legacy Nostr
/// coordinate, NIP-F4 event ID, or NIP-73 RSS episode GUID).
fn episode_pin_reference(source: &TrackSource) -> Option<PinReferencePort> {
    match source {
        TrackSource::NostrPodcast { addr, .. } => match addr {
            PodcastAddr::Legacy { coordinate, .. } if !coordinate.trim().is_empty() => {
                Some(PinReferencePort::Coordinate {
                    address: coordinate.trim().to_string(),
                    relay_hint: None,
                })
            }
            PodcastAddr::F4 { event_id } if !event_id.trim().is_empty() => {
                Some(PinReferencePort::Event {
                    id: event_id.trim().to_string(),
                    relay_hint: None,
                })
            }
            _ => None,
        },
        TrackSource::RssPodcast {
            episode_guid,
            feed_url,
            ..
        } if !episode_guid.trim().is_empty() => Some(PinReferencePort::External {
            content: ExternalContentId::PodcastEpisode(episode_guid.trim().to_string()),
            hint: (!feed_url.trim().is_empty()).then(|| feed_url.trim().to_string()),
        }),
        _ => None,
    }
}

/// Whether a DOM event target inside the episode card belongs to a nested
/// control (link, button, menu) rather than the card root itself.
#[cfg(all(feature = "web", target_arch = "wasm32"))]
fn event_target_is_control(event: &web_sys::Event) -> bool {
    crate::platform::dom::target_matches(event, crate::platform::dom::CONTROL_IN_CARD_SELECTOR)
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
fn key_press_is_on_a_control(evt: &KeyboardEvent) -> bool {
    evt.data
        .try_as_web_event()
        .is_some_and(|event| event_target_is_control(event.as_ref()))
}

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
fn key_press_is_on_a_control(_evt: &KeyboardEvent) -> bool {
    false
}

/// Compact passive progress indicator derived from saved playback position.
struct ProgressDisplay {
    label: String,
    tooltip: String,
    percent: Option<f64>,
}

fn format_remaining_time(secs: u64) -> String {
    if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m > 0 {
            format!("{h}h {m}m left")
        } else {
            format!("{h}h left")
        }
    } else if secs >= 60 {
        format!("{}m left", secs / 60)
    } else {
        "<1m left".to_string()
    }
}

fn build_progress_display(
    pos: PlaybackPosition,
    episode_duration: Option<u64>,
) -> Option<ProgressDisplay> {
    if !pos.position_secs.is_finite() || pos.position_secs < 5.0 {
        return None;
    }
    let total = pos
        .duration_secs
        .filter(|d| d.is_finite() && *d > 0.0)
        .or_else(|| episode_duration.filter(|&d| d > 0).map(|d| d as f64));
    if let Some(total) = total
        && total > pos.position_secs
    {
        let remaining = (total - pos.position_secs).round().max(1.0) as u64;
        let pct = ((pos.position_secs / total) * 100.0).clamp(1.0, 99.0);
        return Some(ProgressDisplay {
            label: format_remaining_time(remaining),
            tooltip: format!(
                "{} / {}",
                format_duration(pos.position_secs as u64),
                format_duration(total as u64)
            ),
            percent: Some(pct),
        });
    }
    let elapsed = pos.position_secs as u64;
    Some(ProgressDisplay {
        label: format!("{} played", format_duration(elapsed)),
        tooltip: format!("Resume at {}", format_duration(elapsed)),
        percent: None,
    })
}

#[derive(Props, Clone, PartialEq)]
pub struct PodcastEpisodeCardProps {
    /// The episode to display
    pub episode: DisplayEpisode,
    /// Show podcast title
    #[props(default = true)]
    pub show_podcast_title: bool,
    /// Show description preview
    #[props(default = true)]
    pub show_description: bool,
    /// Optional playlist for continuous playback
    /// Uses Rc to avoid O(n²) cloning when used in episode lists
    #[props(default)]
    pub playlist: Option<std::rc::Rc<Vec<MusicTrack>>>,
}
/// Podcast episode card component
#[component]
pub fn PodcastEpisodeCard(props: PodcastEpisodeCardProps) -> Element {
    let episode = &props.episode;
    let track = episode.to_music_track();

    let is_playing = use_memo(use_reactive((&episode.id,), move |(episode_id_for_memo,)| {
        let store = music_player::MUSIC_PLAYER.resolve();
        let current = store.current_track().cloned();
        if let Some(ref cur) = current {
            cur.id == episode_id_for_memo && store.is_playing().cloned()
        } else {
            false
        }
    }));

    let library_key = music_library::track_key(&track);
    let is_saved = use_memo(use_reactive((&library_key,), move |(key_for_saved,)| {
        music_library::is_saved(&key_for_saved)
    }));

    let mut menu_open = use_signal(|| false);
    let mut pin_modal_open = use_signal(|| false);
    let mut saved_position = use_signal(|| None::<PlaybackPosition>);
    let mut marked_played = use_signal(|| None::<bool>);
    let mut loaded_episode_id = use_signal(|| episode.id.clone());
    let progress_guard = use_stale_guard();

    let playing_now = *is_playing.read();
    use_effect(use_reactive(
        (&episode.id, &episode.is_live, &playing_now),
        move |(ep_id, is_live, _is_playing)| {
            if *loaded_episode_id.peek() != ep_id {
                loaded_episode_id.set(ep_id.clone());
                marked_played.set(None);
                saved_position.set(None);
            }
            let stamp = progress_guard.bump();
            if is_live {
                saved_position.set(None);
                return;
            }
            spawn(async move {
                let pos = progress::get_position(&ep_id).await;
                if !progress_guard.is_stale(stamp) {
                    if pos.is_some() && *marked_played.peek() == Some(true) {
                        marked_played.set(None);
                    }
                    saved_position.set(pos);
                }
            });
        },
    ));

    let playlist = props.playlist.clone();
    let play_episode = {
        let track_for_play = track.clone();
        let playlist_for_play = playlist.clone();
        use_callback(move |(): ()| {
            let playlist_vec = playlist_for_play.as_ref().map(|rc| (**rc).clone());
            music_player::play_or_toggle_track(track_for_play.clone(), playlist_vec, None);
        })
    };

    let handle_play = move |_e: Event<MouseData>| {
        // Guard against clicks on interactive elements inside the card.
        #[cfg(all(feature = "web", target_arch = "wasm32"))]
        {
            let on_a_control = _e
                .data
                .try_as_web_event()
                .is_some_and(|event| event_target_is_control(event.as_ref()));
            if on_a_control {
                return;
            }
        }
        play_episode.call(());
    };

    let has_signer = *nostr_client::HAS_SIGNER.read();
    let pin_reference = episode_pin_reference(&episode.source);
    let is_pinned = pin_reference
        .as_ref()
        .is_some_and(is_target_pinned_reactive);
    let show_route = episode.get_show_route();

    let download_item = if episode.is_live {
        None
    } else {
        downloads_store::find_item_for_track(&track)
    };
    let download_id_for_reset = download_item.as_ref().map(|i| i.id.clone());
    let download_completed = download_item.as_ref().is_some_and(|i| i.play_completed);
    let current_saved_pos = *saved_position.read();
    let is_played = match *marked_played.read() {
        Some(v) => v,
        None => download_completed,
    };
    let progress_display = if !episode.is_live && !is_played {
        current_saved_pos.and_then(|pos| build_progress_display(pos, episode.duration))
    } else {
        None
    };
    let has_progress_to_reset = is_played || progress_display.is_some();

    let duration_str = episode
        .duration
        .map(format_duration)
        .unwrap_or_else(|| "--:--".to_string());
    let image_url = episode
        .image
        .clone()
        .or(episode.podcast_image.clone())
        .unwrap_or_else(|| DEFAULT_EPISODE_ARTWORK.to_string());
    let episode_label = match (episode.season, episode.episode_number) {
        (Some(s), Some(e)) => Some(format!("S{}E{}", s, e)),
        (None, Some(e)) => Some(format!("Ep. {}", e)),
        _ => None,
    };
    let source_badge = match &episode.source {
        TrackSource::NostrPodcast { .. } => ("N", "bg-purple-500/20 text-purple-400"),
        TrackSource::RssPodcast { .. } => ("R", "bg-green-500/20 text-green-400"),
        _ => ("?", "bg-muted text-muted-foreground"),
    };
    let has_v4v = episode.value.is_some();
    let effective_duration_secs = current_saved_pos
        .and_then(|p| p.duration_secs)
        .or_else(|| episode.duration.map(|d| d as f64));

    rsx! {
        div {
            class: "flex items-start gap-3 p-3 hover:bg-muted/50 rounded-lg transition group cursor-pointer",
            role: "button",
            tabindex: "0",
            "data-card-root": "true",
            onclick: handle_play,
            onkeydown: move |evt: KeyboardEvent| {
                if key_press_is_on_a_control(&evt) {
                    return;
                }
                let activate = match evt.key() {
                    Key::Enter => true,
                    Key::Character(ref key) => key == " ",
                    _ => false,
                };
                if activate {
                    evt.prevent_default();
                    play_episode.call(());
                }
            },
            div { class: "relative shrink-0",
                img {
                    src: "{image_url}",
                    alt: "{episode.title}",
                    class: "w-16 h-16 rounded-lg object-cover",
                    loading: "lazy",
                    referrerpolicy: "no-referrer",
                }
                div { class: "absolute -top-1 -right-1 w-4 h-4 rounded-full flex items-center justify-center text-[9px] font-bold {source_badge.1}",
                    "{source_badge.0}"
                }
                if episode.is_live {
                    div { class: "absolute -top-1 -left-1 px-1.5 py-0.5 rounded flex items-center gap-1 bg-red-600 text-white text-[9px] font-bold uppercase",
                        span { class: "w-1.5 h-1.5 rounded-full bg-white animate-pulse" }
                        "Live"
                    }
                }
                button {
                    r#type: "button",
                    aria_label: if *is_playing.read() {
                        format!("Pause {}", episode.title)
                    } else {
                        format!("Play {}", episode.title)
                    },
                    class: "absolute inset-0 flex items-center justify-center bg-black/40 opacity-0 group-hover:opacity-100 pointer-coarse:opacity-100 transition rounded-lg",
                    onclick: move |e: Event<MouseData>| {
                        e.stop_propagation();
                        play_episode.call(());
                    },
                    if *is_playing.read() {
                        icons::PauseIcon { class: "w-5 h-5" }
                    } else {
                        icons::PlayIcon { class: "w-5 h-5" }
                    }
                }
            }
            div { class: "flex-1 min-w-0",
                div { class: "flex items-center gap-2",
                    if let Some(ref label) = episode_label {
                        span { class: "text-xs text-muted-foreground font-medium shrink-0", "{label}" }
                    }
                    if let Some(episode_route) = episode.get_episode_route() {
                        Link {
                            to: episode_route,
                            class: if *is_playing.read() { "font-medium text-sm truncate text-primary hover:underline" } else { "font-medium text-sm truncate hover:text-primary hover:underline" },
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            "{episode.title}"
                        }
                    } else {
                        span { class: if *is_playing.read() { "font-medium text-sm truncate text-primary" } else { "font-medium text-sm truncate" },
                            "{episode.title}"
                        }
                    }
                }
                if props.show_podcast_title {
                    if let Some(ref route) = show_route {
                        Link {
                            to: route.clone(),
                            class: "text-xs text-muted-foreground truncate hover:text-primary hover:underline transition block",
                            onclick: move |e: MouseEvent| e.stop_propagation(),
                            "{episode.podcast_title}"
                        }
                    } else {
                        div { class: "text-xs text-muted-foreground truncate",
                            "{episode.podcast_title}"
                        }
                    }
                }
                if props.show_description {
                    if let Some(ref desc) = episode.description {
                        div { class: "text-xs text-muted-foreground line-clamp-2 mt-1",
                            {strip_html(desc)}
                        }
                    }
                }
                div { class: "flex items-center flex-wrap gap-x-3 gap-y-1 mt-1",
                    span { class: "text-xs text-muted-foreground tabular-nums", "{duration_str}" }
                    if let Some(ref date) = episode.pub_date {
                        span { class: "text-xs text-muted-foreground", "{format_date(date)}" }
                    }
                    if !episode.is_live {
                        if is_played {
                            span {
                                class: "inline-flex items-center gap-1 text-[10px] px-1.5 py-0.5 rounded bg-muted text-muted-foreground font-medium",
                                title: "Episode played",
                                icons::CheckIcon { class: "w-3 h-3 text-primary".to_string() }
                                "Played"
                            }
                        } else if let Some(ref prog) = progress_display {
                            span {
                                class: "inline-flex items-center gap-1.5 text-[11px] text-primary font-medium tabular-nums",
                                title: "{prog.tooltip}",
                                if let Some(pct) = prog.percent {
                                    span { class: "w-8 h-1 rounded-full bg-muted overflow-hidden inline-block",
                                        span {
                                            class: "block h-full bg-primary rounded-full",
                                            style: "width: {pct:.0}%",
                                        }
                                    }
                                }
                                "{prog.label}"
                            }
                        }
                    }
                    div { class: "flex items-center gap-1.5",
                        if let Some(ref item) = download_item {
                            match item.status {
                                DownloadStatus::Completed => rsx! {
                                    span {
                                        class: "inline-flex items-center text-primary",
                                        title: "Downloaded for offline listening",
                                        icons::CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                },
                                DownloadStatus::Downloading => {
                                    let pct = item
                                        .progress()
                                        .map(|p| format!("{}%", (p * 100.0) as u32))
                                        .unwrap_or_else(|| "...".to_string());
                                    rsx! {
                                        span {
                                            class: "text-[10px] px-1.5 py-0.5 bg-primary/15 text-primary rounded font-medium tabular-nums",
                                            title: "Downloading for offline listening",
                                            "{pct}"
                                        }
                                    }
                                }
                                DownloadStatus::Queued => rsx! {
                                    span {
                                        class: "inline-flex items-center text-muted-foreground animate-pulse",
                                        title: "Queued for offline download",
                                        icons::DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                },
                                DownloadStatus::Paused => rsx! {
                                    span {
                                        class: "text-[10px] px-1.5 py-0.5 bg-muted text-muted-foreground rounded",
                                        title: "Download paused",
                                        "Paused"
                                    }
                                },
                                DownloadStatus::Failed => rsx! {
                                    span {
                                        class: "inline-flex items-center text-destructive",
                                        title: "Download failed",
                                        icons::RotateCwIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                },
                            }
                        }
                        if episode.chapters_url.is_some() {
                            span {
                                class: "text-[10px] px-1.5 py-0.5 bg-muted rounded text-muted-foreground",
                                title: "Has chapters",
                                "Ch"
                            }
                        }
                        if episode.has_transcript {
                            span {
                                class: "text-[10px] px-1.5 py-0.5 bg-muted rounded text-muted-foreground",
                                title: "Has transcript",
                                "Tx"
                            }
                        }
                        if has_v4v {
                            span {
                                class: "text-amber-500",
                                title: "Supports Value4Value",
                                icons::ZapIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                }
            }
            // Always-visible 3-dot overflow menu matching TrackCard so episode
            // titles and metadata retain full horizontal space on mobile and desktop.
            div { class: "relative shrink-0 self-center",
                ActionMenuTrigger {
                    label: format!("Actions for {}", episode.title),
                    is_open: menu_open,
                    class: Some("p-1.5 sm:p-2 rounded-full hover:bg-accent transition-colors text-muted-foreground hover:text-foreground cursor-pointer".to_string()),
                    icon_class: "w-4 h-4 sm:w-5 sm:h-5".to_string(),
                }
                if *menu_open.read() {
                    ActionMenuPanel {
                        label: format!("Actions for {}", episode.title),
                        is_open: menu_open,
                        class: Some("absolute end-0 top-full mt-1.5 w-52 bg-background border border-border rounded-lg shadow-lg z-50 py-1 text-xs font-medium text-foreground max-h-[70vh] overflow-y-auto".to_string()),
                        button {
                            r#type: "button",
                            role: "menuitem",
                            class: "{MENU_ITEM_CLASS} cursor-pointer",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                menu_open.set(false);
                                play_episode.call(());
                            },
                            if *is_playing.read() {
                                icons::PauseIcon { class: "w-4 h-4 shrink-0" }
                                span { "Pause" }
                            } else {
                                icons::PlayIcon { class: "w-4 h-4 shrink-0" }
                                span { "Play" }
                            }
                        }
                        if !episode.is_live {
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: "{MENU_ITEM_CLASS} cursor-pointer",
                                onclick: {
                                    let t = track.clone();
                                    move |e: MouseEvent| {
                                        e.stop_propagation();
                                        music_player::play_next(t.clone());
                                        menu_open.set(false);
                                    }
                                },
                                icons::ListIcon { class: "w-4 h-4 shrink-0" }
                                span { "Play Next" }
                            }
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: "{MENU_ITEM_CLASS} cursor-pointer",
                                onclick: {
                                    let t = track.clone();
                                    move |e: MouseEvent| {
                                        e.stop_propagation();
                                        music_player::add_to_queue(t.clone());
                                        menu_open.set(false);
                                    }
                                },
                                icons::PlusIcon { class: "w-4 h-4 shrink-0" }
                                span { "Add to Queue" }
                            }
                            if !is_played {
                                button {
                                    r#type: "button",
                                    role: "menuitem",
                                    class: "{MENU_ITEM_CLASS} cursor-pointer",
                                    onclick: {
                                        let ep_id = episode.id.clone();
                                        let dur_opt = effective_duration_secs;
                                        move |e: MouseEvent| {
                                            e.stop_propagation();
                                            let dur = dur_opt.unwrap_or(60.0).max(60.0);
                                            progress::note_playback_position(&ep_id, dur, Some(dur));
                                            saved_position.set(None);
                                            marked_played.set(Some(true));
                                            menu_open.set(false);
                                        }
                                    },
                                    icons::CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    span { "Mark as Played" }
                                }
                            }
                            if has_progress_to_reset {
                                button {
                                    r#type: "button",
                                    role: "menuitem",
                                    class: "{MENU_ITEM_CLASS} cursor-pointer",
                                    onclick: {
                                        let ep_id = episode.id.clone();
                                        let dur_opt = effective_duration_secs;
                                        let dl_id_opt = download_id_for_reset.clone();
                                        move |e: MouseEvent| {
                                            e.stop_propagation();
                                            saved_position.set(None);
                                            marked_played.set(Some(false));
                                            menu_open.set(false);
                                            let ep_id = ep_id.clone();
                                            let dl_id_opt = dl_id_opt.clone();
                                            spawn(async move {
                                                #[cfg(feature = "native")]
                                                {
                                                    let _ = crate::stores::downloads::db::delete_position(&ep_id).await;
                                                    if let Some(dl_id) = dl_id_opt {
                                                        let updated_item = {
                                                            let mut state = downloads_store::DOWNLOADS.write();
                                                            state.items.iter_mut().find(|i| i.id == dl_id).map(|item| {
                                                                item.play_completed = false;
                                                                item.clone()
                                                            })
                                                        };
                                                        if let Some(item) = updated_item {
                                                            let _ = crate::stores::downloads::db::upsert_item(&item).await;
                                                        }
                                                    }
                                                    let _ = dur_opt;
                                                }
                                                #[cfg(feature = "web")]
                                                {
                                                    let dur = dur_opt.unwrap_or(60.0).max(60.0);
                                                    progress::note_playback_position(&ep_id, dur, Some(dur));
                                                    let _ = dl_id_opt;
                                                }
                                                #[cfg(all(not(feature = "native"), not(feature = "web")))]
                                                {
                                                    let _ = (ep_id, dur_opt, dl_id_opt);
                                                }
                                            });
                                        }
                                    },
                                    icons::RotateCwIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    span { "Reset Progress" }
                                }
                            }
                        }
                        if has_signer {
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: "{MENU_ITEM_CLASS} cursor-pointer",
                                onclick: {
                                    let t = track.clone();
                                    let key = library_key.clone();
                                    move |e: MouseEvent| {
                                        e.stop_propagation();
                                        menu_open.set(false);
                                        if !nostr_client::has_signer() {
                                            return;
                                        }
                                        let remove = music_library::is_saved(&key);
                                        let t = t.clone();
                                        let key = key.clone();
                                        spawn(async move {
                                            let _ = if remove {
                                                music_library::remove_track(&key).await
                                            } else {
                                                music_library::add_track(&t).await
                                            };
                                        });
                                    }
                                },
                                icons::BookmarkIcon {
                                    class: "w-4 h-4 shrink-0".to_string(),
                                    filled: *is_saved.read(),
                                }
                                span {
                                    if *is_saved.read() {
                                        "Remove Saved Episode"
                                    } else {
                                        "Save Episode"
                                    }
                                }
                            }
                            if pin_reference.is_some() {
                                button {
                                    r#type: "button",
                                    role: "menuitem",
                                    class: "{MENU_ITEM_CLASS} cursor-pointer",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        menu_open.set(false);
                                        pin_modal_open.set(true);
                                    },
                                    icons::PinIcon {
                                        class: "w-4 h-4 shrink-0".to_string(),
                                        filled: is_pinned,
                                    }
                                    span {
                                        if is_pinned {
                                            "Saved to Mixtape"
                                        } else {
                                            "Save to Mixtape"
                                        }
                                    }
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            role: "menuitem",
                            class: "{MENU_ITEM_CLASS} cursor-pointer",
                            onclick: {
                                let share_url = track.share_url();
                                move |e: MouseEvent| {
                                    e.stop_propagation();
                                    menu_open.set(false);
                                    let url = share_url.clone();
                                    let toast = try_consume_context::<Toasts>();
                                    spawn(async move {
                                        match crate::platform::clipboard::copy_to_clipboard(&url).await {
                                            Ok(()) => {
                                                if let Some(t) = toast {
                                                    t.success(
                                                        "Episode link copied".to_string(),
                                                        ToastOptions::new()
                                                            .duration(std::time::Duration::from_secs(2))
                                                            .permanent(false),
                                                    );
                                                }
                                            }
                                            Err(_) => {
                                                if let Some(t) = toast {
                                                    t.error(
                                                        "Could not copy link".to_string(),
                                                        ToastOptions::new()
                                                            .duration(std::time::Duration::from_secs(2))
                                                            .permanent(false),
                                                    );
                                                }
                                            }
                                        }
                                    });
                                }
                            },
                            icons::ShareIcon { class: "w-4 h-4 shrink-0" }
                            span { "Share Episode" }
                        }
                        if props.show_podcast_title {
                            if let Some(route) = show_route.clone() {
                                Link {
                                    to: route,
                                    role: "menuitem",
                                    class: "{MENU_ITEM_CLASS} cursor-pointer",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        menu_open.set(false);
                                    },
                                    icons::PodcastIcon { class: "w-4 h-4 shrink-0" }
                                    span { "View Show" }
                                }
                            }
                        }
                        if !episode.is_live {
                            DownloadMenuItem {
                                track: track.clone(),
                                menu_open,
                            }
                        }
                    }
                }
            }
            if *pin_modal_open.read() {
                if let Some(ref reference) = pin_reference {
                    div {
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        onkeydown: move |e: KeyboardEvent| e.stop_propagation(),
                        PinToBoardModal {
                            content_type: PinContentType::Podcast,
                            reference: reference.clone(),
                            title: Some(episode.title.clone()),
                            image: episode.image.clone().or(episode.podcast_image.clone()),
                            domain_preset: Some(BoardDomainId::Mixtape),
                            on_close: move |_| pin_modal_open.set(false),
                        }
                    }
                }
            }
        }
    }
}
/// Skeleton loader for podcast episode card
#[component]
pub fn PodcastEpisodeCardSkeleton() -> Element {
    rsx! {
        div { class: "flex items-start gap-3 p-3 rounded-lg animate-pulse",
            div { class: "w-16 h-16 bg-muted rounded-lg shrink-0" }
            div { class: "flex-1 min-w-0 space-y-2",
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-3 bg-muted rounded w-1/2" }
                div { class: "h-3 bg-muted rounded w-full" }
                div { class: "flex gap-2",
                    div { class: "h-3 bg-muted rounded w-12" }
                    div { class: "h-3 bg-muted rounded w-16" }
                }
            }
            div { class: "w-8 h-8 bg-muted rounded-full shrink-0 self-center" }
        }
    }
}
/// Strip HTML tags from text using ammonia for secure sanitization
fn strip_html(html: &str) -> String {
    use ammonia::Builder;
    use std::collections::HashSet;
    Builder::new()
        .tags(HashSet::new())
        .clean(html)
        .to_string()
        .trim()
        .to_string()
}
/// Format date string for display
fn format_date(date_str: &str) -> String {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(date_str) {
        return dt.format("%b %d, %Y").to_string();
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(date_str) {
        return dt.format("%b %d, %Y").to_string();
    }
    date_str.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episode_pin_reference_maps_all_podcast_sources() {
        let legacy = TrackSource::NostrPodcast {
            pubkey: "aa".repeat(32),
            podcast_title: "Show".into(),
            addr: PodcastAddr::Legacy {
                coordinate: format!("30054:{}:ep-1", "aa".repeat(32)),
                d_tag: "ep-1".into(),
            },
        };
        assert_eq!(
            episode_pin_reference(&legacy),
            Some(PinReferencePort::Coordinate {
                address: format!("30054:{}:ep-1", "aa".repeat(32)),
                relay_hint: None,
            })
        );

        let f4 = TrackSource::NostrPodcast {
            pubkey: "aa".repeat(32),
            podcast_title: "Show".into(),
            addr: PodcastAddr::F4 {
                event_id: "bb".repeat(32),
            },
        };
        assert_eq!(
            episode_pin_reference(&f4),
            Some(PinReferencePort::Event {
                id: "bb".repeat(32),
                relay_hint: None,
            })
        );

        let rss = TrackSource::RssPodcast {
            feed_url: "https://example.com/feed.xml".into(),
            podcast_id: Some(42),
            episode_guid: "ep-guid-123".into(),
            podcast_title: "RSS Show".into(),
        };
        assert_eq!(
            episode_pin_reference(&rss),
            Some(PinReferencePort::External {
                content: ExternalContentId::PodcastEpisode("ep-guid-123".into()),
                hint: Some("https://example.com/feed.xml".into()),
            })
        );
    }

    #[test]
    fn remaining_time_and_progress_display_format_cleanly() {
        assert_eq!(format_remaining_time(45), "<1m left");
        assert_eq!(format_remaining_time(600), "10m left");
        assert_eq!(format_remaining_time(3600), "1h left");
        assert_eq!(format_remaining_time(5400), "1h 30m left");

        let pos = PlaybackPosition {
            position_secs: 900.0,
            duration_secs: Some(3600.0),
            updated_at: 100,
        };
        let disp = build_progress_display(pos, Some(3600)).expect("valid progress");
        assert_eq!(disp.label, "45m left");
        assert_eq!(disp.percent, Some(25.0));

        let too_short = PlaybackPosition {
            position_secs: 3.0,
            duration_secs: Some(3600.0),
            updated_at: 100,
        };
        assert!(build_progress_display(too_short, Some(3600)).is_none());
    }
}
