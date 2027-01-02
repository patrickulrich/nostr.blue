use super::ViewerShell;
use crate::components::confirm_modal::ConfirmModal;
use crate::components::{TrackCard, TrackCardSkeleton};
use crate::stores::{auth_store, music_player, nostr_client, nostr_music, profiles};
use dioxus::prelude::*;

/// Fetch a playlist (any supported kind) by naddr, then render it.
#[component]
pub fn PlaylistViewer(naddr: String) -> Element {
    let mut playlist = use_signal(|| None::<nostr_music::NostrPlaylist>);
    let mut loading = use_signal(|| true);
    let mut error_msg = use_signal(|| None::<String>);
    use_effect(use_reactive!(|naddr| {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let naddr_clone = naddr.clone();
        loading.set(true);
        error_msg.set(None);
        spawn(async move {
            let parsed = match crate::utils::nips::nip19::parse_naddr(&naddr_clone) {
                Ok(result) => result,
                Err(e) => {
                    error_msg.set(Some(e));
                    loading.set(false);
                    return;
                }
            };
            let fetched = nostr_music::fetch_playlist_by_coordinate_with_kind(
                parsed.kind,
                &parsed.pubkey,
                &parsed.identifier,
                parsed.relay_hints,
            )
            .await;
            match fetched {
                Ok(Some(pl)) => {
                    playlist.set(Some(pl));
                }
                Ok(None) => {
                    playlist.set(None);
                }
                Err(e) => {
                    error_msg.set(Some(e));
                }
            }
            loading.set(false);
        });
    }));
    let pl_opt = playlist.read().clone();
    let header_title = pl_opt
        .as_ref()
        .map(|pl| pl.title.clone())
        .unwrap_or_else(|| "Playlist".to_string());
    let content = pl_opt.map(|pl| {
        rsx! {
            div { class: "p-4",
                PlaylistBody { playlist: pl }
            }
        }
    });
    rsx! {
        ViewerShell {
            back_to: Some(crate::route_paths::music_home().into()),
            back_label: "Back to Music".to_string(),
            title: header_title,
            max_width: "max-w-4xl",
            what: "playlist".to_string(),
            not_found_picture: "🎵".to_string(),
            loading,
            error: error_msg,
            content,
        }
    }
}

fn ErrorBanner(err: String) -> Element {
    rsx! {
        div { class: "p-3 bg-destructive/10 border border-destructive rounded-lg text-destructive text-sm",
            "{err}"
        }
    }
}

/// The playlist header + track list shared by [PlaylistViewer] and
/// [crate::components::viewers::bookmark_set_viewer::BookmarkSetViewer]
/// (playlist-shaped NIP-51 bookmark sets).
///
/// For the signed-in owner, an inline editor handles metadata edits, track
/// reordering/removal, and NIP-09 deletion; every mutation re-publishes the
/// addressable through the publish queue (see `nostr_music`).
#[component]
pub fn PlaylistBody(playlist: nostr_music::NostrPlaylist) -> Element {
    let initial = playlist.clone();
    let mut current = use_signal(|| initial.clone());
    let mut tracks = use_signal(Vec::<music_player::MusicTrack>::new);
    let mut creator_name = use_signal(|| String::from("Unknown"));
    let mut loading_tracks = use_signal(|| true);
    let mut action_error = use_signal(|| None::<String>);
    let mut working = use_signal(|| false);
    let mut editing = use_signal(|| false);
    let mut share_copied = use_signal(|| false);
    let mut show_delete_confirm = use_signal(|| false);

    let navigator = navigator();
    let is_own = auth_store::get_pubkey().as_deref() == Some(initial.pubkey.as_str());

    // Editor state (seeded when entering edit mode).
    let mut ed_title = use_signal(String::new);
    let mut ed_description = use_signal(String::new);
    let mut ed_image = use_signal(String::new);
    let mut ed_public = use_signal(|| true);
    let mut ed_collaborative = use_signal(|| false);
    let mut ed_tracks = use_signal(Vec::<String>::new);

    let refresh_tracks = move |pl: nostr_music::NostrPlaylist| {
        spawn(async move {
            loading_tracks.set(true);
            match nostr_music::resolve_playlist_tracks(&pl).await {
                Ok(nostr_tracks) => {
                    let music_tracks: Vec<music_player::MusicTrack> =
                        nostr_tracks.into_iter().map(|t| t.into()).collect();
                    #[cfg(feature = "android_auto")]
                    if !music_tracks.is_empty() {
                        let mut offline_tracks = music_tracks.clone();
                        crate::stores::downloads::resolver::rewrite_playlist(&mut offline_tracks);
                        let id_key = pl.naddr.as_deref().unwrap_or(&pl.coordinate);
                        let key = format!("playlist:{id_key}");
                        if let Ok(json) = serde_json::to_string(&offline_tracks) {
                            std::mem::drop(tokio::task::spawn_blocking(move || {
                                let _ = crate::platform::android_media::save_browse_cache(
                                    &key, &json,
                                );
                            }));
                        }
                    }
                    tracks.set(music_tracks);
                }
                Err(e) => {
                    log::warn!("Failed to resolve playlist tracks: {}", e);
                    tracks.set(Vec::new());
                }
            }
            loading_tracks.set(false);
        });
    };

    use_effect(use_reactive!(|initial| {
        current.set(initial.clone());
        let author_pk = initial.pubkey.clone();
        spawn(async move {
            if let Ok(profile) = profiles::fetch_profile(author_pk).await {
                creator_name.set(profile.get_display_name());
            }
        });
        refresh_tracks(initial.clone());
    }));

    let refetch_playlist = move || {
        let pl = current.read().clone();
        spawn(async move {
            if let Ok(Some(fresh)) =
                nostr_music::fetch_playlist_by_coordinate_with_kind(
                    pl.kind,
                    &pl.pubkey,
                    &pl.d_tag,
                    Vec::new(),
                )
                .await
            {
                current.set(fresh.clone());
                refresh_tracks(fresh);
            }
        });
    };

    let play_playlist = move |_| {
        let playlist_tracks = tracks.read().clone();
        if let Some(first_track) = playlist_tracks.first().cloned() {
            music_player::play_track(first_track, Some(playlist_tracks), Some(0));
        }
    };

    let share = move |_| {
        let pl = current.read().clone();
        if let Some(naddr) = pl.naddr.clone() {
            spawn(async move {
                let web_url = format!("https://nostr.blue/address/{}", naddr);
                let text = format!("{}\n{}", pl.title, web_url);
                if crate::platform::clipboard::copy_to_clipboard(&text).await.is_ok() {
                    share_copied.set(true);
                }
            });
        }
    };

    let start_editing = move |_| {
        let pl = current.read().clone();
        ed_title.set(pl.title.clone());
        ed_description.set(pl.description.clone().unwrap_or_default());
        ed_image.set(pl.image.clone().unwrap_or_default());
        ed_public.set(pl.is_public);
        ed_collaborative.set(pl.is_collaborative);
        ed_tracks.set(pl.track_refs.clone());
        action_error.set(None);
        editing.set(true);
    };

    let save_edit = move |_| {
        let pl = current.read().clone();
        let title = ed_title.read().trim().to_string();
        if title.is_empty() || *working.read() {
            return;
        }
        working.set(true);
        action_error.set(None);
        let description = {
            let d = ed_description.read().trim().to_string();
            if d.is_empty() { None } else { Some(d) }
        };
        let image = {
            let i = ed_image.read().trim().to_string();
            if i.is_empty() { None } else { Some(i) }
        };
        let track_refs = ed_tracks.read().clone();
        let is_public = *ed_public.read();
        let is_collaborative = *ed_collaborative.read();
        spawn(async move {
            match nostr_music::update_playlist(
                &pl,
                title,
                description,
                image,
                track_refs,
                is_public,
                is_collaborative,
            )
            .await
            {
                Ok(_) => {
                    editing.set(false);
                    refetch_playlist();
                }
                Err(e) => action_error.set(Some(e)),
            }
            working.set(false);
        });
    };

    // NIP-09 coordinate deletion is destructive and irreversible: for
    // bookmark-set playlists (kind 30003) it deletes the ENTIRE set —
    // including any non-track bookmarks it carries — not just the track list.
    // Confirm before firing.
    let delete_playlist = move |_| {
        show_delete_confirm.set(true);
    };

    let confirm_delete_playlist = move |_| {
        show_delete_confirm.set(false);
        let pl = current.read().clone();
        if *working.read() {
            return;
        }
        working.set(true);
        action_error.set(None);
        spawn(async move {
            match nostr_music::delete_playlist(&pl).await {
                Ok(_) => {
                    navigator.replace(crate::route_paths::music_home());
                }
                Err(e) => action_error.set(Some(e)),
            }
            working.set(false);
        });
    };

    let mut remove_track = move |index: usize| {
        let pl = current.read().clone();
        let tracks_snapshot = tracks.read().clone();
        let Some(track) = tracks_snapshot.get(index) else {
            return;
        };
        let Some(nostr_music::TrackSource::Nostr { coordinate, pubkey, d_tag }) =
            Some(track.source.clone())
        else {
            return;
        };
        let nostr_track = nostr_music::NostrTrack {
            event_id: String::new(),
            pubkey,
            d_tag,
            coordinate,
            title: track.title.clone(),
            url: String::new(),
            image: None,
            gradient: None,
            duration: None,
            genres: Vec::new(),
            ai_generated: false,
            created_at: 0,
        };
        if *working.read() {
            return;
        }
        working.set(true);
        action_error.set(None);
        spawn(async move {
            match nostr_music::remove_track_from_playlist(&pl, &nostr_track).await {
                Ok(_) => refetch_playlist(),
                Err(e) => action_error.set(Some(e)),
            }
            working.set(false);
        });
    };

    rsx! {
        div { class: "space-y-8",
            if *editing.read() {
                div { class: "p-6 bg-card rounded-xl border border-border space-y-5",
                    h2 { class: "text-xl font-bold", "Edit Playlist" }
                    if let Some(err) = action_error.read().clone() {
                        {ErrorBanner(err)}
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Title *" }
                        input {
                            r#type: "text",
                            class: "w-full px-4 py-3 border border-border rounded-lg bg-background focus:outline-hidden focus:ring-2 focus:ring-primary",
                            value: "{ed_title}",
                            oninput: move |e| ed_title.set(e.value()),
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Description" }
                        textarea {
                            rows: "2",
                            class: "w-full px-4 py-3 border border-border rounded-lg bg-background focus:outline-hidden focus:ring-2 focus:ring-primary resize-none",
                            value: "{ed_description}",
                            oninput: move |e| ed_description.set(e.value()),
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium mb-2", "Cover Image URL" }
                        input {
                            r#type: "url",
                            class: "w-full px-4 py-3 border border-border rounded-lg bg-background focus:outline-hidden focus:ring-2 focus:ring-primary",
                            value: "{ed_image}",
                            oninput: move |e| ed_image.set(e.value()),
                        }
                    }
                    div { class: "flex flex-wrap gap-6",
                        label { class: "flex items-center gap-2 text-sm",
                            input {
                                r#type: "checkbox",
                                class: "w-4 h-4 rounded border-border",
                                checked: *ed_public.read(),
                                onchange: move |e| ed_public.set(e.checked()),
                            }
                            "Public playlist"
                        }
                        label { class: "flex items-center gap-2 text-sm",
                            input {
                                r#type: "checkbox",
                                class: "w-4 h-4 rounded border-border",
                                checked: *ed_collaborative.read(),
                                onchange: move |e| ed_collaborative.set(e.checked()),
                            }
                            "Collaborative"
                        }
                    }
                    div { class: "space-y-1",
                        h3 { class: "text-sm font-medium mb-3", "Tracks" }
                        if ed_tracks.read().is_empty() {
                            p { class: "text-sm text-muted-foreground", "No tracks." }
                        } else {
                            div { class: "divide-y divide-border/50",
                                for (index , coord) in ed_tracks.read().iter().enumerate() {
                                    {
                                        let idx = index;
                                        let count = ed_tracks.read().len();
                                        // Key the title by coordinate: the
                                        // resolved `tracks` list drops
                                        // unresolvable refs, so positional
                                        // indexing shifts every label after
                                        // the first resolution failure.
                                        let track_title = tracks
                                            .read()
                                            .iter()
                                            .find_map(|t| match &t.source {
                                                nostr_music::TrackSource::Nostr {
                                                    coordinate,
                                                    ..
                                                } if coordinate == coord => {
                                                    Some(t.title.clone())
                                                }
                                                _ => None,
                                            })
                                            .unwrap_or_else(|| "Track".to_string());
                                        rsx! {
                                            div {
                                                key: "{idx}",
                                                class: "flex items-center gap-3 py-2",
                                                span { class: "text-xs text-muted-foreground w-6", "{idx + 1}" }
                                                span { class: "flex-1 text-sm truncate", "{track_title}" }
                                                button {
                                                    class: "p-1.5 hover:bg-muted rounded-full transition disabled:opacity-30",
                                                    disabled: idx == 0,
                                                    onclick: move |_| {
                                                        let mut t = ed_tracks.write();
                                                        if idx > 0 {
                                                            t.swap(idx - 1, idx);
                                                        }
                                                    },
                                                    "↑"
                                                }
                                                button {
                                                    class: "p-1.5 hover:bg-muted rounded-full transition disabled:opacity-30",
                                                    disabled: idx + 1 >= count,
                                                    onclick: move |_| {
                                                        let mut t = ed_tracks.write();
                                                        if idx + 1 < t.len() {
                                                            t.swap(idx, idx + 1);
                                                        }
                                                    },
                                                    "↓"
                                                }
                                                button {
                                                    class: "p-1.5 hover:bg-destructive/10 text-destructive rounded-full transition",
                                                    onclick: move |_| {
                                                        ed_tracks.write().remove(idx);
                                                    },
                                                    "✕"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "flex items-center gap-3 pt-2",
                        button {
                            class: "px-5 py-2.5 bg-primary text-primary-foreground rounded-lg font-medium hover:bg-primary/90 transition disabled:opacity-50",
                            disabled: *working.read(),
                            onclick: save_edit,
                            if *working.read() { "Saving…" } else { "Save" }
                        }
                        button {
                            class: "px-5 py-2.5 border border-border rounded-lg hover:bg-muted transition",
                            onclick: move |_| editing.set(false),
                            "Cancel"
                        }
                        div { class: "flex-1" }
                        button {
                            class: "px-5 py-2.5 border border-destructive text-destructive rounded-lg hover:bg-destructive/10 transition disabled:opacity-50",
                            disabled: *working.read(),
                            onclick: delete_playlist,
                            "Delete Playlist"
                        }
                    }
                    if *show_delete_confirm.read() {
                        ConfirmModal {
                            title: "Delete Playlist?".to_string(),
                            message: if current.read().kind
                                == crate::utils::list_kinds::NAMED_BOOKMARKS
                            {
                                "This playlist is a NIP-51 bookmark set (kind 30003). Deleting it removes the ENTIRE bookmark set — including any non-track bookmarks (articles, notes, profiles) it contains — for every client. This cannot be undone.".to_string()
                            } else {
                                "This deletes the playlist event from relays. This cannot be undone.".to_string()
                            },
                            confirm_text: Some("Delete".to_string()),
                            cancel_text: Some("Cancel".to_string()),
                            on_confirm: confirm_delete_playlist,
                            on_cancel: move |_| show_delete_confirm.set(false),
                        }
                    }
                }
            } else {
                div { class: "flex flex-col sm:flex-row items-start gap-6 p-6 bg-card rounded-xl border border-border",
                    div { class: "w-48 h-48 rounded-lg overflow-hidden bg-muted shrink-0",
                        if let Some(ref image) = current.read().image {
                            img {
                                src: "{image}",
                                alt: "Playlist cover",
                                class: "w-full h-full object-cover",
                            }
                        } else {
                            div { class: "w-full h-full bg-gradient-to-br from-purple-500/30 to-blue-500/30 flex items-center justify-center",
                                crate::components::icons::MusicNotesAltIcon { class: "w-16 h-16 text-muted-foreground/50".to_string() }
                            }
                        }
                    }
                    div { class: "flex-1 min-w-0",
                        span { class: "text-xs font-medium text-muted-foreground uppercase tracking-wide",
                            if current.read().kind == 34139 { "Playlist" } else { "Playlist (Bookmark Set)" }
                        }
                        h1 { class: "text-3xl font-bold mt-1", "{current.read().title}" }
                        if let Some(ref desc) = current.read().description {
                            p { class: "text-muted-foreground mt-2", "{desc}" }
                        }
                        div { class: "flex flex-wrap items-center gap-x-4 gap-y-1 mt-4 text-sm text-muted-foreground",
                            span { "by {creator_name}" }
                            span { "·" }
                            span { "{current.read().track_refs.len()} tracks" }
                            if current.read().is_collaborative {
                                span { "·" }
                                span { class: "text-primary", "Collaborative" }
                            }
                            if !current.read().is_public {
                                span { "·" }
                                span {
                                    title: "Private playlist",
                                    "🔒 Private"
                                }
                            }
                        }
                        if !current.read().categories.is_empty() {
                            div { class: "flex flex-wrap gap-2 mt-4",
                                for cat in current.read().categories.iter() {
                                    span {
                                        key: "{cat}",
                                        class: "px-2 py-1 bg-muted rounded-full text-xs",
                                        "{cat}"
                                    }
                                }
                            }
                        }
                        if let Some(err) = action_error.read().clone() {
                            div { class: "mt-4", {ErrorBanner(err)} }
                        }
                        div { class: "flex flex-wrap items-center gap-3 mt-6",
                            button {
                                r#type: "button",
                                class: "px-6 py-3 bg-primary text-primary-foreground rounded-full font-medium hover:bg-primary/90 transition flex items-center gap-2 disabled:opacity-50",
                                disabled: tracks.read().is_empty(),
                                onclick: play_playlist,
                                crate::components::icons::PlayTriangleAltIcon { class: "w-5 h-5".to_string() }
                                "Play"
                            }
                            if !tracks.read().is_empty() {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-3 border border-border rounded-full text-sm hover:bg-muted transition inline-flex items-center gap-1.5",
                                    onclick: move |_| {
                                        let list = tracks.read().clone();
                                        crate::stores::downloads::store::enqueue_many_manual(&list);
                                    },
                                    crate::components::icons::DownloadIcon { class: "w-4 h-4".to_string() }
                                    "Download Playlist"
                                }
                            }
                            button {
                                class: "px-4 py-3 border border-border rounded-full text-sm hover:bg-muted transition",
                                onclick: share,
                                if *share_copied.read() { "Copied!" } else { "Share" }
                            }
                            if is_own && nostr_client_has_signer() {
                                button {
                                    class: "px-4 py-3 border border-border rounded-full text-sm hover:bg-muted transition",
                                    onclick: start_editing,
                                    "Edit"
                                }
                            }
                        }
                    }
                }
                div { class: "space-y-1",
                    h2 { class: "text-lg font-semibold mb-4", "Tracks" }
                    if *loading_tracks.read() {
                        div { class: "space-y-2",
                            for i in 0..3 {
                                TrackCardSkeleton { key: "{i}" }
                            }
                        }
                    } else if tracks.read().is_empty() {
                        div { class: "text-center py-12 text-muted-foreground",
                            p { "No tracks in this playlist yet." }
                        }
                    } else {
                        {
                            let playlist_arc = std::sync::Arc::new(tracks.read().clone());
                            rsx! {
                                div { class: "divide-y divide-border/50",
                                    for (index , track) in playlist_arc.iter().enumerate() {
                                        {
                                            let show_remove = is_own && nostr_client_has_signer();
                                            let remove_index = index;
                                            rsx! {
                                                div {
                                                    key: "{track.id}",
                                                    class: "flex items-center gap-1",
                                                    div { class: "flex-1 min-w-0",
                                                        TrackCard {
                                                            track: track.clone(),
                                                            show_album: false,
                                                            show_sats: true,
                                                            playlist: Some(playlist_arc.clone()),
                                                        }
                                                    }
                                                    if show_remove {
                                                        button {
                                                            class: "p-2 text-muted-foreground hover:text-destructive hover:bg-destructive/10 rounded-full transition shrink-0 disabled:opacity-50",
                                                            title: "Remove from playlist",
                                                            disabled: *working.read(),
                                                            onclick: move |_| remove_track(remove_index),
                                                            crate::components::icons::XMarkAlt3Icon { class: "w-4 h-4".to_string() }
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
}

fn nostr_client_has_signer() -> bool {
    *crate::stores::nostr_client::HAS_SIGNER.read()
}
