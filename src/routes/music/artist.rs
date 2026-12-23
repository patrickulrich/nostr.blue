use crate::components::icons::*;
use crate::components::TrackCard;
use crate::routes::Route;
use crate::services::wavlake::{get_artist, WavlakeArtist};
use crate::stores::music_player::MusicTrack;
use crate::stores::{nostr_client, nostr_music, profiles};
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use std::sync::Arc;

/// Check if the ID is a 64-char hex string (nostr pubkey)
fn is_nostr_pubkey(id: &str) -> bool {
    id.len() == 64 && id.chars().all(|c| c.is_ascii_hexdigit())
}

#[component]
pub fn MusicArtist(artist_id: String) -> Element {
    let is_nostr_artist = is_nostr_pubkey(&artist_id);
    if is_nostr_artist {
        rsx! {
            NostrArtistSection { pubkey: artist_id }
        }
    } else {
        rsx! {
            WavlakeArtistSection { artist_id }
        }
    }
}

/// Section for displaying Wavlake artists (semantic light/dark tokens + ambient hero)
#[component]
fn WavlakeArtistSection(artist_id: String) -> Element {
    let mut artist_state = use_signal(|| None::<WavlakeArtist>);
    let mut loading = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let mut artist_id_signal = use_signal(|| artist_id.clone());
    if *artist_id_signal.read() != artist_id {
        artist_id_signal.set(artist_id.clone());
    }
    let artist_guard = crate::hooks::use_stale_guard();
    use_effect(move || {
        let id = artist_id_signal.read().clone();
        let token = artist_guard.bump();
        loading.set(true);
        error_msg.set(None);
        artist_state.set(None);
        spawn(async move {
            match get_artist(&id).await {
                Ok(artist_data) => {
                    if !artist_guard.is_stale(token) {
                        artist_state.set(Some(artist_data));
                        loading.set(false);
                    }
                }
                Err(e) => {
                    if !artist_guard.is_stale(token) {
                        error_msg.set(Some(format!("Failed to load artist: {}", e)));
                        loading.set(false);
                    }
                }
            }
        });
    });
    rsx! {
        div { class: "max-w-6xl mx-auto px-4 py-6 pb-mobile-shell sm:pb-safe-player space-y-6",
            Link {
                to: Route::MusicHome {},
                class: "inline-flex items-center gap-2 text-sm text-muted-foreground hover:text-foreground transition-colors",
                ArrowLeftIcon { class: "w-4 h-4" }
                "Back to Music"
            }
            if loading() {
                div { class: "bg-card rounded-2xl border border-border p-6",
                    div { class: "flex flex-col sm:flex-row items-start sm:items-center gap-6",
                        div { class: "w-32 h-32 bg-muted rounded-2xl animate-pulse shrink-0" }
                        div { class: "flex-1 space-y-3 w-full",
                            div { class: "h-8 bg-muted rounded w-64 animate-pulse" }
                            div { class: "h-4 bg-muted rounded w-48 animate-pulse" }
                            div { class: "h-14 bg-muted rounded w-full animate-pulse" }
                        }
                    }
                }
            }
            if let Some(err) = error_msg() {
                div { class: "bg-card rounded-2xl border border-border p-10 text-center space-y-3",
                    UserIcon { class: "w-12 h-12 text-muted-foreground mx-auto" }
                    h2 { class: "text-2xl font-bold nb-font-editorial", "Artist Not Found" }
                    p { class: "text-sm text-muted-foreground", "{err}" }
                }
            }
            if let Some(artist) = artist_state() {
                {
                    let safe_bg = artist
                        .artist_art_url
                        .as_deref()
                        .and_then(nostrblue_protocol::css_safe_url);
                    rsx! {
                        div { class: "space-y-6",
                            div { class: "nb-audio-ambient-halo rounded-2xl border border-border bg-card shadow-xs",
                                if let Some(bg_url) = safe_bg {
                                    div {
                                        class: "nb-audio-ambient-halo-bg",
                                        style: "background-image: url('{bg_url}');",
                                    }
                                }
                                div { class: "relative z-10 p-6 flex flex-col sm:flex-row items-start gap-6",
                                    div { class: "relative w-32 h-32 bg-muted rounded-2xl flex items-center justify-center overflow-hidden shrink-0 border border-border/60 shadow-md",
                                        if let Some(art_url) = &artist.artist_art_url
                                            && !art_url.is_empty()
                                        {
                                            img {
                                                src: "{art_url}",
                                                alt: "{artist.name}",
                                                class: "w-full h-full object-cover",
                                                referrerpolicy: "no-referrer",
                                            }
                                        } else {
                                            UserIcon { class: "w-16 h-16 text-muted-foreground" }
                                        }
                                        span {
                                            class: "absolute top-2 right-2 px-1.5 py-0.5 rounded-full text-[10px] font-bold bg-orange-500/90 text-white shadow-xs",
                                            title: "Wavlake Artist",
                                            "W"
                                        }
                                    }
                                    div { class: "flex-1 min-w-0 space-y-3",
                                        h1 { class: "text-2xl sm:text-3xl font-bold nb-font-editorial text-foreground",
                                            "{artist.name}"
                                        }
                                        div { class: "flex items-center gap-3 flex-wrap",
                                            span { class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-muted text-xs font-medium text-muted-foreground",
                                                MusicIcon { class: "w-3.5 h-3.5" }
                                                "{artist.albums.len()} "
                                                if artist.albums.len() == 1 { "Album" } else { "Albums" }
                                            }
                                        }
                                        if let Some(bio) = &artist.bio
                                            && !bio.is_empty()
                                        {
                                            p { class: "text-sm text-muted-foreground leading-relaxed max-w-3xl",
                                                "{bio}"
                                            }
                                        }
                                    }
                                }
                            }

                            div { class: "bg-card rounded-2xl border border-border p-4 sm:p-6",
                                div { class: "flex items-center gap-2 mb-5",
                                    DiscIcon { class: "w-5 h-5 text-blue-500" }
                                    h2 { class: "text-xl font-bold nb-font-editorial text-foreground",
                                        "Albums ({artist.albums.len()})"
                                    }
                                }
                                if artist.albums.is_empty() {
                                    div { class: "text-center py-12 space-y-2",
                                        DiscIcon { class: "w-14 h-14 text-muted-foreground mx-auto" }
                                        h3 { class: "text-lg font-semibold text-foreground", "No Albums Found" }
                                        p { class: "text-sm text-muted-foreground",
                                            "This artist hasn't released any albums on Wavlake yet."
                                        }
                                    }
                                } else {
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-5",
                                        for album in artist.albums.iter() {
                                            div {
                                                key: "{album.id}",
                                                class: "group bg-background/60 rounded-xl border border-border hover:border-blue-500/50 transition-all duration-200 overflow-hidden shadow-xs",
                                                div { class: "aspect-square relative overflow-hidden bg-muted",
                                                    if !album.album_art_url.is_empty() {
                                                        img {
                                                            src: "{album.album_art_url}",
                                                            alt: "{album.title}",
                                                            class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                                                            loading: "lazy",
                                                            referrerpolicy: "no-referrer",
                                                        }
                                                    } else {
                                                        div { class: "w-full h-full flex items-center justify-center",
                                                            DiscIcon { class: "w-16 h-16 text-muted-foreground" }
                                                        }
                                                    }
                                                    div { class: "absolute inset-0 bg-black/35 opacity-100 sm:opacity-0 sm:group-hover:opacity-100 transition-opacity flex items-center justify-center",
                                                        Link {
                                                            to: Route::MusicAlbum {
                                                                album_id: album.id.clone(),
                                                            },
                                                            class: "bg-gradient-to-r from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white rounded-full p-3.5 shadow-lg transition",
                                                            PlayIcon { class: "w-5 h-5" }
                                                        }
                                                    }
                                                }
                                                div { class: "p-4 space-y-3",
                                                    div {
                                                        h4 {
                                                            class: "font-semibold text-base text-foreground truncate",
                                                            title: "{album.title}",
                                                            "{album.title}"
                                                        }
                                                        p { class: "text-xs text-muted-foreground flex items-center gap-1 mt-0.5",
                                                            CalendarIcon { class: "w-3 h-3" }
                                                            {
                                                                album
                                                                    .release_date
                                                                    .split('T')
                                                                    .next()
                                                                    .unwrap_or("Unknown")
                                                                    .split('-')
                                                                    .next()
                                                                    .unwrap_or("Unknown")
                                                            }
                                                        }
                                                    }
                                                    Link {
                                                        to: Route::MusicAlbum {
                                                            album_id: album.id.clone(),
                                                        },
                                                        class: "w-full px-4 py-2 rounded-lg border border-border hover:border-blue-500/60 hover:bg-accent text-xs font-medium text-foreground transition-colors inline-flex items-center justify-center gap-2",
                                                        PlayIcon { class: "w-3.5 h-3.5" }
                                                        "View Album"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Section for displaying Nostr music artists (semantic light/dark tokens + ambient hero)
#[component]
fn NostrArtistSection(pubkey: String) -> Element {
    let mut profile = use_signal(|| None::<profiles::Profile>);
    let mut tracks = use_signal(Vec::<nostr_music::NostrTrack>::new);
    let mut loading = use_signal(|| true);
    let mut error_msg = use_signal(|| None::<String>);
    use_effect(use_reactive!(|pubkey| {
        let pk = pubkey.clone();
        let client_ready = nostr_client::NOSTR_CLIENT.read().is_some();
        if !client_ready {
            loading.set(true);
            return;
        }
        loading.set(true);
        error_msg.set(None);
        spawn(async move {
            let (profile_result, tracks_result) = futures::join!(
                profiles::fetch_profile(pk.clone()),
                nostr_music::fetch_artist_tracks(&pk, 100)
            );
            match profile_result {
                Ok(p) => profile.set(Some(p)),
                Err(e) => log::warn!("Failed to fetch artist profile: {}", e),
            }
            match tracks_result {
                Ok(t) => {
                    tracks.set(t);
                    loading.set(false);
                }
                Err(e) => {
                    error_msg.set(Some(format!("Failed to load artist tracks: {}", e)));
                    loading.set(false);
                }
            }
        });
    }));
    let artist_name = profile
        .read()
        .as_ref()
        .map(|p| p.get_display_name())
        .unwrap_or_else(|| truncate_pubkey(&pubkey));
    let artist_image = profile
        .read()
        .as_ref()
        .and_then(|p| p.picture.clone())
        .unwrap_or_else(|| nostrblue_protocol::identicon::identicon_data_url(&pubkey));
    let artist_bio = profile.read().as_ref().and_then(|p| p.about.clone());
    let music_tracks: Arc<Vec<MusicTrack>> =
        Arc::new(tracks.read().iter().map(|t| t.clone().into()).collect());
    let safe_bg = nostrblue_protocol::css_safe_url(&artist_image);
    rsx! {
        div { class: "max-w-6xl mx-auto px-4 py-6 pb-mobile-shell sm:pb-safe-player space-y-6",
            Link {
                to: Route::MusicHome {},
                class: "inline-flex items-center gap-2 text-sm text-muted-foreground hover:text-foreground transition-colors",
                ArrowLeftIcon { class: "w-4 h-4" }
                "Back to Music"
            }
            if *loading.read() {
                div { class: "bg-card rounded-2xl border border-border p-6",
                    div { class: "flex flex-col sm:flex-row items-start sm:items-center gap-6",
                        div { class: "w-32 h-32 bg-muted rounded-full animate-pulse shrink-0" }
                        div { class: "flex-1 space-y-3 w-full",
                            div { class: "h-8 bg-muted rounded w-64 animate-pulse" }
                            div { class: "h-4 bg-muted rounded w-48 animate-pulse" }
                            div { class: "h-14 bg-muted rounded w-full animate-pulse" }
                        }
                    }
                }
            }
            if let Some(err) = error_msg() {
                div { class: "bg-card rounded-2xl border border-border p-10 text-center space-y-3",
                    UserIcon { class: "w-12 h-12 text-muted-foreground mx-auto" }
                    h2 { class: "text-2xl font-bold nb-font-editorial", "Artist Not Found" }
                    p { class: "text-sm text-muted-foreground", "{err}" }
                }
            }
            if !*loading.read() && error_msg().is_none() {
                div { class: "space-y-6",
                    div { class: "nb-audio-ambient-halo rounded-2xl border border-border bg-card shadow-xs",
                        if let Some(bg_url) = safe_bg {
                            div {
                                class: "nb-audio-ambient-halo-bg",
                                style: "background-image: url('{bg_url}');",
                            }
                        }
                        div { class: "relative z-10 p-6 flex flex-col sm:flex-row items-start gap-6",
                            div { class: "relative shrink-0",
                                img {
                                    src: "{artist_image}",
                                    alt: "{artist_name}",
                                    class: "w-32 h-32 rounded-full object-cover border border-border/60 shadow-md",
                                    referrerpolicy: "no-referrer",
                                }
                                span {
                                    class: "absolute top-1 right-1 px-1.5 py-0.5 rounded-full text-[10px] font-bold bg-purple-500/90 text-white shadow-xs",
                                    title: "Nostr Artist",
                                    "N"
                                }
                            }
                            div { class: "flex-1 min-w-0 space-y-3",
                                h1 { class: "text-2xl sm:text-3xl font-bold nb-font-editorial text-foreground",
                                    "{artist_name}"
                                }
                                div { class: "flex items-center gap-2.5 flex-wrap",
                                    span { class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-muted text-xs font-medium text-muted-foreground",
                                        MusicIcon { class: "w-3.5 h-3.5" }
                                        "{tracks.read().len()} "
                                        if tracks.read().len() == 1 { "Track" } else { "Tracks" }
                                    }
                                    Link {
                                        to: Route::AddressViewer {
                                            address: crate::utils::nips::nip19_urls::profile_route_id(&pubkey),
                                        },
                                        class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-blue-500/12 text-xs font-medium text-blue-600 dark:text-blue-400 hover:bg-blue-500/20 transition",
                                        UserIcon { class: "w-3.5 h-3.5" }
                                        "View Social Profile"
                                    }
                                }
                                if let Some(ref bio) = artist_bio
                                    && !bio.is_empty()
                                {
                                    p { class: "text-sm text-muted-foreground leading-relaxed max-w-3xl",
                                        "{bio}"
                                    }
                                }
                            }
                        }
                    }

                    div { class: "bg-card rounded-2xl border border-border p-4 sm:p-6",
                        div { class: "flex items-center gap-2 mb-4",
                            MusicIcon { class: "w-5 h-5 text-blue-500" }
                            h2 { class: "text-xl font-bold nb-font-editorial text-foreground",
                                "Tracks ({tracks.read().len()})"
                            }
                        }
                        if tracks.read().is_empty() {
                            div { class: "text-center py-12 space-y-2",
                                MusicIcon { class: "w-14 h-14 text-muted-foreground mx-auto" }
                                h3 { class: "text-lg font-semibold text-foreground", "No Tracks Found" }
                                p { class: "text-sm text-muted-foreground",
                                    "This artist hasn't published any music tracks on Nostr yet."
                                }
                            }
                        } else {
                            div { class: "divide-y divide-border/50",
                                for track in music_tracks.iter() {
                                    TrackCard {
                                        key: "{track.id}",
                                        track: track.clone(),
                                        show_album: false,
                                        show_sats: true,
                                        show_source_badge: false,
                                        playlist: Some(music_tracks.clone()),
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
