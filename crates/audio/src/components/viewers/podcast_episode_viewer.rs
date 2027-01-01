//! Podcast Episode Detail Route
//!
//! Displays a single podcast episode with:
//! - Episode artwork, title, show name
//! - Full player controls (uses unified audio player)
//! - Episode description/notes
//! - Chapters list with images and links
//! - Zap/reaction buttons (Nostr episodes)
//! - Share functionality
use nostrblue_protocol::CompactSortExt;
use crate::components::viewers::ViewerHeader;
use crate::components::{icons, DisplayEpisode, FeaturedSoundbite, InlineCredits, PodcastChapters, PodcastPersons, PodcastSoundbites, PodcastTranscript, V4VInfo};
use crate::components::{podcast_index_auth_required, PodcastIndexInitializingState};
use crate::map_query::MapQuery;
use crate::services::podcast_rss::{self, format_duration};
use crate::stores::{music_player, music_player::MusicPlayerStateStoreExt, nostr_client, nostr_music};
use crate::utils::podcast::{self, PodcastMetadata};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostr_sdk::prelude::{Filter, FromBech32, Kind, PublicKey};
use std::time::Duration;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::components::{ShareKind, ShareModal, ShareTarget};
use crate::stores::{profiles, publish_queue};
use nostr_sdk::prelude::{Event as NostrEvent, EventBuilder, EventId, SingleLetterTag, Tag};

enum RssEpisodeDetailState {
    Initializing,
    Loaded(Box<DisplayEpisode>),
    AuthRequired,
    Error(String),
}

#[derive(Props, Clone, PartialEq)]
pub struct PodcastNostrEpisodeDetailProps {
    /// Episode naddr or coordinate
    pub naddr: String,
    /// Optional `?t={secs}` deep-link playback offset.
    #[props(default)]
    pub t: Option<u64>,
}
/// Detail page for a Nostr podcast episode
#[component]
pub fn PodcastEpisodeViewer(props: PodcastNostrEpisodeDetailProps) -> Element {
    let mut episode_data = use_signal(|| None::<Result<(DisplayEpisode, PodcastMetadata), String>>);
    let mut loading = use_signal(|| true);
    let load_generation = use_stale_guard();
    use_effect(use_reactive(&props.naddr, move |naddr| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let generation = load_generation.bump();
        episode_data.set(None);
        loading.set(true);
        spawn(async move {
            let result = fetch_nostr_episode(&naddr).await;
            if load_generation.is_stale(generation) {
                return;
            }
            episode_data.set(Some(result));
            loading.set(false);
        });
    }));
    rsx! {
        div { class: "min-h-screen",
            EpisodeDetailHeader {}
            if !*nostr_client::CLIENT_INITIALIZED.read() || *loading.read() {
                EpisodeDetailSkeleton {}
            } else {
                match episode_data.read().as_ref() {
                    Some(Ok((episode, metadata))) => rsx! {
                        EpisodeDetailContent {
                            episode: episode.clone(),
                            podcast_metadata: Some(metadata.clone()),
                            start_at_secs: props.t,
                        }
                    },
                    Some(Err(e)) => rsx! {
                        div { class: "p-4 text-center",
                            div { class: "text-destructive mb-2", "Failed to load episode" }
                            div { class: "text-sm text-muted-foreground", "{e}" }
                        }
                    },
                    None => rsx! {
                        EpisodeDetailSkeleton {}
                    },
                }
            }
        }
    }
}
#[derive(Props, Clone, PartialEq)]
pub struct PodcastRssEpisodeDetailProps {
    /// Podcast GUID or feed URL
    pub podcast_id: String,
    /// Episode GUID
    pub episode_id: String,
    /// Optional `?t={secs}` deep-link playback offset.
    #[props(default)]
    pub t: Option<u64>,
}
/// Detail page for an RSS podcast episode
#[component]
pub fn PodcastRssEpisodeDetail(props: PodcastRssEpisodeDetailProps) -> Element {
    let mut params = use_reactive(
        (&props.podcast_id, &props.episode_id),
        |(podcast_id, episode_id)| (podcast_id, episode_id),
    );
    let episode_data = use_resource(move || {
        let (podcast_id, episode_id) = params();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        async move {
            if !client_initialized {
                return RssEpisodeDetailState::Initializing;
            }
            if podcast_id.parse::<u64>().is_ok() && !has_signer {
                return RssEpisodeDetailState::AuthRequired;
            }
            match fetch_rss_episode(&podcast_id, &episode_id).await {
                Ok(episode) => RssEpisodeDetailState::Loaded(Box::new(episode)),
                Err(error) => RssEpisodeDetailState::Error(error),
            }
        }
    });
    rsx! {
        div { class: "min-h-screen",
            EpisodeDetailHeader {}
            match &*episode_data.read() {
                Some(RssEpisodeDetailState::Initializing) => rsx! {
                    PodcastIndexInitializingState {
                        item_label: "episode",
                        }
                },
                Some(RssEpisodeDetailState::Loaded(episode)) => rsx! {
                    EpisodeDetailContent {
                        episode: (**episode).clone(),
                        podcast_metadata: None,
                        start_at_secs: props.t,
                    }
                },
                Some(RssEpisodeDetailState::AuthRequired) => rsx! {
                    {podcast_index_auth_required("episode", crate::route_paths::podcast_home().into(), "Back To Podcasts")}
                },
                Some(RssEpisodeDetailState::Error(e)) => rsx! {
                    div { class: "p-4 text-center",
                        div { class: "text-destructive mb-2", "Failed to load episode" }
                        div { class: "text-sm text-muted-foreground", "{e}" }
                    }
                },
                None => rsx! {
                    EpisodeDetailSkeleton {}
                },
            }
        }
    }
}
/// Episode detail header with back button
#[component]
fn EpisodeDetailHeader() -> Element {
    rsx! {
        ViewerHeader {
            back_to: Some(crate::route_paths::podcast_home().into()),
            title: "Episode".to_string(),
        }
    }
}
#[derive(Props, Clone, PartialEq)]
struct EpisodeDetailContentProps {
    episode: DisplayEpisode,
    #[props(default)]
    podcast_metadata: Option<PodcastMetadata>,
    #[props(default)]
    start_at_secs: Option<u64>,
}
/// Main episode detail content
#[component]
fn EpisodeDetailContent(props: EpisodeDetailContentProps) -> Element {
    let episode = props.episode.clone();
    let store = music_player::MUSIC_PLAYER.resolve();
    let mut show_chapters = use_signal(|| true);
    let mut show_share_modal = use_signal(|| false);
    let current_track = store.current_track().cloned();
    let is_current_track = current_track
        .as_ref()
        .map(|t| t.id == episode.id)
        .unwrap_or(false);
    let is_playing_state = store.is_playing().cloned();
    let is_playing = is_current_track && is_playing_state;
    let current_time = if is_current_track {
        store.current_time().cloned()
    } else {
        0.0
    };
    let image_url = episode
        .image
        .clone()
        .or(episode.podcast_image.clone())
        .unwrap_or_else(|| {
            nostrblue_protocol::identicon::shapes_data_url(&episode.id.to_string())
        });
    let duration_str = episode
        .duration
        .map(format_duration)
        .unwrap_or_else(|| "--:--".to_string());
    let track = episode.to_music_track();
    let mut applied_deep_link = use_signal(|| None::<(String, u64)>);
    {
        let deep_link_track = track.clone();
        let deep_link_id = episode.id.clone();
        let start_at = props.start_at_secs;
        use_effect(use_reactive((&deep_link_id, &start_at), move |(id, start_opt)| {
            if let Some(secs) = start_opt {
                let already_applied = *applied_deep_link.peek() == Some((id.clone(), secs));
                if !already_applied {
                    applied_deep_link.set(Some((id.clone(), secs)));
                    let already_current = music_player::MUSIC_PLAYER
                        .peek()
                        .current_track
                        .as_ref()
                        .is_some_and(|cur| cur.id == id);
                    if already_current {
                        music_player::seek_to(secs as f64);
                    } else {
                        music_player::play_track_at(
                            deep_link_track.clone(),
                            None,
                            None,
                            secs as f64,
                        );
                    }
                }
            }
        }));
    }
    let safe_bg = nostrblue_protocol::css_safe_url(&image_url);
    rsx! {
        div { class: "pb-mobile-shell sm:pb-safe-player",
            div { class: "nb-audio-ambient-halo border-b border-border/60 bg-card/50",
                if let Some(bg_url) = safe_bg {
                    div {
                        class: "nb-audio-ambient-halo-bg",
                        style: "background-image: url('{bg_url}');",
                    }
                }
                div { class: "relative z-10 max-w-5xl mx-auto p-6",
                    div { class: "flex flex-col md:flex-row gap-6 items-start",
                        div { class: "w-full md:w-64 shrink-0",
                            img {
                                src: "{image_url}",
                                alt: "{episode.title}",
                                class: "w-full aspect-square rounded-2xl object-cover shadow-lg border border-border/60",
                                referrerpolicy: "no-referrer",
                            }
                        }
                        div { class: "flex-1 min-w-0",
                            {
                                if let nostr_music::TrackSource::RssPodcast { podcast_id: Some(id), .. } = &episode.source {
                                    rsx! {
                                        Link {
                                            to: crate::route_paths::podcast_rss_feed_detail(&(id.to_string())),
                                            class: "text-sm text-muted-foreground mb-1 hover:text-primary transition block",
                                            "{episode.podcast_title}"
                                        }
                                    }
                                } else {
                                    rsx! {
                                        div { class: "text-sm text-muted-foreground mb-1", "{episode.podcast_title}" }
                                    }
                                }
                            }
                            h1 { class: "text-2xl md:text-3xl font-bold nb-font-editorial mb-2", "{episode.title}" }
                            div { class: "flex items-center gap-4 text-sm text-muted-foreground mb-4 flex-wrap",
                                if let Some(ref date) = episode.pub_date {
                                    span { "{date}" }
                                }
                                span { "{duration_str}" }
                                if let Some(season) = episode.season {
                                    span { "Season {season}" }
                                }
                                if let Some(ep_num) = episode.episode_number {
                                    span { "Episode {ep_num}" }
                                }
                                if let Some(ref loc) = episode.location {
                                    if !loc.trim().is_empty() {
                                        Link {
                                            to: crate::route_paths::maps_with_query(&(MapQuery::search(loc.clone())
                                                    .with_label(&episode.title))),
                                            class: "inline-flex items-center gap-1 text-primary hover:underline",
                                            icons::MapPinIcon { class: "w-3.5 h-3.5" }
                                            "{loc}"
                                        }
                                    }
                                }
                            }
                            if !episode.persons.is_empty() {
                                div { class: "mb-3",
                                    InlineCredits { persons: episode.persons.clone() }
                                }
                            }
                            div { class: "flex items-center gap-2 mb-4 flex-wrap",
                                if episode.chapters_url.is_some() {
                                    span { class: "px-2 py-1 text-xs bg-blue-500/20 text-blue-400 rounded-full font-medium flex items-center gap-1",
                                        {tr("audio.chapters")}
                                    }
                                }
                                if episode.has_transcript {
                                    span { class: "px-2 py-1 text-xs bg-green-500/20 text-green-400 rounded-full font-medium",
                                        {tr("audio.transcript")}
                                    }
                                }
                                if !episode.soundbites.is_empty() {
                                    span { class: "px-2 py-1 text-xs bg-pink-500/20 text-pink-400 rounded-full font-medium",
                                        "{episode.soundbites.len()} Clips"
                                    }
                                }
                                if episode.value.is_some() {
                                    span {
                                        class: "px-2 py-1 text-xs bg-amber-500/20 text-amber-400 rounded-full font-medium flex items-center gap-1",
                                        icons::ZapIcon { class: "w-5 h-5" }
                                        "V4V"
                                    }
                                }
                            }
                            div { class: "flex items-center gap-3",
                                button {
                                    class: "flex items-center gap-2 px-6 py-3 bg-primary text-primary-foreground rounded-full font-semibold hover:bg-primary/90 transition",
                                    onclick: {
                                        let track = track.clone();
                                        let start_at = props.start_at_secs;
                                        move |_| {
                                            if is_current_track {
                                                music_player::toggle_play();
                                            } else if let Some(secs) = start_at {
                                                music_player::play_track_at(
                                                    track.clone(),
                                                    None,
                                                    None,
                                                    secs as f64,
                                                );
                                            } else {
                                                music_player::play_track(track.clone(), None, None);
                                            }
                                        }
                                    },
                                    if is_playing {
                                        icons::PauseIcon { class: "w-5 h-5" }
                                        "Pause"
                                    } else {
                                        icons::PlayIcon { class: "w-5 h-5" }
                                        "Play"
                                    }
                                }
                                if episode.value.is_some() {
                                    {
                                        let boost_episode = episode.clone();
                                        rsx! {
                                            button {
                                                class: "px-5 py-3 bg-amber-500 text-white rounded-full font-medium hover:bg-amber-600 transition flex items-center gap-2",
                                                title: "Send sats",
                                                onclick: move |_| {
                                                    let track = boost_episode.to_music_track();
                                                    music_player::show_zap_dialog_for_track(Some(track));
                                                },
                                                icons::ZapIcon { class: "w-5 h-5" }
                                                "Boost"
                                            }
                                        }
                                    }
                                }
                                button {
                                    class: "p-3 hover:bg-muted rounded-full transition",
                                    title: "Share",
                                    onclick: move |_| show_share_modal.set(true),
                                    icons::ShareIcon { class: "w-5 h-5" }
                                }
                                if !episode.is_live {
                                    crate::components::downloads::DownloadButton {
                                        track: episode.to_music_track(),
                                        class: "p-3".to_string(),
                                    }
                                }
                            }
                        }
                    }
                }
            }
            {
                let share_url = match &episode.source {
                    nostr_music::TrackSource::NostrPodcast { pubkey, addr, .. } => {
                        match nostr_music::episode_share_bech32(pubkey, addr) {
                            Some(naddr) => {
                                format!("https://nostr.blue/podcast/nostr/episode/{}", naddr)
                            }
                            None => format!("https://nostr.blue/podcast/nostr/episode/{}", episode.id),
                        }
                    }
                    nostr_music::TrackSource::RssPodcast {
                        podcast_id,
                        episode_guid,
                        ..
                    } => {
                        if let Some(id) = podcast_id {
                            format!(
                                "https://nostr.blue/podcast/rss/episode/{}/{}",
                                urlencoding::encode(&id.to_string()),
                                urlencoding::encode(episode_guid),
                            )
                        } else {
                            format!(
                                "https://nostr.blue/podcast/rss/episode/{}/{}",
                                urlencoding::encode(episode.id.as_str()),
                                urlencoding::encode(episode_guid),
                            )
                        }
                    }
                    _ => episode.audio_url.clone(),
                };
                rsx! {
                    if *show_share_modal.read() {
                        ShareModal {
                            target: ShareTarget::content(
                                format!("{} - {}", episode.title, episode.podcast_title),
                                share_url,
                                ShareKind::PodcastEpisode,
                                episode.image.clone().or(episode.podcast_image.clone()),
                                None,
                            ),
                            on_close: move |_| show_share_modal.set(false),
                        }
                    }
                }
            }
            if is_current_track && is_playing {
                div { class: "border-b border-border bg-primary/5",
                    div { class: "px-6 py-3",
                        if episode.chapters_url.is_some() {
                            div { class: "flex items-center gap-2 text-xs text-muted-foreground mb-2",
                                icons::MusicIcon { class: "w-4 h-4 text-primary" }
                                span { "See chapters below" }
                            }
                        }
                        if !episode.soundbites.is_empty() {
                            if let Some(first_soundbite) = episode.soundbites.first() {
                                div { class: "mt-2",
                                    FeaturedSoundbite {
                                        soundbite: first_soundbite.clone(),
                                        episode_title: episode.title.clone(),
                                        podcast_title: episode.podcast_title.clone(),
                                        image_url: episode.image.clone(),
                                        on_play: {
                                            let ep_track = episode.to_music_track();
                                            move |sb: crate::utils::podcast::Soundbite| {
                                                let is_loaded = music_player::MUSIC_PLAYER
                                                    .peek()
                                                    .current_track
                                                    .as_ref()
                                                    .is_some_and(|t| t.id == ep_track.id);
                                                if is_loaded {
                                                    music_player::seek_to(sb.start_time);
                                                    if !music_player::MUSIC_PLAYER.peek().is_playing {
                                                        music_player::toggle_play();
                                                    }
                                                } else {
                                                    music_player::play_track_at(
                                                        ep_track.clone(),
                                                        None,
                                                        None,
                                                        sb.start_time,
                                                    );
                                                }
                                            }
                                        },
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(ref chapters_url) = episode.chapters_url {
                div { class: "border-b border-border",
                    div {
                        class: "px-6 py-4 flex items-center justify-between cursor-pointer hover:bg-muted/30 transition",
                        onclick: move |_| {
                            let current = *show_chapters.read();
                            show_chapters.set(!current);
                        },
                        h2 { class: "font-semibold text-lg", {tr("audio.chapters")} }
                        span {
                            class: "text-muted-foreground transition-transform",
                            style: if *show_chapters.read() { "" } else { "transform: rotate(180deg)" },
                            icons::ChevronUpIcon { class: "w-4 h-4" }
                        }
                    }
                    if *show_chapters.read() {
                        div { class: "px-6 pb-4",
                            PodcastChapters {
                                chapters_url: chapters_url.clone(),
                                current_time,
                            }
                        }
                    }
                }
            }
            if !episode.transcripts.is_empty() {
                div { class: "border-b border-border",
                    div { class: "px-6 py-4",
                        h2 { class: "font-semibold text-lg", {tr("audio.transcript")} }
                    }
                    div { class: "px-6 pb-4",
                        PodcastTranscript {
                            transcripts: episode.transcripts.clone(),
                            current_time,
                        }
                    }
                }
            }
            if !episode.soundbites.is_empty() {
                div { class: "border-b border-border",
                    div { class: "px-6 py-4",
                        PodcastSoundbites {
                            soundbites: episode.soundbites.clone(),
                            episode_title: Some(episode.title.clone()),
                            on_play: {
                                let ep_track = episode.to_music_track();
                                move |sb: crate::utils::podcast::Soundbite| {
                                    let is_loaded = music_player::MUSIC_PLAYER
                                        .peek()
                                        .current_track
                                        .as_ref()
                                        .is_some_and(|t| t.id == ep_track.id);
                                    if is_loaded {
                                        music_player::seek_to(sb.start_time);
                                        if !music_player::MUSIC_PLAYER.peek().is_playing {
                                            music_player::toggle_play();
                                        }
                                    } else {
                                        music_player::play_track_at(
                                            ep_track.clone(),
                                            None,
                                            None,
                                            sb.start_time,
                                        );
                                    }
                                }
                            },
                        }
                    }
                }
            }
            if !episode.persons.is_empty() {
                div { class: "border-b border-border",
                    div { class: "px-6 py-4",
                        h2 { class: "font-semibold text-lg mb-3", "Guests" }
                        PodcastPersons { persons: episode.persons.clone() }
                    }
                }
            }
            if let Some(ref value_block) = episode.value {
                div { class: "border-b border-border",
                    div { class: "px-6 py-4",
                        h2 { class: "font-semibold text-lg mb-3", "Support" }
                        V4VInfo {
                            value_block: value_block.clone(),
                            show_details: true,
                        }
                    }
                }
            }
            if let Some(ref description) = episode.description {
                {
                    let sanitized_html = nostrblue_protocol::parsing::markdown::sanitize_html(description);
                    let timestamps = extract_show_note_timestamps(description);
                    let ep_track_for_ts = episode.to_music_track();
                    rsx! {
                        div { class: "max-w-5xl mx-auto px-6 py-6 space-y-4",
                            h2 { class: "font-semibold text-lg nb-font-editorial", "Show Notes" }
                            if !timestamps.is_empty() {
                                div { class: "flex flex-wrap gap-1.5",
                                    for (label, secs) in timestamps.iter().take(24) {
                                        {
                                            let seek_secs = *secs;
                                            let t_clone = ep_track_for_ts.clone();
                                            rsx! {
                                                button {
                                                    key: "{label}-{seek_secs}",
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 rounded-full text-xs font-mono bg-blue-500/10 text-blue-600 dark:text-blue-400 hover:bg-blue-500/20 border border-blue-500/20 transition",
                                                    title: "Jump to {label}",
                                                    onclick: move |_| {
                                                        let loaded = music_player::MUSIC_PLAYER
                                                            .peek()
                                                            .current_track
                                                            .as_ref()
                                                            .is_some_and(|c| c.id == t_clone.id);
                                                        if loaded {
                                                            music_player::seek_to(seek_secs);
                                                            if !music_player::MUSIC_PLAYER.peek().is_playing {
                                                                music_player::toggle_play();
                                                            }
                                                        } else {
                                                            music_player::play_track_at(t_clone.clone(), None, None, seek_secs);
                                                        }
                                                    },
                                                    "{label}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div {
                                class: "nb-article-prose prose prose-sm dark:prose-invert max-w-none text-muted-foreground",
                                dangerous_inner_html: "{sanitized_html}",
                            }
                        }
                    }
                }
            }
            EpisodeDiscussion {
                source: episode.source.clone(),
                episode_title: episode.title.clone(),
            }
            div { class: "h-24" }
        }
    }
}

/// NIP-73 / NIP-22 Episode Discussion section (shows episode comments and public
/// NIP-73 Boostagram notes, live-updated via `use_relay_subscription_to`).
#[component]
fn EpisodeDiscussion(source: nostr_music::TrackSource, episode_title: String) -> Element {
    let mut comments = use_signal(Vec::<NostrEvent>::new);
    let mut loading = use_signal(|| true);
    let mut draft = use_signal(String::new);
    let mut is_sending = use_signal(|| false);
    let mut send_error = use_signal(|| None::<String>);
    let load_guard = use_stale_guard();
    let has_signer = *nostr_client::HAS_SIGNER.read();

    // Derive target descriptor: (is_external_nip73, primary_value, author_pubkey_opt)
    let target = match &source {
        nostr_music::TrackSource::RssPodcast { episode_guid, .. } if !episode_guid.trim().is_empty() => {
            Some(("I", format!("podcast:item:guid:{}", episode_guid.trim()), None::<String>))
        }
        nostr_music::TrackSource::NostrPodcast {
            pubkey,
            addr: nostr_music::PodcastAddr::F4 { event_id },
            ..
        } => Some(("E", event_id.clone(), Some(pubkey.clone()))),
        nostr_music::TrackSource::NostrPodcast {
            pubkey,
            addr: nostr_music::PodcastAddr::Legacy { coordinate, .. },
            ..
        } => Some(("A", coordinate.clone(), Some(pubkey.clone()))),
        _ => None,
    };

    let target_for_fetch = target.clone();
    use_effect(move || {
        let client_init = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_init {
            return;
        }
        let Some((tag_key, ref target_val, _)) = target_for_fetch else {
            loading.set(false);
            return;
        };
        let gen_id = load_guard.bump();
        let target_val = target_val.clone();
        loading.set(true);
        spawn(async move {
            let filters: Vec<Filter> = match tag_key {
                "I" => vec![
                    Filter::new()
                        .kind(Kind::Custom(1111))
                        .custom_tag(SingleLetterTag::from_char('I').unwrap(), target_val.clone())
                        .limit(50),
                    Filter::new()
                        .kind(Kind::TextNote)
                        .custom_tag(SingleLetterTag::from_char('i').unwrap(), target_val.clone())
                        .limit(50),
                ],
                "E" => {
                    let mut list = vec![
                        Filter::new()
                            .kind(Kind::Custom(1111))
                            .custom_tag(SingleLetterTag::from_char('E').unwrap(), target_val.clone())
                            .limit(50),
                    ];
                    if let Ok(eid) = EventId::from_hex(&target_val) {
                        list.push(Filter::new().kind(Kind::TextNote).event(eid).limit(50));
                    }
                    list
                }
                "A" => vec![
                    Filter::new()
                        .kind(Kind::Custom(1111))
                        .custom_tag(SingleLetterTag::from_char('A').unwrap(), target_val.clone())
                        .limit(50),
                ],
                _ => Vec::new(),
            };
            if filters.is_empty() {
                if !load_guard.is_stale(gen_id) {
                    loading.set(false);
                }
                return;
            }
            if let Ok(events) = nostr_client::fetch(
                nostr_client::FetchTarget::Auto(filters),
                nostr_client::FetchProfile::Std,
            )
            .await
            {
                if load_guard.is_stale(gen_id) {
                    return;
                }
                let mut list: Vec<NostrEvent> = events.into_iter().collect();
                list.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));
                let pubkeys: Vec<String> = list.iter().map(|e| e.pubkey.to_hex()).collect();
                comments.set(list);
                loading.set(false);
                if !pubkeys.is_empty() {
                    let _ = profiles::fetch_profiles_batch(pubkeys).await;
                }
            } else if !load_guard.is_stale(gen_id) {
                loading.set(false);
            }
        });
    });

    // Live subscription for newly posted kind 1111 comments on this episode.
    let live_filter = target.as_ref().and_then(|(tag_key, target_val, _)| {
        let ch = tag_key.chars().next()?;
        let tag = SingleLetterTag::from_char(ch).ok()?;
        Some(
            Filter::new()
                .kind(Kind::Custom(1111))
                .custom_tag(tag, target_val.clone())
                .since(nostr::types::time::Timestamp::from(
                    crate::platform::timestamp::now_secs(),
                )),
        )
    });
    crate::hooks::use_relay_subscription_to(live_filter, None, Vec::new(), move |ev| {
        if ev.kind == Kind::Custom(1111) {
            let mut list = comments.peek().clone();
            if !list.iter().any(|c| c.id == ev.id) {
                let pk = ev.pubkey.to_hex();
                list.insert(0, ev.clone());
                comments.set(list);
                spawn(async move {
                    let _ = profiles::fetch_profile(pk).await;
                });
            }
        }
    });

    let Some((tag_key, target_val, target_pubkey)) = target else {
        return rsx! {};
    };

    let comment_list = comments.read().clone();

    rsx! {
        div { class: "max-w-5xl mx-auto px-6 py-6 border-t border-border space-y-4",
            div { class: "flex items-center justify-between",
                h2 { class: "font-semibold text-lg nb-font-editorial flex items-center gap-2",
                    icons::MessageCircleIcon { class: "w-5 h-5 text-primary" }
                    "Discussion"
                    if !comment_list.is_empty() {
                        span { class: "text-xs font-normal text-muted-foreground",
                            "({comment_list.len()})"
                        }
                    }
                }
            }

            if has_signer {
                form {
                    class: "flex flex-col sm:flex-row gap-2",
                    onsubmit: {
                        let target_val = target_val.clone();
                        let target_pubkey = target_pubkey.clone();
                        let ep_title = episode_title.clone();
                        move |evt: FormEvent| {
                            evt.prevent_default();
                            if *is_sending.peek() {
                                return;
                            }
                            let text = draft.read().trim().to_string();
                            if text.is_empty() {
                                return;
                            }
                            let target_val = target_val.clone();
                            let target_pubkey = target_pubkey.clone();
                            let ep_title = ep_title.clone();
                            is_sending.set(true);
                            send_error.set(None);
                            spawn(async move {
                                let mut tags = match tag_key {
                                    "I" => vec![
                                        Tag::custom("I", vec![target_val.clone()]),
                                        Tag::custom("K", vec!["podcast:item:guid".to_string()]),
                                        Tag::custom("i", vec![target_val]),
                                        Tag::custom("k", vec!["podcast:item:guid".to_string()]),
                                    ],
                                    "E" => {
                                        let mut t = vec![
                                            Tag::custom("E", vec![target_val.clone()]),
                                            Tag::custom("K", vec![podcast::KIND_F4_EPISODE.to_string()]),
                                            Tag::custom("e", vec![target_val]),
                                            Tag::custom("k", vec![podcast::KIND_F4_EPISODE.to_string()]),
                                        ];
                                        if let Some(pk) = target_pubkey {
                                            t.push(Tag::custom("P", vec![pk.clone()]));
                                            t.push(Tag::custom("p", vec![pk]));
                                        }
                                        t
                                    }
                                    "A" => {
                                        let mut t = vec![
                                            Tag::custom("A", vec![target_val.clone()]),
                                            Tag::custom("K", vec![podcast::KIND_PODCAST_EPISODE.to_string()]),
                                            Tag::custom("a", vec![target_val]),
                                            Tag::custom("k", vec![podcast::KIND_PODCAST_EPISODE.to_string()]),
                                        ];
                                        if let Some(pk) = target_pubkey {
                                            t.push(Tag::custom("P", vec![pk.clone()]));
                                            t.push(Tag::custom("p", vec![pk]));
                                        }
                                        t
                                    }
                                    _ => Vec::new(),
                                };
                                tags.push(Tag::custom("alt", vec![format!("Comment on {ep_title}")]));
                                let builder = EventBuilder::new(Kind::Custom(1111), text).tags(tags);
                                match publish_queue::enqueue_builder(
                                    builder,
                                    publish_queue::types::QueueEventType::Note,
                                )
                                .await
                                {
                                    Ok(_) => {
                                        draft.set(String::new());
                                    }
                                    Err(e) => {
                                        send_error.set(Some(e));
                                    }
                                }
                                is_sending.set(false);
                            });
                        }
                    },
                    input {
                        r#type: "text",
                        placeholder: "Share a thought about this episode…",
                        class: "flex-1 px-3.5 py-2.5 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        value: "{draft}",
                        disabled: *is_sending.read(),
                        oninput: move |e| draft.set(e.value()),
                    }
                    button {
                        r#type: "submit",
                        disabled: *is_sending.read() || draft.read().trim().is_empty(),
                        class: "px-4 py-2.5 rounded-xl bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition disabled:opacity-50 shrink-0",
                        if *is_sending.read() { "Posting…" } else { "Post" }
                    }
                }
                if let Some(err) = send_error.read().as_ref() {
                    p { class: "text-xs text-destructive", "{err}" }
                }
            } else {
                p { class: "text-xs text-muted-foreground",
                    "Sign in with a Nostr signer to join the episode discussion or post a Boostagram."
                }
            }

            if *loading.read() && comment_list.is_empty() {
                div { class: "space-y-2.5 animate-pulse",
                    for i in 0..2 {
                        div { key: "ep-disc-skel-{i}", class: "h-14 rounded-xl bg-muted/60" }
                    }
                }
            } else if comment_list.is_empty() {
                p { class: "text-sm text-muted-foreground py-2",
                    "No comments or boostagrams for this episode yet."
                }
            } else {
                div { class: "space-y-3",
                    for ev in comment_list.iter().take(40) {
                        {
                            let pk_hex = ev.pubkey.to_hex();
                            let profile = profiles::get_cached_profile(&pk_hex);
                            let author_name = profile
                                .as_ref()
                                .map(|p| p.get_display_name())
                                .unwrap_or_else(|| crate::utils::truncate_pubkey(&pk_hex));
                            let avatar = profile
                                .as_ref()
                                .and_then(|p| p.picture.clone())
                                .filter(|u| !u.is_empty())
                                .unwrap_or_else(|| {
                                    nostrblue_protocol::identicon::shapes_data_url(&pk_hex)
                                });
                            let rel_time = crate::utils::format_relative_time_or(
                                ev.created_at.as_secs(),
                                "just now",
                            );
                            rsx! {
                                div {
                                    key: "{ev.id}",
                                    class: "p-3.5 rounded-xl border border-border/70 bg-card/50 space-y-1.5",
                                    div { class: "flex items-center justify-between gap-2",
                                        Link {
                                            to: crate::route_paths::profile(&(pk_hex.clone())),
                                            class: "flex items-center gap-2 min-w-0 hover:underline",
                                            img {
                                                src: "{avatar}",
                                                alt: "{author_name}",
                                                class: "w-6 h-6 rounded-full object-cover shrink-0",
                                                referrerpolicy: "no-referrer",
                                            }
                                            span { class: "text-xs font-medium truncate", "{author_name}" }
                                        }
                                        span { class: "text-[11px] text-muted-foreground shrink-0", "{rel_time}" }
                                    }
                                    p { class: "text-sm text-foreground/90 whitespace-pre-wrap break-words",
                                        "{ev.content}"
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
/// Skeleton loader for episode detail
#[component]
fn EpisodeDetailSkeleton() -> Element {
    rsx! {
        div { class: "animate-pulse",
            div { class: "p-6",
                div { class: "flex flex-col md:flex-row gap-6",
                    div { class: "w-full md:w-64 aspect-square bg-muted rounded-lg" }
                    div { class: "flex-1 space-y-3",
                        div { class: "h-4 bg-muted rounded w-32" }
                        div { class: "h-8 bg-muted rounded w-3/4" }
                        div { class: "flex gap-2",
                            div { class: "h-4 bg-muted rounded w-24" }
                            div { class: "h-4 bg-muted rounded w-16" }
                        }
                        div { class: "flex gap-2",
                            div { class: "h-6 bg-muted rounded-full w-20" }
                            div { class: "h-6 bg-muted rounded-full w-16" }
                        }
                        div { class: "flex gap-3 mt-4",
                            div { class: "h-12 bg-muted rounded-full w-32" }
                            div { class: "h-12 bg-muted rounded-full w-12" }
                        }
                    }
                }
            }
            div { class: "px-6 py-4 border-t border-border",
                div { class: "h-6 bg-muted rounded w-24 mb-4" }
                div { class: "space-y-2",
                    for i in 0..5 {
                        div { key: "{i}", class: "flex gap-3 p-2",
                            div { class: "w-12 h-12 bg-muted rounded" }
                            div { class: "flex-1 space-y-1",
                                div { class: "h-4 bg-muted rounded w-3/4" }
                                div { class: "h-3 bg-muted rounded w-1/2" }
                            }
                            div { class: "w-12 h-4 bg-muted rounded" }
                        }
                    }
                }
            }
            div { class: "px-6 py-6 border-t border-border space-y-2",
                div { class: "h-6 bg-muted rounded w-32 mb-4" }
                div { class: "h-4 bg-muted rounded w-full" }
                div { class: "h-4 bg-muted rounded w-5/6" }
                div { class: "h-4 bg-muted rounded w-4/6" }
            }
        }
    }
}
/// Fetch Nostr podcast episode by naddr/coordinate
async fn fetch_nostr_episode(addr: &str) -> Result<(DisplayEpisode, PodcastMetadata), String> {
    // Resolve the episode event by coordinate (naddr, legacy kind 30054) or by
    // event id (nevent/note, NIP-F4 kind 54).
    let episode_event = match nostr::nips::nip19::Nip19::from_bech32(addr) {
        Ok(nostr::nips::nip19::Nip19::Coordinate(coord)) => {
            let relays = coord.relays.iter().map(|r| r.to_string()).collect();
            nostr_client::fetch_event_by_coordinate_with_relays(
                coord.coordinate.kind.as_u16(),
                coord.coordinate.public_key.to_hex(),
                coord.coordinate.identifier,
                relays,
            )
            .await?
            .ok_or_else(|| "Episode not found".to_string())?
        }
        _ => {
            // nevent / note / hex (NIP-F4 kind 54)
            let parsed = crate::utils::nips::nip19::parse_event_id(addr)
                .ok_or_else(|| format!("Invalid episode address: {}", addr))?;
            crate::stores::nostr_client::fetching::fetch_event_targeted(
                parsed,
                Duration::from_secs(12),
            )
            .await?
            .ok_or_else(|| "Episode not found".to_string())?
        }
    };
    let episode = podcast::parse_any_episode(&episode_event)?;
    let pubkey_hex = episode_event.pubkey.to_hex();
    // Fetch the show metadata: try both NIP-F4 (10154) and legacy (30078).
    let metadata_filter = Filter::new()
        .kinds([
            Kind::from(podcast::KIND_F4_PODCAST_META),
            Kind::from(podcast::KIND_APP_DATA),
        ])
        .author(PublicKey::from_hex(&pubkey_hex).map_err(|e| e.to_string())?)
        .limit(5);
    let metadata_events =
        nostr_client::fetch_events_db_merge(metadata_filter, Duration::from_secs(5)).await?;
    let metadata = metadata_events
        .iter()
        .find_map(|ev| podcast::parse_any_podcast_metadata(ev).ok());
    let metadata = metadata.unwrap_or_else(|| PodcastMetadata {
        title: "Unknown Podcast".to_string(),
        description: None,
        author: None,
        image: None,
        language: None,
        categories: Vec::new(),
        explicit: false,
        website: None,
        funding: Vec::new(),
        value: None,
        pubkey: pubkey_hex,
        d_tag: String::new(),
        created_at: 0,
        authors: Vec::new(),
        source_kind: 0,
    });
    let display_episode =
        DisplayEpisode::from_nostr_episode(&episode, &metadata.title, metadata.image.as_deref());
    Ok((display_episode, metadata))
}
/// Fetch RSS podcast episode by podcast ID (numeric Podcast Index ID) or feed URL and episode GUID
async fn fetch_rss_episode(podcast_id: &str, episode_id: &str) -> Result<DisplayEpisode, String> {
    use crate::services::podcast_index;
    let decoded_episode_id = urlencoding::decode(episode_id)
        .map_err(|e| format!("Invalid episode ID encoding: {}", e))?
        .into_owned();
    if let Ok(feed_id) = podcast_id.parse::<u64>() {
        log::info!(
            "Fetching episode via Podcast Index API: feed_id={}, episode_id={}",
            feed_id,
            decoded_episode_id
        );
        if let Ok(ep_num_id) = decoded_episode_id.parse::<u64>()
            && let Ok((feed, episode)) = futures::future::try_join(
                podcast_index::get_podcast_by_id(feed_id),
                podcast_index::get_episode_by_id(ep_num_id),
            )
            .await
        {
            return Ok(DisplayEpisode::from_podcast_index_episode(&episode, &feed));
        }
        let (feed, episodes) = futures::future::try_join(
            podcast_index::get_podcast_by_id(feed_id),
            podcast_index::get_episodes_by_feed_id(feed_id, Some(100), None),
        )
        .await?;
        let episode = episodes
            .iter()
            .find(|ep| {
                ep.id.to_string() == decoded_episode_id
                    || ep.guid.as_deref() == Some(decoded_episode_id.as_str())
            })
            .ok_or_else(|| format!("Episode not found: {}", decoded_episode_id))?;
        return Ok(DisplayEpisode::from_podcast_index_episode(episode, &feed));
    }
    let feed_url = urlencoding::decode(podcast_id)
        .map_err(|e| format!("Invalid podcast URL encoding: {}", e))?
        .into_owned();
    log::info!(
        "Fetching episode via RSS feed: url={}, episode_guid={}",
        feed_url,
        decoded_episode_id
    );
    let podcast = podcast_rss::fetch_podcast_feed(&feed_url).await?;
    let episode = podcast
        .episodes
        .iter()
        .find(|ep| ep.guid == decoded_episode_id)
        .ok_or_else(|| "Episode not found".to_string())?;
    Ok(DisplayEpisode::from_rss_episode(episode, &podcast))
}

/// Extract clickable `HH:MM:SS` or `MM:SS` timestamps from podcast show notes
/// (stripping HTML tags first so attribute numbers like `12:34` inside URLs are ignored).
pub(crate) fn extract_show_note_timestamps(raw_html: &str) -> Vec<(String, f64)> {
    // Strip HTML tags cleanly.
    let mut plain = String::with_capacity(raw_html.len());
    let mut in_tag = false;
    for ch in raw_html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                plain.push(' ');
            }
            '>' => {
                in_tag = false;
                plain.push(' ');
            }
            _ if !in_tag => plain.push(ch),
            _ => {}
        }
    }

    let mut out = Vec::new();
    let mut seen_secs = std::collections::HashSet::new();
    for token in plain.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| !c.is_ascii_digit() && c != ':');
        if trimmed.contains("http") || !trimmed.contains(':') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split(':').collect();
        let parsed = match parts.as_slice() {
            [mm, ss] if mm.len() <= 2 && ss.len() == 2 => {
                match (mm.parse::<u64>(), ss.parse::<u64>()) {
                    (Ok(m), Ok(s)) if m < 60 && s < 60 => Some((format!("{m}:{s:02}"), m * 60 + s)),
                    _ => None,
                }
            }
            [hh, mm, ss] if hh.len() <= 2 && mm.len() == 2 && ss.len() == 2 => {
                match (hh.parse::<u64>(), mm.parse::<u64>(), ss.parse::<u64>()) {
                    (Ok(h), Ok(m), Ok(s)) if h < 24 && m < 60 && s < 60 => {
                        Some((format!("{h}:{m:02}:{s:02}"), h * 3600 + m * 60 + s))
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some((label, secs)) = parsed
            && seen_secs.insert(secs)
        {
            out.push((label, secs as f64));
        }
    }
    out
}

#[cfg(test)]
mod timestamp_tests {
    use super::extract_show_note_timestamps;

    #[test]
    fn extracts_mm_ss_and_hh_mm_ss_from_html_show_notes() {
        let html = "<p>00:00 Intro<br/>(04:15) Deep dive<br/>1:02:05 Closing &amp; 04:15 duplicate</p>";
        let got = extract_show_note_timestamps(html);
        assert_eq!(
            got,
            vec![
                ("0:00".to_string(), 0.0),
                ("4:15".to_string(), 255.0),
                ("1:02:05".to_string(), 3725.0),
            ]
        );
    }
}


