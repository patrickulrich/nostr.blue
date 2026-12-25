use crate::components::{ExploreTrackCard, ExploreTrackCardSkeleton};
use crate::hooks::use_infinite_scroll_with_generation;
use crate::routes::Route;
use crate::services::music_explore;
use crate::stores::music_player::MusicTrack;
use crate::utils::pagination::safe_cursor_from_timestamps;
use dioxus::prelude::*;
use nostr::types::time::Timestamp;
use std::collections::HashSet;
use std::sync::Arc;
use crate::hooks::use_stale_guard::use_stale_guard;

const PAGE_SIZE: usize = 100;

const GENRES: &[&str] = &[
    "all",
    "Rock",
    "Pop",
    "Hip-Hop",
    "Electronic",
    "Folk",
    "Jazz",
    "Classical",
    "Blues",
    "Country",
    "Reggae",
    "Punk",
    "Metal",
];

fn genre_opt(genre: &str) -> Option<&str> {
    if genre == "all" {
        None
    } else {
        Some(genre)
    }
}

/// Full Songs browse page (Wavlake + Nostr + Podcasting 2.0), newest first.
/// Genre chips filter Wavlake + Nostr (RSS is unfiltered). Infinite scroll
/// advances both the Nostr `until` cursor and the Wavlake `nextCursor`.
#[component]
pub fn MusicTracks() -> Element {
    let mut tracks = use_signal(Vec::<MusicTrack>::new);
    let mut loading = use_signal(|| true);
    let mut has_more = use_signal(|| true);
    let mut oldest_nostr_ts = use_signal(|| None::<u64>);
    let mut wavlake_cursor = use_signal(|| None::<String>);
    let request_guard = use_stale_guard();
    let mut selected_genre = use_signal(|| String::from("all"));
    let feed_reset_generation = use_stale_guard();

    // Page-1 load (all sources). Re-runs on genre change.
    use_effect(move || {
        let genre = selected_genre.read().clone();
        tracks.set(Vec::new());
        // Unmounts the sentinel (skeleton renders): re-attach the
        // infinite-scroll observer to the node that mounts with fresh tracks.
        feed_reset_generation.bump();
        oldest_nostr_ts.set(None);
        wavlake_cursor.set(None);
        has_more.set(true);
        loading.set(true);
        let token = request_guard.bump();
        spawn(async move {
            let (result, next_wavlake) =
                music_explore::fetch_explore_songs_page(PAGE_SIZE, genre_opt(&genre)).await;
            if request_guard.is_stale(token) {
                return;
            }
            let nostr_ts: Vec<u64> = result
                .iter()
                .filter(|t| matches!(t.source, crate::stores::nostr_music::TrackSource::Nostr { .. }))
                .filter_map(|t| t.created_at)
                .collect();
            let next_nostr = safe_cursor_from_timestamps(&nostr_ts);
            let more_available = next_wavlake.is_some() || next_nostr.is_some();
            oldest_nostr_ts.set(next_nostr);
            wavlake_cursor.set(next_wavlake);
            has_more.set(more_available);
            tracks.set(result);
            feed_reset_generation.bump();
            loading.set(false);
        });
    });

    let load_more = move || {
        if *loading.read() || !*has_more.read() {
            return;
        }
        let genre = selected_genre.read().clone();
        let until_secs = *oldest_nostr_ts.read();
        let cur_wavlake = wavlake_cursor.read().clone();
        if until_secs.is_none() && cur_wavlake.is_none() {
            has_more.set(false);
            return;
        }
        loading.set(true);
        let token = request_guard.bump();
        spawn(async move {
            let (more, next_wavlake, nostr_count) = music_explore::fetch_more_explore_songs(
                PAGE_SIZE,
                genre_opt(&genre),
                until_secs.map(Timestamp::from),
                cur_wavlake.as_deref(),
            )
            .await;
            if request_guard.is_stale(token) {
                return;
            }
            if more.is_empty() {
                oldest_nostr_ts.set(None);
                wavlake_cursor.set(None);
                has_more.set(false);
            } else {
                let nostr_ts: Vec<u64> = more
                    .iter()
                    .filter(|t| {
                        matches!(t.source, crate::stores::nostr_music::TrackSource::Nostr { .. })
                    })
                    .filter_map(|t| t.created_at)
                    .collect();
                let next_nostr = if nostr_count > 0 {
                    safe_cursor_from_timestamps(&nostr_ts)
                } else {
                    None
                };
                oldest_nostr_ts.set(next_nostr);
                wavlake_cursor.set(next_wavlake.clone());
                let mut current = tracks.read().clone();
                let existing: HashSet<String> = current.iter().map(|t| t.id.clone()).collect();
                let mut added = 0usize;
                for t in more {
                    if !existing.contains(&t.id) {
                        current.push(t);
                        added += 1;
                    }
                }
                tracks.set(current);
                has_more.set(added > 0 && (next_wavlake.is_some() || next_nostr.is_some()));
            }
            loading.set(false);
        });
    };

    let sentinel_id =
        use_infinite_scroll_with_generation(load_more, has_more, loading, feed_reset_generation);

    rsx! {
        div { class: "max-w-5xl mx-auto p-4 space-y-6",
            Link {
                to: Route::MusicHome {},
                class: "inline-flex items-center gap-1 text-sm text-muted-foreground hover:text-foreground transition",
                crate::components::icons::ChevronLeftAlt4Icon { class: "w-4 h-4".to_string() }
                "Back to Music"
            }
            h1 { class: "text-2xl font-bold", "All Songs" }
            // Genre filter chips.
            div { class: "flex gap-2 overflow-x-auto pb-2 scrollbar-hide",
                for genre in GENRES {
                    {
                        let g = genre.to_string();
                        let is_selected = *selected_genre.read() == g;
                        rsx! {
                            button {
                                key: "{g}",
                                class: if is_selected { "px-3 py-1.5 rounded-full text-xs font-medium bg-primary text-primary-foreground whitespace-nowrap shrink-0" } else { "px-3 py-1.5 rounded-full text-xs font-medium bg-muted hover:bg-muted/80 text-foreground whitespace-nowrap shrink-0" },
                                onclick: move |_| selected_genre.set(g.clone()),
                                "{g}"
                            }
                        }
                    }
                }
            }
            if *loading.read() && tracks.read().is_empty() {
                div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-6 gap-4",
                    for i in 0..12 {
                        ExploreTrackCardSkeleton { key: "{i}" }
                    }
                }
            } else if tracks.read().is_empty() {
                div { class: "text-center py-16 text-muted-foreground",
                    "No tracks found right now. Check back later."
                }
            } else {
                div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-6 gap-4",
                    {
                        let playlist = Arc::new(tracks.read().clone());
                        rsx! {
                            for track in playlist.iter() {
                                ExploreTrackCard {
                                    key: "{track.id}",
                                    track: track.clone(),
                                    playlist: Some(playlist.clone()),
                                }
                            }
                        }
                    }
                }
                if *has_more.read() {
                    div { id: "{sentinel_id}", class: "h-20 flex items-center justify-center",
                        div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-6 gap-4 w-full",
                            for i in 0..6 {
                                ExploreTrackCardSkeleton { key: "{i}" }
                            }
                        }
                    }
                } else {
                    div { class: "text-center py-8 text-muted-foreground text-sm", "You've reached the end" }
                }
            }
        }
    }
}
