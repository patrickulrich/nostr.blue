use crate::components::icons::*;
use crate::components::{TrackCard, TrackCardSkeleton};
use crate::components::{podcast_index_auth_required, PodcastIndexInitializingState};
use crate::services::podcast_index::{self, Episode, PodcastFeed};
use crate::stores::music_player::{self, MusicTrack};
use crate::stores::nostr_client;
use dioxus::prelude::*;
use std::sync::Arc;
use crate::components::{ShareKind, ShareModal, ShareTarget};

enum RssAlbumState {
    Initializing,
    Loaded(Box<PodcastFeed>, Vec<Episode>),
    AuthRequired,
    Error(String),
}

#[component]
pub fn MusicRssAlbum(feed_id: u64) -> Element {
    let mut show_share_modal = use_signal(|| false);
    let mut feed_id_sig = use_signal(|| feed_id);
    if *feed_id_sig.read() != feed_id {
        feed_id_sig.set(feed_id);
    }

    let album_data = use_resource(move || {
        let current_feed_id = *feed_id_sig.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = nostr_client::has_signer();
        async move {
            if !client_initialized {
                return RssAlbumState::Initializing;
            }
            if !has_signer {
                return RssAlbumState::AuthRequired;
            }
            let feed = match podcast_index::get_podcast_by_id(current_feed_id).await {
                Ok(feed) => feed,
                Err(e) => {
                    return RssAlbumState::Error(format!("Failed to load album: {}", e));
                }
            };
            let episodes =
                match podcast_index::get_episodes_by_feed_id(current_feed_id, Some(100), None).await
                {
                    Ok(episodes) => episodes,
                    Err(e) => {
                        log::warn!("Failed to load tracks: {}", e);
                        Vec::new()
                    }
                };
            RssAlbumState::Loaded(Box::new(feed), episodes)
        }
    });

    rsx! {
        div { class: "container mx-auto px-4 py-8 max-w-5xl",
            Link {
                to: crate::route_paths::music_home(),
                class: "inline-flex items-center gap-2 text-muted-foreground hover:text-foreground mb-6 transition-colors",
                ArrowLeftIcon { class: "w-4 h-4".to_string() }
                "Back to Music"
            }
            match &*album_data.read() {
                Some(RssAlbumState::Initializing) => rsx! {
                    PodcastIndexInitializingState { item_label: "album" }
                },
                Some(RssAlbumState::AuthRequired) => rsx! {
                    {podcast_index_auth_required("album", crate::route_paths::music_home().into(), "Back to Music")}
                },
                Some(RssAlbumState::Error(e)) => rsx! {
                    div { class: "bg-muted/30 rounded-lg border border-border p-8 text-center",
                        MusicIcon { class: "w-12 h-12 text-muted-foreground mx-auto mb-4" }
                        h2 { class: "text-2xl font-bold mb-2", "Album Not Found" }
                        p { class: "text-muted-foreground", "{e}" }
                    }
                },
                Some(RssAlbumState::Loaded(feed, episodes)) => {
                    let tracks: Arc<Vec<MusicTrack>> = Arc::new(
                        episodes
                            .iter()
                            .map(|ep| MusicTrack::from_rss_music_track(ep, feed, None))
                            .collect(),
                    );
                    let album_art = feed.get_image().map(String::from);
                    let safe_bg = album_art
                        .as_deref()
                        .and_then(nostrblue_protocol::css_safe_url);
                    let artist = feed.author.clone().unwrap_or_else(|| feed.title.clone());
                    let feed = feed.clone();
                    let feed_id = feed_id;
                    rsx! {
                        div { class: "space-y-6 pb-mobile-shell sm:pb-safe-player",
                            div { class: "nb-audio-ambient-halo bg-card rounded-2xl border border-border shadow-xs",
                                if let Some(bg_url) = safe_bg {
                                    div {
                                        class: "nb-audio-ambient-halo-bg",
                                        style: "background-image: url('{bg_url}');",
                                    }
                                }
                                div { class: "relative z-10 p-6 flex flex-col sm:flex-row items-start gap-6",
                                    div { class: "w-48 h-48 bg-muted rounded-lg flex items-center justify-center overflow-hidden shrink-0",
                                        if let Some(ref art_url) = album_art {
                                            img {
                                                src: "{art_url}",
                                                alt: "{feed.title}",
                                                class: "w-full h-full object-cover",
                                                referrerpolicy: "no-referrer",
                                            }
                                        } else {
                                            MusicIcon { class: "w-24 h-24 text-muted-foreground" }
                                        }
                                    }
                                    div { class: "flex-1 space-y-4",
                                        div {
                                            div { class: "flex items-center gap-2 mb-2",
                                                span { class: "inline-block px-2 py-1 rounded text-xs font-medium bg-orange-500/20 text-orange-400",
                                                    "RSS Music"
                                                }
                                                if feed.value.is_some() {
                                                    span { class: "inline-block px-2 py-1 rounded text-xs font-medium bg-green-500/20 text-green-400",
                                                        "V4V"
                                                    }
                                                }
                                            }
                                            h1 { class: "text-3xl font-bold", "{feed.title}" }
                                            Link {
                                                to: crate::route_paths::music_rss_artist(&(artist.clone())),
                                                class: "text-xl text-muted-foreground mt-2 hover:text-foreground hover:underline transition",
                                                "by {artist}"
                                            }
                                        }
                                        div { class: "flex items-center gap-4 text-sm text-muted-foreground",
                                            span { class: "flex items-center gap-1",
                                                MusicIcon { class: "w-3 h-3" }
                                                "{tracks.len()} "
                                                if tracks.len() == 1 {
                                                    "track"
                                                } else {
                                                    "tracks"
                                                }
                                            }
                                            if let Some(lang) = &feed.language {
                                                span { class: "flex items-center gap-1", "{lang}" }
                                            }
                                        }
                                        if let Some(ref desc) = feed.description {
                                            div {
                                                class: "text-sm text-muted-foreground line-clamp-3 nb-article-prose",
                                                dangerous_inner_html: nostrblue_protocol::parsing::markdown::sanitize_html(desc),
                                            }
                                        }
                                        div { class: "flex flex-wrap items-center gap-3 pt-2",
                                            {
                                                let tracks = tracks.clone();
                                                rsx! {
                                                    button {
                                                        r#type: "button",
                                                        class: "px-4 py-2 bg-primary hover:bg-primary/90 rounded text-primary-foreground transition-colors inline-flex items-center gap-2 disabled:opacity-50 disabled:cursor-not-allowed",
                                                        disabled: tracks.is_empty(),
                                                        onclick: move |_| {
                                                            if let Some(first_track) = tracks.first().cloned() {
                                                                music_player::play_track(
                                                                    first_track,
                                                                    Some((*tracks).clone()),
                                                                    Some(0),
                                                                );
                                                            }
                                                        },
                                                        PlayIcon { class: "w-4 h-4" }
                                                        "Play Album"
                                                    }
                                                }
                                            }
                                            if !tracks.is_empty() {
                                                {
                                                    let dl_tracks = tracks.clone();
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            class: "px-4 py-2 rounded border border-border hover:border-primary text-sm transition-colors inline-flex items-center gap-1.5",
                                                            onclick: move |_| {
                                                                crate::stores::downloads::store::enqueue_many_manual(&dl_tracks);
                                                            },
                                                            DownloadIcon { class: "w-4 h-4" }
                                                            "Download Album"
                                                        }
                                                    }
                                                }
                                            }
                                            if let Some(first_track) = tracks.first() {
                                                {
                                                    let zap_track = first_track.clone();
                                                    rsx! {
                                                        button {
                                                            class: "px-4 py-2 rounded border border-border hover:border-primary text-sm transition-colors inline-flex items-center gap-1",
                                                            onclick: move |_| music_player::show_zap_dialog_for_track(Some(zap_track.clone())),
                                                            ZapIcon { class: "w-3 h-3" }
                                                            "Zap Artist"
                                                        }
                                                    }
                                                }
                                            }
                                            if let Some(ref feed_guid) = feed.podcast_guid {
                                                {
                                                    let guid = feed_guid.clone();
                                                    let is_followed = crate::stores::audio::podcast_favorites::is_favorite_feed(
                                                        nostrblue_protocol::audio::pc20_favorites::Pc20Medium::Music,
                                                        &guid,
                                                    );
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            class: if is_followed {
                                                                "px-4 py-2 rounded border border-primary bg-primary/10 text-primary text-sm transition-colors inline-flex items-center gap-1.5"
                                                            } else {
                                                                "px-4 py-2 rounded border border-border hover:border-primary text-sm transition-colors inline-flex items-center gap-1.5"
                                                            },
                                                            onclick: move |_| {
                                                                let g = guid.clone();
                                                                spawn(async move {
                                                                    let _ = crate::stores::audio::podcast_favorites::toggle_feed(
                                                                        nostrblue_protocol::audio::pc20_favorites::Pc20Medium::Music,
                                                                        &g,
                                                                    )
                                                                    .await;
                                                                });
                                                            },
                                                            if is_followed { "Following Album" } else { "Follow Album" }
                                                        }
                                                    }
                                                }
                                            }
                                            button {
                                                class: "px-4 py-2 rounded border border-border hover:border-primary text-sm transition-colors inline-flex items-center gap-1",
                                                onclick: move |_| show_share_modal.set(true),
                                                ShareIcon { class: "w-3 h-3" }
                                                "Share"
                                            }
                                        }
                                    }
                                }
                            }
                            if *show_share_modal.read() {
                                ShareModal {
                                    target: ShareTarget::content(
                                        feed.title.clone(),
                                        format!("https://nostr.blue/music/rss/album/{}", feed_id),
                                        ShareKind::MusicAlbum,
                                        feed.get_image().map(String::from),
                                        None,
                                    ),
                                    on_close: move |_| show_share_modal.set(false),
                                }
                            }
                            div { class: "space-y-1",
                                div { class: "flex items-center gap-2 mb-4 px-3",
                                    MusicIcon { class: "w-5 h-5 text-primary" }
                                    h2 { class: "text-xl font-bold", "Tracks" }
                                }
                                if tracks.is_empty() {
                                    div { class: "text-center py-8",
                                        MusicIcon { class: "w-12 h-12 text-muted-foreground mx-auto mb-4" }
                                        p { class: "text-muted-foreground", "No tracks found in this album." }
                                    }
                                } else {
                                    div { class: "divide-y divide-border/50",
                                        for track in tracks.iter() {
                                            TrackCard {
                                                key: "{track.id}",
                                                track: track.clone(),
                                                show_album: false,
                                                show_sats: true,
                                                playlist: Some(tracks.clone()),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                None => rsx! {
                    div { class: "bg-muted/30 rounded-lg border border-border p-6",
                        div { class: "flex items-center gap-6",
                            div { class: "w-48 h-48 bg-muted rounded-lg animate-pulse" }
                            div { class: "flex-1 space-y-4",
                                div { class: "h-8 bg-muted rounded w-64 animate-pulse" }
                                div { class: "h-4 bg-muted rounded w-48 animate-pulse" }
                                div { class: "h-4 bg-muted rounded w-32 animate-pulse" }
                            }
                        }
                    }
                    div { class: "mt-6 space-y-1",
                        for i in 0..8 {
                            TrackCardSkeleton { key: "{i}" }
                        }
                    }
                },
            }
        }
    }
}
