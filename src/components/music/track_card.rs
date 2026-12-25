//! A track in a list (a row) and a track on a shelf (a square cover).
//! Both are drawn from one state: whether the track is the one playing,
//! who its artist is, where its links lead, and the library.

use crate::components::board::item_selector::PinToBoardModal;
use crate::components::{icons, ActionMenuPanel, ActionMenuTrigger, WotAuthorCue};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::music_library;
use crate::stores::music_player::{self, MusicPlayerStateStoreExt, MusicTrack};
use crate::stores::nostr_client;
use crate::stores::nostr_music::TrackSource;
use crate::stores::pin_boards_store::{
    is_target_pinned_reactive, BoardDomainId, PinContentType, PinReference,
};
use crate::stores::profiles;
use crate::utils::duration::format_duration_timecode_padded;
use crate::utils::format::format_sats_with_unit;
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;
use nostrblue_ui::action_menu::MENU_ITEM_CLASS;
use std::sync::Arc;

use super::add_to_playlist_sheet::AddToPlaylistSheet;
use super::FALLBACK_ART_URL;

/// What the track cards show of a track, and do with it — everything but
/// the shape.
#[derive(Clone, PartialEq)]
pub struct TrackCardState {
    /// Whether the track is the one playing now.
    pub is_playing: Memo<bool>,
    /// The artist as their profile names them; the track's own name for
    /// them until that has been looked up.
    pub artist_name: ReadSignal<String>,
    /// Start the track, or pause it when it is the one playing.
    pub play: Callback<()>,
    pub is_saved: Memo<bool>,
    /// Save the track to the library, or remove it from there.
    pub toggle_library: Callback<MouseEvent>,
    pub playlist_sheet_open: Signal<bool>,
    /// Letter, name and colour of the badge that says where a track is from.
    pub source_badge: (&'static str, &'static str, &'static str),
    /// The cover, or the stand-in once the cover has failed to load.
    pub art_src: Signal<String>,
    /// Where the artist's name leads, where it leads anywhere.
    pub artist_route: Option<Route>,
}

/// The state the track cards share (see [`TrackCardState`]). `playlist` is
/// what plays after the track, for a list that is a queue.
fn use_track_card(track: &MusicTrack, playlist: Option<Arc<Vec<MusicTrack>>>) -> TrackCardState {
    let track_id = track.id.clone();
    let is_playing = use_memo(move || {
        let store = music_player::MUSIC_PLAYER.resolve();
        let current = store.current_track().cloned();
        if let Some(ref cur) = current {
            cur.id == track_id && store.is_playing().cloned()
        } else {
            false
        }
    });

    // A track that names its artist only by pubkey shows the name on the
    // artist's profile.
    let mut artist_name = use_signal(|| track.artist.clone());
    let lookup = use_stale_guard();
    let artist_pubkey = track.artist_npub.clone();
    let artist_is_unnamed = track.artist.is_empty();
    use_effect(use_reactive(
        (
            &track.id,
            &track.artist,
            &artist_pubkey,
            &artist_is_unnamed,
        ),
        move |(_, track_artist, pubkey_opt, is_unnamed)| {
            artist_name.set(track_artist.clone());
            let stamp = lookup.bump();
            if let Some(pubkey) = pubkey_opt.clone()
                && is_unnamed {
                    spawn(async move {
                        if let Ok(profile) = profiles::fetch_profile(pubkey).await
                            && !lookup.is_stale(stamp) {
                                artist_name.set(profile.get_display_name());
                            }
                    });
                }
        },
    ));

    let track_for_play = track.clone();
    let play = use_callback(move |(): ()| {
        let queue = playlist.as_ref().map(|tracks| (**tracks).clone());
        music_player::play_or_toggle_track(track_for_play.clone(), queue, None);
    });

    // The library, and the playlist a Nostr track can be added to.
    let library_key = music_library::track_key(track);
    let key_for_saved = library_key.clone();
    let is_saved = use_memo(move || music_library::is_saved(&key_for_saved));
    let playlist_sheet_open = use_signal(|| false);
    let track_for_library = track.clone();
    let key_for_toggle = library_key.clone();
    let toggle_library = use_callback(move |e: MouseEvent| {
        e.stop_propagation();
        if !nostr_client::has_signer() {
            return;
        }
        let remove = music_library::is_saved(&key_for_toggle);
        let track = track_for_library.clone();
        let key = key_for_toggle.clone();
        spawn(async move {
            let _ = if remove {
                music_library::remove_track(&key).await
            } else {
                music_library::add_track(&track).await
            };
        });
    });

    let art_url = track
        .album_art_url
        .clone()
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| FALLBACK_ART_URL.to_string());
    let mut art_src = use_signal(|| art_url.clone());
    let url_for_sync = art_url.clone();
    use_effect(use_reactive((&url_for_sync,), move |(url,)| {
        art_src.set(url);
    }));

    TrackCardState {
        is_playing,
        artist_name: artist_name.into(),
        play,
        is_saved,
        toggle_library,
        playlist_sheet_open,
        source_badge: source_badge(&track.source),
        art_src,
        artist_route: artist_route(track),
    }
}

/// Letter, name and colour of the badge that says where a track is from.
fn source_badge(source: &TrackSource) -> (&'static str, &'static str, &'static str) {
    match source {
        TrackSource::Wavlake { .. } => ("W", "Wavlake", "bg-orange-500/20 text-orange-400"),
        TrackSource::Nostr { .. } => ("N", "Nostr", "bg-purple-500/20 text-purple-400"),
        TrackSource::NostrPodcast { .. } => {
            ("P", "Nostr Podcast", "bg-green-500/20 text-green-400")
        }
        TrackSource::RssPodcast { .. } => ("R", "RSS Podcast", "bg-green-500/20 text-green-400"),
        TrackSource::RssMusic { .. } => {
            ("RSS", "Podcasting 2.0 Music", "bg-orange-500/20 text-orange-400")
        }
        TrackSource::Radio { .. } => ("LIVE", "Internet Radio", "bg-red-500/20 text-red-400"),
        TrackSource::Bible { .. } => ("B", "Bible", "bg-blue-500/20 text-blue-400"),
        TrackSource::Quran { .. } => ("Q", "Quran", "bg-green-500/20 text-green-400"),
    }
}

/// Where the artist's name leads: the artist's page for most sources, and
/// what a chapter, a surah, a station or a feed has instead of one.
fn artist_route(track: &MusicTrack) -> Option<Route> {
    match &track.source {
        TrackSource::Wavlake { artist_id, .. } => Some(Route::MusicArtist {
            artist_id: artist_id.clone(),
        }),
        TrackSource::Nostr { pubkey, .. } => Some(Route::MusicArtist {
            artist_id: pubkey.clone(),
        }),
        TrackSource::NostrPodcast { pubkey, .. } => Some(Route::AddressViewer {
            address: crate::utils::nips::nip19_urls::profile_route_id(pubkey),
        }),
        #[cfg(feature = "podcasts")]
        TrackSource::RssPodcast { podcast_id, .. } => {
            podcast_id.map(|id| Route::PodcastRssFeedDetail {
                podcast_id: id.to_string(),
            })
        }
        #[cfg(not(feature = "podcasts"))]
        TrackSource::RssPodcast { .. } => None,
        TrackSource::RssMusic { artist, .. } => artist
            .as_ref()
            .map(|a| Route::MusicRssArtist { artist: a.clone() }),
        TrackSource::Radio { pubkey, .. } => Some(Route::AddressViewer {
            address: crate::utils::nips::nip19_urls::profile_route_id(pubkey),
        }),
        #[cfg(feature = "scripture")]
        TrackSource::Bible {
            translation, book, chapter, ..
        } => Some(Route::FaithBibleChapter {
            translation: translation.clone(),
            book: book.clone(),
            chapter: *chapter,
            verse: None,
        }),
        #[cfg(not(feature = "scripture"))]
        TrackSource::Bible { .. } => None,
        #[cfg(feature = "scripture")]
        TrackSource::Quran { surah, ayah, .. } => Some(Route::FaithQuranSurah {
            surah: *surah,
            ayah: *ayah,
        }),
        #[cfg(not(feature = "scripture"))]
        TrackSource::Quran { .. } => None,
    }
}

/// Whether a key press inside the row was made on one of its controls — a
/// link, a button — rather than on the row itself.
#[cfg(feature = "web")]
fn key_press_is_on_a_control(evt: &KeyboardEvent) -> bool {
    crate::platform::dom::target_matches(
        evt.data.as_web_event().as_ref(),
        crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
    )
}

#[cfg(not(feature = "web"))]
fn key_press_is_on_a_control(_evt: &KeyboardEvent) -> bool {
    false
}

/// A track in a list: its cover, its title, who made it, and what can be
/// done with it.
#[derive(Props, Clone, PartialEq)]
pub struct TrackCardProps {
    pub track: MusicTrack,
    #[props(default = false)]
    pub show_album: bool,
    #[props(default = true)]
    pub show_source_badge: bool,
    #[props(default = true)]
    pub show_sats: bool,
    /// What plays after the track, for a list that is a queue (an `Arc`,
    /// so that every row shares one copy).
    #[props(default)]
    pub playlist: Option<Arc<Vec<MusicTrack>>>,
}

/// A track in a list. The row is a button: it plays the track on a click
/// and on Enter or Space, unless the click or the key press was made on
/// one of the links and buttons inside it.
#[component]
pub fn TrackCard(props: TrackCardProps) -> Element {
    let track = props.track.clone();
    let TrackCardState {
        is_playing,
        artist_name,
        play,
        is_saved,
        toggle_library,
        playlist_sheet_open,
        source_badge,
        mut art_src,
        artist_route,
    } = use_track_card(&track, props.playlist.clone());
    let (badge_letter, badge_name, badge_class) = source_badge;
    let can_add_to_playlist = matches!(track.source, TrackSource::Nostr { .. });
    let duration_str = track
        .duration
        .map(|secs| format_duration_timecode_padded(u64::from(secs)))
        .unwrap_or_else(|| "--:--".to_string());
    let sats_earned = track
        .msat_total
        .map(|msats| format_sats_with_unit(msats / 1000));
    let title_route = track
        .get_track_route()
        .or_else(|| track.get_episode_route());
    let album_route = match &track.source {
        TrackSource::Wavlake { album_id, .. } => Some(Route::MusicAlbum {
            album_id: album_id.clone(),
        }),
        TrackSource::RssMusic { feed_id, .. } => Some(Route::MusicRssAlbum { feed_id: *feed_id }),
        _ => None,
    };
    let mut sheet_open = playlist_sheet_open;
    let mut menu_open = use_signal(|| false);
    let mut pin_modal_open = use_signal(|| false);
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let nostr_coordinate = match &track.source {
        TrackSource::Nostr { coordinate, .. } => Some(coordinate.clone()),
        _ => None,
    };
    let is_pinned = nostr_coordinate.as_ref().is_some_and(|coord| {
        let reference = PinReference::Coordinate {
            address: coord.clone(),
            relay_hint: None,
        };
        is_target_pinned_reactive(&reference.d_tag_value())
    });
    rsx! {
        div {
            class: "flex items-center gap-2.5 sm:gap-3 p-2.5 sm:p-3 hover:bg-muted/50 rounded-lg transition group cursor-pointer",
            role: "button",
            tabindex: "0",
            "data-card-root": "true",
            onclick: move |_| play.call(()),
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
                    play.call(());
                }
            },
            div { class: "relative shrink-0",
                img {
                    src: "{art_src}",
                    alt: "Album art",
                    class: "w-12 h-12 sm:w-14 sm:h-14 rounded object-cover",
                    loading: "lazy",
                    referrerpolicy: "no-referrer",
                    onerror: move |_| art_src.set(FALLBACK_ART_URL.to_string()),
                }
                if props.show_source_badge {
                    div {
                        class: "absolute -top-1 -right-1 w-5 h-5 rounded-full flex items-center justify-center text-[10px] font-bold {badge_class}",
                        title: "{badge_name}",
                        "{badge_letter}"
                    }
                }
                button {
                    r#type: "button",
                    class: "absolute inset-0 flex items-center justify-center bg-black/40 opacity-0 group-hover:opacity-100 pointer-coarse:opacity-100 transition rounded",
                    if *is_playing.read() {
                        icons::PauseIcon { class: "w-5 h-5" }
                    } else {
                        icons::PlayIcon { class: "w-5 h-5" }
                    }
                }
            }
            div { class: "flex-1 min-w-0",
                div { class: "font-medium text-sm truncate",
                    {
                        let title_class = if *is_playing.read() { "text-primary" } else { "" };
                        if let Some(route) = title_route {
                            rsx! {
                                Link {
                                    to: route,
                                    class: "hover:underline {title_class}",
                                    onclick: move |e: Event<MouseData>| e.stop_propagation(),
                                    "{track.title}"
                                }
                            }
                        } else {
                            rsx! {
                                span { class: "{title_class}", "{track.title}" }
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-1 min-w-0 text-xs text-muted-foreground",
                    if let Some(route) = artist_route.clone() {
                        Link {
                            to: route,
                            class: "hover:text-foreground hover:underline truncate",
                            onclick: move |e: Event<MouseData>| e.stop_propagation(),
                            "{artist_name}"
                        }
                    } else {
                        span { class: "truncate", "{artist_name}" }
                    }
                    if let TrackSource::Nostr { ref pubkey, .. } | TrackSource::NostrPodcast { ref pubkey, .. } = track.source {
                        WotAuthorCue { author_pubkey: pubkey.clone() }
                    }
                }
                if props.show_album {
                    if let Some(ref album) = track.album {
                        div { class: "text-xs text-muted-foreground truncate",
                            if let Some(route) = album_route {
                                Link {
                                    to: route,
                                    class: "hover:text-foreground hover:underline",
                                    onclick: move |e: Event<MouseData>| e.stop_propagation(),
                                    "{album}"
                                }
                            } else {
                                span { "{album}" }
                            }
                        }
                    }
                }
            }
            div { class: "flex flex-col items-end sm:flex-row sm:items-center sm:gap-3 shrink-0 tabular-nums",
                if props.show_sats {
                    if let Some(sats) = sats_earned.as_deref() {
                        div {
                            class: "flex items-center gap-1 text-[11px] sm:text-xs font-medium text-amber-500 whitespace-nowrap",
                            icons::ZapIcon { class: "w-3.5 h-3.5" }
                            span { "{sats}" }
                        }
                    }
                }
                div { class: "text-[11px] sm:text-xs text-muted-foreground whitespace-nowrap",
                    "{duration_str}"
                }
            }
            // Universal 3-dot overflow menu across all viewport sizes so track
            // metadata always retains full width without duplicate inline buttons.
            div { class: "relative shrink-0",
                ActionMenuTrigger {
                    label: format!("Actions for {}", track.title),
                    is_open: menu_open,
                    class: Some("p-1.5 sm:p-2 rounded-full hover:bg-accent transition-colors text-muted-foreground hover:text-foreground cursor-pointer".to_string()),
                    icon_class: "w-4 h-4 sm:w-5 sm:h-5".to_string(),
                }
                if *menu_open.read() {
                    ActionMenuPanel {
                        label: format!("Actions for {}", track.title),
                        is_open: menu_open,
                        class: Some("absolute right-0 mt-1.5 w-52 bg-background border border-border rounded-lg shadow-lg z-50 py-1 text-xs font-medium text-foreground".to_string()),
                        button {
                            r#type: "button",
                            role: "menuitem",
                            class: "{MENU_ITEM_CLASS} cursor-pointer",
                            onclick: move |e: MouseEvent| {
                                toggle_library.call(e);
                                menu_open.set(false);
                            },
                            icons::BookmarkIcon {
                                class: "w-4 h-4 shrink-0".to_string(),
                                filled: *is_saved.read(),
                            }
                            span {
                                if *is_saved.read() { "Remove from Library" } else { "Save to Library" }
                            }
                        }
                        if can_add_to_playlist && has_signer {
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: "{MENU_ITEM_CLASS} cursor-pointer",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    menu_open.set(false);
                                    sheet_open.set(true);
                                },
                                icons::MusicIcon { class: "w-4 h-4 shrink-0" }
                                span { "Add to Playlist" }
                            }
                            if nostr_coordinate.is_some() {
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
                                        if is_pinned { "Saved to Mixtape" } else { "Save to Mixtape" }
                                    }
                                }
                            }
                        }
                        if !track.is_live_stream {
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
                            TrackDownloadMenuItem {
                                track: track.clone(),
                                menu_open: menu_open,
                            }
                        }
                    }
                }
            }
            if *sheet_open.read() {
                div {
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    AddToPlaylistSheet {
                        open: sheet_open,
                        track: track.clone(),
                    }
                }
            }
            if *pin_modal_open.read() {
                if let Some(ref coord) = nostr_coordinate {
                    div {
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        PinToBoardModal {
                            content_type: PinContentType::Music,
                            reference: PinReference::Coordinate {
                                address: coord.clone(),
                                relay_hint: None,
                            },
                            title: Some(track.title.clone()),
                            image: track.album_art_url.clone(),
                            domain_preset: Some(BoardDomainId::Mixtape),
                            on_close: move |_| pin_modal_open.set(false),
                        }
                    }
                }
            }
        }
    }
}

/// A track on a shelf: its cover, and under it the title and the artist.
#[derive(Props, Clone, PartialEq)]
pub struct ExploreTrackCardProps {
    pub track: MusicTrack,
    /// What plays after the track, for a shelf that is a queue.
    #[props(default)]
    pub playlist: Option<Arc<Vec<MusicTrack>>>,
}

/// The cover card of the Explore "Songs" shelf.
#[component]
pub fn ExploreTrackCard(props: ExploreTrackCardProps) -> Element {
    let track = props.track.clone();
    let TrackCardState {
        is_playing,
        artist_name,
        play,
        is_saved,
        toggle_library,
        playlist_sheet_open,
        source_badge,
        mut art_src,
        artist_route,
    } = use_track_card(&track, props.playlist.clone());
    let (badge_letter, badge_name, badge_class) = source_badge;
    let can_add_to_playlist = matches!(track.source, TrackSource::Nostr { .. });
    let mut sheet_open = playlist_sheet_open;
    let track_for_zap = track.clone();
    rsx! {
        div { class: "group cursor-pointer",
            div {
                class: "relative aspect-square rounded-lg overflow-hidden bg-muted",
                onclick: move |_| play.call(()),
                img {
                    src: "{art_src}",
                    alt: "Album art",
                    class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                    loading: "lazy",
                    referrerpolicy: "no-referrer",
                    onerror: move |_| art_src.set(FALLBACK_ART_URL.to_string()),
                }
                div {
                    class: "absolute top-2 right-2 px-1.5 py-0.5 rounded-full text-[10px] font-bold {badge_class}",
                    title: "{badge_name}",
                    "{badge_letter}"
                }
                div {
                    class: "absolute inset-0 bg-black/40 opacity-0 group-hover:opacity-100 pointer-coarse:opacity-100 transition flex items-center justify-center",
                    div { class: "w-12 h-12 bg-primary rounded-full flex items-center justify-center shadow-lg",
                        if *is_playing.read() {
                            icons::PauseIcon { class: "w-5 h-5" }
                        } else {
                            icons::PlayIcon { class: "w-5 h-5" }
                        }
                    }
                }
                div {
                    class: "absolute bottom-2 left-1/2 -translate-x-1/2 flex items-center gap-1 opacity-100 sm:opacity-0 sm:group-hover:opacity-100 sm:focus-within:opacity-100 pointer-coarse:opacity-100 transition",
                    SaveToLibraryButton {
                        saved: *is_saved.read(),
                        on_toggle: toggle_library,
                        class: "p-1.5 bg-black/60 backdrop-blur-sm rounded-full text-white hover:bg-black/80 transition",
                    }
                    if can_add_to_playlist && *nostr_client::HAS_SIGNER.read() {
                        AddToPlaylistButton {
                            on_open: move |_| sheet_open.set(true),
                            class: "p-1.5 bg-black/60 backdrop-blur-sm rounded-full text-white hover:bg-black/80 transition text-sm leading-none",
                        }
                    }
                    button {
                        class: "p-1.5 bg-black/60 backdrop-blur-sm rounded-full text-white hover:bg-black/80 transition",
                        title: "Zap this track",
                        onclick: move |e: Event<MouseData>| {
                            e.stop_propagation();
                            music_player::show_zap_dialog_for_track(Some(track_for_zap.clone()));
                        },
                        icons::ZapIcon { class: "w-5 h-5" }
                    }
                    button {
                        class: "p-1.5 bg-black/60 backdrop-blur-sm rounded-full text-white hover:bg-black/80 transition",
                        title: "Vote for this track",
                        onclick: move |e: Event<MouseData>| {
                            e.stop_propagation();
                            let track = track.clone();
                            spawn(async move {
                                if let Err(e) = music_player::vote_for_music(&track).await {
                                    log::error!("Vote failed: {}", e);
                                }
                            });
                        },
                        icons::HeartIcon { class: "w-5 h-5" }
                    }
                }
            }
            div { class: "mt-2",
                div {
                    class: "font-medium text-sm truncate group-hover:text-primary transition",
                    "{track.title}"
                }
                div { class: "text-xs text-muted-foreground truncate",
                    if let Some(route) = artist_route.clone() {
                        Link {
                            to: route,
                            class: "hover:text-foreground hover:underline",
                            "{artist_name}"
                        }
                    } else {
                        span { "{artist_name}" }
                    }
                }
            }
            if *sheet_open.read() {
                div {
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    AddToPlaylistSheet {
                        open: sheet_open,
                        track: track.clone(),
                    }
                }
            }
        }
    }
}

/// Offline download action rendered inside the track row overflow menu,
/// mirroring `DownloadButton`'s cross-platform state machine.
#[component]
fn TrackDownloadMenuItem(track: MusicTrack, mut menu_open: Signal<bool>) -> Element {
    if track.is_live_stream || track.media_url.is_empty() {
        return rsx! {};
    }
    #[cfg(feature = "web")]
    {
        if !crate::stores::downloads::store::DOWNLOADS
            .read()
            .web_opfs_supported
        {
            return rsx! {};
        }
    }
    #[cfg(all(not(feature = "native"), not(feature = "web")))]
    {
        let _ = (track, menu_open);
        return rsx! {};
    }
    #[cfg(any(feature = "native", feature = "web"))]
    {
        use crate::stores::downloads::model::DownloadStatus;
        use crate::stores::downloads::store as downloads_store;

        let item = downloads_store::find_item_for_track(&track);
        match item.as_ref().map(|i| i.status) {
            None => rsx! {
                button {
                    r#type: "button",
                    role: "menuitem",
                    class: "{MENU_ITEM_CLASS} cursor-pointer",
                    onclick: {
                        let track = track.clone();
                        move |e: MouseEvent| {
                            e.stop_propagation();
                            downloads_store::enqueue_manual(&track);
                            menu_open.set(false);
                        }
                    },
                    icons::DownloadIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "Download for offline" }
                }
            },
            Some(DownloadStatus::Queued) => {
                let id = item
                    .as_ref()
                    .map(|i| i.id.clone())
                    .unwrap_or_else(|| track.id.clone());
                rsx! {
                    button {
                        r#type: "button",
                        role: "menuitem",
                        class: "{MENU_ITEM_CLASS} cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            downloads_store::delete_download(&id);
                            menu_open.set(false);
                        },
                        icons::DownloadIcon { class: "w-4 h-4 shrink-0 animate-pulse".to_string() }
                        span { "Cancel queued download" }
                    }
                }
            }
            Some(DownloadStatus::Downloading) => {
                let id = item
                    .as_ref()
                    .map(|i| i.id.clone())
                    .unwrap_or_else(|| track.id.clone());
                let progress = item
                    .as_ref()
                    .and_then(|i| i.progress())
                    .map(|p| format!("{}%", (p * 100.0) as u32))
                    .unwrap_or_else(|| "...".to_string());
                let action_label = if cfg!(feature = "native") {
                    format!("Pause download ({progress})")
                } else {
                    format!("Cancel download ({progress})")
                };
                rsx! {
                    button {
                        r#type: "button",
                        role: "menuitem",
                        class: "{MENU_ITEM_CLASS} cursor-pointer tabular-nums",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            downloads_store::pause_download(&id);
                            menu_open.set(false);
                        },
                        icons::DownloadIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "{action_label}" }
                    }
                }
            }
            Some(DownloadStatus::Paused) => {
                let id = item
                    .as_ref()
                    .map(|i| i.id.clone())
                    .unwrap_or_else(|| track.id.clone());
                rsx! {
                    button {
                        r#type: "button",
                        role: "menuitem",
                        class: "{MENU_ITEM_CLASS} cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            downloads_store::resume_download(&id);
                            menu_open.set(false);
                        },
                        icons::DownloadIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "Resume download" }
                    }
                }
            }
            Some(DownloadStatus::Completed) => {
                let id = item
                    .as_ref()
                    .map(|i| i.id.clone())
                    .unwrap_or_else(|| track.id.clone());
                rsx! {
                    button {
                        r#type: "button",
                        role: "menuitem",
                        class: "{MENU_ITEM_CLASS} text-primary cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            downloads_store::delete_download(&id);
                            menu_open.set(false);
                        },
                        icons::CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "Remove offline download" }
                    }
                }
            }
            Some(DownloadStatus::Failed) => {
                let id = item
                    .as_ref()
                    .map(|i| i.id.clone())
                    .unwrap_or_else(|| track.id.clone());
                rsx! {
                    button {
                        r#type: "button",
                        role: "menuitem",
                        class: "{MENU_ITEM_CLASS} text-destructive cursor-pointer",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            downloads_store::retry_download(&id);
                            menu_open.set(false);
                        },
                        icons::RotateCwIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "Retry download" }
                    }
                }
            }
        }
    }
}

/// Save the track to the library, or take it out.
#[derive(Props, Clone, PartialEq)]
struct SaveToLibraryButtonProps {
    saved: bool,
    on_toggle: Callback<MouseEvent>,
    class: &'static str,
}

#[component]
fn SaveToLibraryButton(props: SaveToLibraryButtonProps) -> Element {
    rsx! {
        button {
            r#type: "button",
            class: "{props.class}",
            title: if props.saved { "Remove from Library" } else { "Save to Library" },
            onclick: move |e: MouseEvent| props.on_toggle.call(e),
            icons::BookmarkIcon {
                class: "w-4 h-4".to_string(),
                filled: props.saved,
            }
        }
    }
}

/// Add the track to a playlist.
#[derive(Props, Clone, PartialEq)]
struct AddToPlaylistButtonProps {
    on_open: Callback<()>,
    class: &'static str,
}

#[component]
fn AddToPlaylistButton(props: AddToPlaylistButtonProps) -> Element {
    rsx! {
        button {
            r#type: "button",
            class: "{props.class} inline-flex items-center justify-center",
            title: "Add to Playlist",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                props.on_open.call(());
            },
            icons::MusicIcon { class: "w-4 h-4" }
        }
    }
}

/// Skeleton loader for the track row.
#[component]
pub fn TrackCardSkeleton() -> Element {
    rsx! {
        div { class: "flex items-center gap-2.5 sm:gap-3 p-2.5 sm:p-3 rounded-lg animate-pulse",
            div { class: "w-12 h-12 sm:w-14 sm:h-14 bg-muted rounded shrink-0" }
            div { class: "flex-1 min-w-0 space-y-2",
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-3 bg-muted rounded w-1/2" }
            }
            div { class: "flex flex-col items-end sm:flex-row sm:items-center gap-1 sm:gap-3 shrink-0",
                div { class: "w-14 h-3.5 bg-muted rounded" }
                div { class: "w-10 h-3 bg-muted rounded" }
            }
            div { class: "w-8 h-8 bg-muted rounded-full shrink-0" }
        }
    }
}

/// Skeleton loader for the track cover card.
#[component]
pub fn ExploreTrackCardSkeleton() -> Element {
    rsx! {
        div { class: "animate-pulse",
            div { class: "aspect-square rounded-lg bg-muted" }
            div { class: "mt-2 space-y-1",
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-3 bg-muted rounded w-1/2" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::audio::nostr_music::PodcastAddr;

    fn every_source() -> Vec<TrackSource> {
        let s = || String::new();
        vec![
            TrackSource::Wavlake {
                artist_id: s(),
                album_id: s(),
            },
            TrackSource::Nostr {
                coordinate: s(),
                pubkey: s(),
                d_tag: s(),
            },
            TrackSource::NostrPodcast {
                pubkey: s(),
                podcast_title: s(),
                addr: PodcastAddr::Legacy {
                    coordinate: s(),
                    d_tag: s(),
                },
            },
            TrackSource::RssPodcast {
                feed_url: s(),
                podcast_id: None,
                episode_guid: s(),
                podcast_title: s(),
            },
            TrackSource::RssMusic {
                feed_id: 0,
                feed_url: s(),
                episode_id: 0,
                album_title: s(),
                artist: None,
            },
            TrackSource::Radio {
                coordinate: s(),
                pubkey: s(),
                d_tag: s(),
                station_name: s(),
            },
            TrackSource::Bible {
                translation: s(),
                book: s(),
                chapter: 0,
                reader: s(),
            },
            TrackSource::Quran {
                reciter: s(),
                surah: 0,
                ayah: None,
            },
        ]
    }

    /// Every source has a badge, and no two share a letter: the letter
    /// is what tells the tracks apart at a glance.
    #[test]
    fn every_source_has_its_own_badge_letter() {
        let letters: Vec<&str> = every_source()
            .iter()
            .map(|source| {
                let (letter, name, class) = source_badge(source);
                assert!(!name.is_empty() && !class.is_empty(), "{source:?}");
                letter
            })
            .collect();
        let mut distinct = letters.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), letters.len(), "{letters:?}");
    }
}
