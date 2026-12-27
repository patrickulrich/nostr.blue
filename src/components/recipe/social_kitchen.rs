//! Social Kitchen components:
//! - PlatedBy ("I Made This!") community plate gallery & composer
//! - NIP-A0 Voice Kitchen Tips (`kind 1244`/`1222`) inline audio players & recorder/upload modal
//! - Kitchen Soundtrack 1-tap `music_player` bar
//! - Host Dinner Party & Potluck Planner modal + CalendarEventViewer Dinner Party menu/potluck widget
//! - Recipe Bites vertical video shelf (`kind 22`/`34236`)
use crate::components::icons::{
    CalendarDaysIcon, CameraIcon, CheckCircleIcon, ChefHatIcon, MicrophoneIcon, MusicIcon,
    PlaySolidIcon, PlusIcon, SparklesIcon, UsersIcon, VideoIcon, XIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{AuthorHeader, MediaUploader, Modal};
use crate::hooks::{use_author_metadata, use_stale_guard};
use crate::routes::Route;
use crate::stores::calendar_store;
use crate::stores::music_player::{self, MusicTrack};
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::nostr_music;
use crate::stores::recipe_store::{self, CachedRecipe};
use crate::stores::video_store::{
    set_verts_playlist_handoff, VertsPlaylistHandoff, VertsSessionSource,
};
use crate::utils::format::{format_npub_short, format_relative_time_or};
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::event::Event as NostrEvent;
use nostr::nips::nip01::Coordinate;
use nostrblue_protocol::recipes::cookbook_export::{
    extract_dinner_party_recipes, extract_potluck_slots, extract_rsvp_potluck_claim,
    RECIPE_BITE_HASHTAGS,
};
use std::time::Duration;

fn extract_media_url(ev: &NostrEvent) -> Option<String> {
    for tag in ev.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("imeta") {
            for entry in s.iter().skip(1) {
                if let Some(url) = entry.strip_prefix("url ")
                    && is_valid_http_url(url.trim())
                {
                    return Some(url.trim().to_string());
                }
            }
        } else if s.first().map(String::as_str) == Some("url")
            && let Some(u) = s.get(1)
            && is_valid_http_url(u)
        {
            return Some(u.clone());
        }
    }
    ev.content
        .split_whitespace()
        .find(|w| is_valid_http_url(w))
        .map(str::to_string)
}

/// 1-tap Kitchen Soundtrack bar when a recipe carries an attached `34139` playlist or `31237` radio.
#[component]
pub fn KitchenSoundtrackPill(soundtrack_coord: String) -> Element {
    let mut loading = use_signal(|| false);
    let toast = consume_toast();
    let coord_clone = soundtrack_coord.clone();

    rsx! {
        button {
            r#type: "button",
            disabled: *loading.read(),
            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-violet-500/12 text-violet-700 dark:text-violet-300 border border-violet-500/25 hover:bg-violet-500/20 disabled:opacity-60 transition cursor-pointer",
            title: "Play attached Kitchen Soundtrack",
            onclick: move |_| {
                if *loading.read() {
                    return;
                }
                let coord_str = coord_clone.clone();
                loading.set(true);
                spawn(async move {
                    let mut played = false;
                    if let Ok(coord) = Coordinate::parse(&coord_str) {
                        if coord.kind.as_u16() == 31237 {
                            if let Ok(Some(ev)) = nostr_client::fetch_event_by_coordinate_with_relays(
                                31237,
                                coord.public_key.to_hex(),
                                coord.identifier.clone(),
                                vec![],
                            )
                            .await
                                && let Ok(station) = crate::utils::radio::RadioStation::from_event(&ev)
                            {
                                music_player::play_radio_station(&station, None);
                                played = true;
                            }
                        } else if coord.kind.as_u16() == 34139
                            && let Ok(Some(pl)) = nostr_music::fetch_playlist_by_coordinate_with_kind(
                                34139,
                                &coord.public_key.to_hex(),
                                &coord.identifier,
                                vec![],
                            )
                            .await
                        {
                            let mut tracks = Vec::new();
                            for t_ref in pl.track_refs.iter().take(20) {
                                if let Ok(tc) = Coordinate::parse(t_ref)
                                    && let Ok(Some(ev)) =
                                        nostr_client::fetch_event_by_coordinate_with_relays(
                                            tc.kind.as_u16(),
                                            tc.public_key.to_hex(),
                                            tc.identifier,
                                            vec![],
                                        )
                                        .await
                                    && let Ok(nt) = nostr_music::parse_track_event(&ev)
                                {
                                    tracks.push(MusicTrack::from(nt));
                                }
                            }
                            if let Some(first) = tracks.first().cloned() {
                                music_player::play_track(first, Some(tracks), Some(0));
                                played = true;
                            }
                        }
                    }
                    loading.set(false);
                    if played {
                        toast.success(
                            "Kitchen Soundtrack playing".to_string(),
                            ToastOptions::new()
                                .duration(Duration::from_secs(2))
                                .permanent(false),
                        );
                    } else {
                        toast.info(
                            "Soundtrack unavailable".to_string(),
                            ToastOptions::new()
                                .description("Could not load attached playlist or radio.")
                                .duration(Duration::from_secs(2))
                                .permanent(false),
                        );
                    }
                });
            },
            MusicIcon { class: "w-3.5 h-3.5".to_string() }
            if *loading.read() { "Loading soundtrack…" } else { "Play Kitchen Soundtrack" }
        }
    }
}

/// Community "I Made This!" (PlatedBy) gallery & composer section on a recipe page.
#[component]
pub fn PlatedBySection(recipe: CachedRecipe) -> Element {
    let mut notes = use_signal(Vec::<NostrEvent>::new);
    let mut loading = use_signal(|| true);
    let mut show_modal = use_signal(|| false);
    let mut plate_note = use_signal(String::new);
    let mut plate_photo = use_signal(|| None::<String>);
    let mut submitting = use_signal(|| false);
    let guard = use_stale_guard();
    let toast = consume_toast();
    let has_signer = *HAS_SIGNER.read();
    let a_tag = recipe.a_tag.clone();

    use_effect(use_reactive(&a_tag, move |coord| {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = guard.bump();
        loading.set(true);
        spawn(async move {
            if let Ok(found) = recipe_store::fetch_plated_notes(&coord, 24).await
                && !guard.is_stale(stamp)
            {
                notes.set(found);
            }
            if !guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    }));

    let items = notes.read().clone();

    rsx! {
        section { class: "space-y-3 pt-6 border-t border-border/70",
            div { class: "flex items-center justify-between gap-2",
                div {
                    h2 { class: "text-lg font-bold text-foreground flex items-center gap-2",
                        CameraIcon { class: "w-5 h-5 text-primary".to_string() }
                        "Made by the Community"
                        if !items.is_empty() {
                            span { class: "text-xs font-medium text-muted-foreground", "({items.len()})" }
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Share a photo or tweak after cooking this recipe."
                    }
                }
                if has_signer {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| show_modal.set(true),
                        CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                        "I Made This!"
                    }
                }
            }

            if *loading.read() {
                div { class: "flex gap-3 overflow-x-auto pb-1 animate-pulse",
                    for i in 0..3 {
                        div { key: "pl-sk-{i}", class: "w-56 h-32 shrink-0 rounded-xl bg-muted" }
                    }
                }
            } else if items.is_empty() {
                p { class: "text-xs text-muted-foreground italic",
                    "No plated photos yet — be the first to cook it and share your result!"
                }
            } else {
                div { class: "flex gap-3 overflow-x-auto pb-2 scrollbar-none",
                    for ev in items.iter().take(12) {
                        PlatedNoteCard { key: "{ev.id}", event: ev.clone() }
                    }
                }
            }

            if *show_modal.read() {
                Modal {
                    open: use_signal(|| true),
                    size: ModalSize::Md,
                    class: "bg-background p-5 mx-4".to_string(),
                    on_close: Some(EventHandler::new(move |_| show_modal.set(false))),
                    div { class: "space-y-4",
                        div { class: "flex items-center justify-between",
                            DialogTitle { class: "text-base font-bold flex items-center gap-2",
                                CameraIcon { class: "w-5 h-5 text-primary".to_string() }
                                "I Made This!"
                            }
                            button {
                                r#type: "button",
                                class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                                onclick: move |_| show_modal.set(false),
                                XIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        textarea {
                            class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background resize-none",
                            rows: "3",
                            placeholder: "How did it turn out? Any tweaks or tips for others?",
                            value: "{plate_note}",
                            oninput: move |e| plate_note.set(e.value()),
                        }
                        if let Some(ref url) = *plate_photo.read() {
                            div { class: "relative rounded-xl overflow-hidden h-40 border border-border",
                                img { src: "{url}", alt: "Plated dish", class: "w-full h-full object-cover" }
                                button {
                                    r#type: "button",
                                    class: "absolute top-2 right-2 p-1 rounded-full bg-black/70 text-white cursor-pointer",
                                    onclick: move |_| plate_photo.set(None),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                        MediaUploader {
                            button_label: "Upload Dish Photo".to_string(),
                            accept: "image/*",
                            on_upload: move |url: String| {
                                if is_valid_http_url(&url) {
                                    plate_photo.set(Some(url));
                                }
                            },
                        }
                        div { class: "flex justify-end gap-2",
                            button {
                                r#type: "button",
                                class: "px-3.5 py-1.5 text-sm text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| show_modal.set(false),
                                "Cancel"
                            }
                            button {
                                r#type: "button",
                                disabled: *submitting.read(),
                                class: "px-4 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                onclick: {
                                    let rec = recipe.clone();
                                    move |_| {
                                        if *submitting.read() {
                                            return;
                                        }
                                        let rec_inner = rec.clone();
                                        let note_val = plate_note.read().clone();
                                        let photo_val = plate_photo.read().clone();
                                        submitting.set(true);
                                        spawn(async move {
                                            let res = recipe_store::publish_plated_note(
                                                &rec_inner,
                                                &note_val,
                                                photo_val.as_deref(),
                                            )
                                            .await;
                                            submitting.set(false);
                                            match res {
                                                Ok(_) => {
                                                    plate_note.set(String::new());
                                                    plate_photo.set(None);
                                                    show_modal.set(false);
                                                    toast.success(
                                                        "Plate shared!".to_string(),
                                                        ToastOptions::new()
                                                            .duration(Duration::from_secs(2))
                                                            .permanent(false),
                                                    );
                                                }
                                                Err(e) => toast.error(
                                                    "Could not post".to_string(),
                                                    ToastOptions::new()
                                                        .description(e)
                                                        .duration(Duration::from_secs(3))
                                                        .permanent(false),
                                                ),
                                            }
                                        });
                                    }
                                },
                                if *submitting.read() { "Sharing…" } else { "Share Plate" }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn PlatedNoteCard(event: NostrEvent) -> Element {
    let pk = event.pubkey.to_hex();
    let meta = use_author_metadata(pk.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| format_npub_short(&pk));
    let pic = meta.read().as_ref().and_then(|m| m.picture.clone());
    let photo = extract_media_url(&event);
    let snippet: String = event
        .content
        .split_whitespace()
        .filter(|w| !w.starts_with("http://") && !w.starts_with("https://"))
        .collect::<Vec<_>>()
        .join(" ");

    rsx! {
        Link {
            to: Route::Note {
                note_id: event.id.to_hex(),
                from_voice: None,
            },
            class: "w-60 shrink-0 rounded-2xl border border-border/80 bg-card overflow-hidden hover:border-primary/40 transition flex flex-col",
            if let Some(ref img) = photo {
                div { class: "h-28 w-full bg-muted overflow-hidden",
                    img { src: "{img}", alt: "Plated dish", class: "w-full h-full object-cover", loading: "lazy" }
                }
            }
            div { class: "p-3 space-y-1.5 flex-1",
                AuthorHeader {
                    pubkey: pk,
                    name,
                    picture: pic,
                    avatar_class: "w-5 h-5 rounded-full".to_string(),
                }
                if !snippet.is_empty() {
                    p { class: "text-xs text-foreground line-clamp-2", "{snippet}" }
                }
                p { class: "text-[10px] text-muted-foreground",
                    "{format_relative_time_or(event.created_at.as_secs(), \"\")}"
                }
            }
        }
    }
}

/// NIP-A0 Voice Kitchen Tips (`kind 1244`/`1222`) section with inline audio players & uploader.
#[component]
pub fn VoiceKitchenTipsSection(recipe: CachedRecipe) -> Element {
    let mut tips = use_signal(Vec::<NostrEvent>::new);
    let mut loading = use_signal(|| true);
    let mut show_modal = use_signal(|| false);
    let mut audio_url = use_signal(String::new);
    let mut caption = use_signal(String::new);
    let mut submitting = use_signal(|| false);
    let guard = use_stale_guard();
    let toast = consume_toast();
    let has_signer = *HAS_SIGNER.read();
    let rec_for_fetch = recipe.clone();
    let a_tag = recipe.a_tag.clone();

    use_effect(use_reactive(&a_tag, move |_| {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = guard.bump();
        let rec = rec_for_fetch.clone();
        loading.set(true);
        spawn(async move {
            if let Ok(found) = recipe_store::fetch_voice_kitchen_tips(&rec).await
                && !guard.is_stale(stamp)
            {
                tips.set(found);
            }
            if !guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    }));

    let items = tips.read().clone();

    rsx! {
        section { class: "space-y-3 pt-6 border-t border-border/70",
            div { class: "flex items-center justify-between gap-2",
                div {
                    h2 { class: "text-lg font-bold text-foreground flex items-center gap-2",
                        MicrophoneIcon { class: "w-5 h-5 text-primary".to_string() }
                        "Voice Kitchen Tips"
                        if !items.is_empty() {
                            span { class: "text-xs font-medium text-muted-foreground", "({items.len()})" }
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Hands-free NIP-A0 audio notes from chefs and home cooks."
                    }
                }
                if has_signer {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold border border-border bg-background hover:bg-accent transition cursor-pointer",
                        onclick: move |_| show_modal.set(true),
                        MicrophoneIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                        "Add Voice Tip"
                    }
                }
            }

            if *loading.read() {
                div { class: "h-14 rounded-xl bg-muted animate-pulse" }
            } else if items.is_empty() {
                p { class: "text-xs text-muted-foreground italic",
                    "No voice tips attached yet."
                }
            } else {
                div { class: "space-y-2.5",
                    for ev in items.iter() {
                        VoiceTipRow { key: "{ev.id}", event: ev.clone() }
                    }
                }
            }

            if *show_modal.read() {
                Modal {
                    open: use_signal(|| true),
                    size: ModalSize::Md,
                    class: "bg-background p-5 mx-4".to_string(),
                    on_close: Some(EventHandler::new(move |_| show_modal.set(false))),
                    div { class: "space-y-4",
                        div { class: "flex items-center justify-between",
                            DialogTitle { class: "text-base font-bold flex items-center gap-2",
                                MicrophoneIcon { class: "w-5 h-5 text-primary".to_string() }
                                "Share a Voice Kitchen Tip"
                            }
                            button {
                                r#type: "button",
                                class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                                onclick: move |_| show_modal.set(false),
                                XIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Upload a short audio clip (MP3, M4A, OGG, WebM) or paste an audio URL to publish a NIP-A0 voice tip on this recipe."
                        }
                        MediaUploader {
                            button_label: "Upload Audio Tip".to_string(),
                            accept: "audio/*",
                            on_upload: move |url: String| audio_url.set(url),
                        }
                        input {
                            class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background",
                            r#type: "url",
                            placeholder: "https://… (uploaded audio URL)",
                            value: "{audio_url}",
                            oninput: move |e| audio_url.set(e.value()),
                        }
                        input {
                            class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background",
                            r#type: "text",
                            placeholder: "Short caption (e.g., 'How to tell when the roux is ready')",
                            value: "{caption}",
                            oninput: move |e| caption.set(e.value()),
                        }
                        div { class: "flex justify-end gap-2",
                            button {
                                r#type: "button",
                                class: "px-3.5 py-1.5 text-sm text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| show_modal.set(false),
                                "Cancel"
                            }
                            button {
                                r#type: "button",
                                disabled: *submitting.read() || audio_url.read().trim().is_empty(),
                                class: "px-4 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                onclick: {
                                    let rec = recipe.clone();
                                    move |_| {
                                        if *submitting.read() {
                                            return;
                                        }
                                        let rec_inner = rec.clone();
                                        let u = audio_url.read().clone();
                                        let cap = caption.read().clone();
                                        submitting.set(true);
                                        spawn(async move {
                                            let res = recipe_store::publish_voice_kitchen_tip(
                                                &rec_inner,
                                                &u,
                                                &cap,
                                                None,
                                            )
                                            .await;
                                            submitting.set(false);
                                            match res {
                                                Ok(_) => {
                                                    audio_url.set(String::new());
                                                    caption.set(String::new());
                                                    show_modal.set(false);
                                                    toast.success(
                                                        "Voice tip published!".to_string(),
                                                        ToastOptions::new()
                                                            .duration(Duration::from_secs(2))
                                                            .permanent(false),
                                                    );
                                                }
                                                Err(e) => toast.error(
                                                    "Could not publish voice tip".to_string(),
                                                    ToastOptions::new()
                                                        .description(e)
                                                        .duration(Duration::from_secs(3))
                                                        .permanent(false),
                                                ),
                                            }
                                        });
                                    }
                                },
                                if *submitting.read() { "Publishing…" } else { "Publish Voice Tip" }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn VoiceTipRow(event: NostrEvent) -> Element {
    let pk = event.pubkey.to_hex();
    let meta = use_author_metadata(pk.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| format_npub_short(&pk));
    let pic = meta.read().as_ref().and_then(|m| m.picture.clone());
    let audio = extract_media_url(&event);
    let alt_caption = event
        .tags
        .iter()
        .find(|t| t.kind() == "alt")
        .and_then(|t| t.content())
        .map(str::to_string);

    rsx! {
        div { class: "p-3 rounded-xl border border-border/80 bg-card space-y-2",
            div { class: "flex items-center justify-between gap-2",
                AuthorHeader {
                    pubkey: pk,
                    name,
                    picture: pic,
                    avatar_class: "w-6 h-6 rounded-full".to_string(),
                }
                span { class: "text-[11px] text-muted-foreground",
                    "{format_relative_time_or(event.created_at.as_secs(), \"\")}"
                }
            }
            if let Some(ref cap) = alt_caption {
                p { class: "text-xs text-foreground", "{cap}" }
            }
            if let Some(ref src) = audio {
                audio {
                    class: "w-full h-9",
                    controls: true,
                    preload: "metadata",
                    src: "{src}",
                }
            }
        }
    }
}

/// Modal to spin up an NBIP-02 Dinner Party & Potluck Calendar Event (`kind 31923`) from a recipe.
#[component]
pub fn HostDinnerPartyModal(
    recipe_a_tag: String,
    recipe_title: String,
    on_close: EventHandler<()>,
) -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let mut title = use_signal(|| format!("Dinner Party: {recipe_title}"));
    let mut summary = use_signal(|| format!("Cooking {recipe_title} together — claim a potluck dish below!"));
    let mut location = use_signal(String::new);
    let mut hours_from_now = use_signal(|| "48".to_string());
    let mut slots_text = use_signal(|| "Side Salad\nBread or Starter\nDrinks\nDessert".to_string());
    let mut busy = use_signal(|| false);

    rsx! {
        Modal {
            open: use_signal(|| true),
            size: ModalSize::Md,
            class: "bg-background p-5 mx-4 max-h-[88vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "space-y-4",
                div { class: "flex items-center justify-between",
                    DialogTitle { class: "text-base font-bold flex items-center gap-2",
                        CalendarDaysIcon { class: "w-5 h-5 text-primary".to_string() }
                        "Host a Dinner Party"
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }
                p { class: "text-xs text-muted-foreground",
                    "Creates a NIP-52 Calendar Event linking this recipe on the menu with claimable potluck dish slots."
                }
                div { class: "space-y-3",
                    div {
                        label { class: "block text-xs font-semibold mb-1", "Event Title" }
                        input {
                            class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background",
                            r#type: "text",
                            value: "{title}",
                            oninput: move |e| title.set(e.value()),
                        }
                    }
                    div { class: "grid grid-cols-2 gap-3",
                        div {
                            label { class: "block text-xs font-semibold mb-1", "Location (optional)" }
                            input {
                                class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background",
                                r#type: "text",
                                placeholder: "My kitchen / neighborhood",
                                value: "{location}",
                                oninput: move |e| location.set(e.value()),
                            }
                        }
                        div {
                            label { class: "block text-xs font-semibold mb-1", "Starts in (hours)" }
                            input {
                                class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background",
                                r#type: "number",
                                min: "1",
                                value: "{hours_from_now}",
                                oninput: move |e| hours_from_now.set(e.value()),
                            }
                        }
                    }
                    div {
                        label { class: "block text-xs font-semibold mb-1", "Notes for Guests" }
                        textarea {
                            class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background resize-none",
                            rows: "2",
                            value: "{summary}",
                            oninput: move |e| summary.set(e.value()),
                        }
                    }
                    div {
                        label { class: "block text-xs font-semibold mb-1", "Potluck Dish Slots (one per line)" }
                        textarea {
                            class: "w-full px-3 py-2 text-xs font-mono rounded-xl border border-border bg-background resize-none",
                            rows: "4",
                            value: "{slots_text}",
                            oninput: move |e| slots_text.set(e.value()),
                        }
                    }
                }
                div { class: "flex justify-end gap-2 pt-1",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-1.5 text-sm text-muted-foreground hover:text-foreground cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        disabled: *busy.read() || title.read().trim().is_empty(),
                        class: "inline-flex items-center gap-1.5 px-4 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                        onclick: move |_| {
                            if *busy.read() {
                                return;
                            }
                            let t = title.read().clone();
                            let s = summary.read().clone();
                            let loc = location.read().clone();
                            let hrs = hours_from_now.read().parse::<u64>().unwrap_or(48).max(1);
                            let now = crate::platform::timestamp::now_secs();
                            let start_ts = now.saturating_add(hrs * 3600);
                            let end_ts = Some(start_ts.saturating_add(3 * 3600));
                            let slots: Vec<(String, String)> = slots_text
                                .read()
                                .lines()
                                .enumerate()
                                .filter_map(|(idx, line)| {
                                    let lbl = line.trim();
                                    (!lbl.is_empty()).then(|| (format!("slot-{}", idx + 1), lbl.to_string()))
                                })
                                .collect();
                            let recipes = vec![recipe_a_tag.clone()];
                            busy.set(true);
                            spawn(async move {
                                let res = calendar_store::publish_dinner_party(
                                    &t, &s, start_ts, end_ts, &loc, &recipes, &slots,
                                )
                                .await;
                                busy.set(false);
                                match res {
                                    Ok(naddr) => {
                                        toast.success(
                                            "Dinner Party created!".to_string(),
                                            ToastOptions::new()
                                                .duration(Duration::from_secs(2))
                                                .permanent(false),
                                        );
                                        on_close.call(());
                                        nav.push(Route::CalendarEventDetail { naddr, from: None });
                                    }
                                    Err(e) => toast.error(
                                        "Failed to create event".to_string(),
                                        ToastOptions::new()
                                            .description(e)
                                            .duration(Duration::from_secs(3))
                                            .permanent(false),
                                    ),
                                }
                            });
                        },
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        if *busy.read() { "Creating…" } else { "Publish Dinner Party" }
                    }
                }
            }
        }
    }
}

/// Embedded NBIP-02 Dinner Party Menu & Potluck Slots widget for `CalendarEventViewer`.
#[component]
pub fn DinnerPartyMenuSection(
    event_coordinate: String,
    event_author: String,
    event_kind: u16,
    event_d_tag: String,
) -> Element {
    let mut linked_recipes = use_signal(Vec::<String>::new);
    let mut potluck_slots =
        use_signal(Vec::<nostrblue_protocol::recipes::cookbook_export::PotluckSlot>::new);
    let mut claimed_map = use_signal(std::collections::HashMap::<String, Vec<(String, String)>>::new);
    let mut active_slot = use_signal(|| None::<(String, String)>);
    let mut dish_input = use_signal(String::new);
    let mut claiming = use_signal(|| false);
    let toast = consume_toast();
    let has_signer = *HAS_SIGNER.read();
    let coord_for_fetch = event_coordinate.clone();
    let author_for_fetch = event_author.clone();
    let d_for_fetch = event_d_tag.clone();

    use_effect(use_reactive(&coord_for_fetch, move |coord| {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let author = author_for_fetch.clone();
        let d_tag = d_for_fetch.clone();
        spawn(async move {
            if let Ok(Some(raw_ev)) =
                nostr_client::fetch_event_by_coordinate_with_relays(event_kind, author, d_tag, vec![])
                    .await
            {
                linked_recipes.set(extract_dinner_party_recipes(&raw_ev));
                potluck_slots.set(extract_potluck_slots(&raw_ev));
            }
            let filter = nostr::filter::Filter::new()
                .kind(nostr::event::Kind::Custom(31925))
                .custom_tag(nostr::filter::SingleLetterTag::from_char('a').unwrap(), &coord)
                .limit(100);
            if let Ok(events) = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(5)).await {
                let mut map: std::collections::HashMap<String, Vec<(String, String)>> =
                    std::collections::HashMap::new();
                for ev in events {
                    if let Some((slot_id, dish)) = extract_rsvp_potluck_claim(&ev) {
                        map.entry(slot_id).or_default().push((ev.pubkey.to_hex(), dish));
                    }
                }
                claimed_map.set(map);
            }
        });
    }));

    let recipes_vec = linked_recipes.read().clone();
    let slots_vec = potluck_slots.read().clone();
    if recipes_vec.is_empty() && slots_vec.is_empty() {
        return rsx! {};
    }

    rsx! {
        div { class: "rounded-xl border border-primary/30 bg-card p-4 space-y-3",
            div { class: "flex items-center gap-2",
                ChefHatIcon { class: "w-4 h-4 text-primary".to_string() }
                h2 { class: "text-sm font-bold text-foreground", "Dinner Party Menu & Potluck" }
            }
            if !recipes_vec.is_empty() {
                div { class: "space-y-1.5",
                    p { class: "text-xs font-semibold text-muted-foreground", "On the Menu" }
                    for coord in recipes_vec.iter() {
                        {
                            let d_label = coord.split(':').nth(2).unwrap_or(coord).replace('-', " ");
                            let naddr_or_coord = Coordinate::parse(coord)
                                .ok()
                                .and_then(|c| nostr::nips::nip19::ToBech32::to_bech32(&c).ok())
                                .unwrap_or_else(|| coord.clone());
                            rsx! {
                                Link {
                                    key: "dp-rec-{coord}",
                                    to: Route::RecipeDetail { naddr: naddr_or_coord },
                                    class: "flex items-center justify-between gap-2 px-3 py-2 rounded-lg bg-muted/60 hover:bg-accent transition text-xs font-medium",
                                    span { class: "capitalize truncate", "{d_label}" }
                                    span { class: "text-primary shrink-0", "Open Recipe →" }
                                }
                            }
                        }
                    }
                }
            }
            if !slots_vec.is_empty() {
                div { class: "space-y-2",
                    p { class: "text-xs font-semibold text-muted-foreground flex items-center gap-1.5",
                        UsersIcon { class: "w-3.5 h-3.5".to_string() }
                        "Potluck Sign-Up"
                    }
                    for slot in slots_vec.iter() {
                        {
                            let claims = claimed_map.read().get(&slot.id).cloned().unwrap_or_default();
                            let slot_id = slot.id.clone();
                            let slot_label = slot.label.clone();
                            rsx! {
                                div {
                                    key: "slot-{slot.id}",
                                    class: "flex items-center justify-between gap-2 p-2.5 rounded-lg border border-border/70 bg-background/70 text-xs",
                                    div { class: "min-w-0",
                                        p { class: "font-semibold text-foreground", "{slot.label}" }
                                        if claims.is_empty() {
                                            p { class: "text-[11px] text-muted-foreground", "Open slot" }
                                        } else {
                                            for (pk, dish) in claims.iter() {
                                                p { key: "{pk}-{dish}", class: "text-[11px] text-emerald-600 dark:text-emerald-400",
                                                    "{format_npub_short(pk)}: {dish}"
                                                }
                                            }
                                        }
                                    }
                                    if has_signer {
                                        button {
                                            r#type: "button",
                                            class: "px-2.5 py-1 rounded-full text-[11px] font-semibold bg-primary/10 text-primary hover:bg-primary/15 shrink-0 cursor-pointer",
                                            onclick: move |_| {
                                                dish_input.set(String::new());
                                                active_slot.set(Some((slot_id.clone(), slot_label.clone())));
                                            },
                                            "Claim"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some((slot_id, slot_label)) = active_slot.read().clone() {
                div { class: "p-3 rounded-xl bg-muted/60 space-y-2",
                    p { class: "text-xs font-semibold", "Bringing for {slot_label}:" }
                    div { class: "flex gap-2",
                        input {
                            class: "flex-1 px-3 py-1.5 text-xs rounded-lg border border-border bg-background",
                            r#type: "text",
                            placeholder: "e.g., Sourdough focaccia & olive oil",
                            value: "{dish_input}",
                            oninput: move |e| dish_input.set(e.value()),
                        }
                        button {
                            r#type: "button",
                            disabled: *claiming.read() || dish_input.read().trim().is_empty(),
                            class: "px-3 py-1.5 rounded-lg text-xs font-semibold bg-primary text-primary-foreground disabled:opacity-50 cursor-pointer",
                            onclick: {
                                let coord = event_coordinate.clone();
                                let author = event_author.clone();
                                move |_| {
                                    let dish = dish_input.read().trim().to_string();
                                    let sid = slot_id.clone();
                                    let coord_inner = coord.clone();
                                    let author_inner = author.clone();
                                    claiming.set(true);
                                    spawn(async move {
                                        let res = calendar_store::claim_potluck_slot(
                                            &coord_inner,
                                            &author_inner,
                                            &sid,
                                            &dish,
                                        )
                                        .await;
                                        claiming.set(false);
                                        match res {
                                            Ok(_) => {
                                                if let Some(me) = crate::stores::auth_store::get_pubkey() {
                                                    claimed_map
                                                        .write()
                                                        .entry(sid)
                                                        .or_default()
                                                        .push((me, dish));
                                                }
                                                active_slot.set(None);
                                                toast.success(
                                                    "Slot claimed & RSVP sent!".to_string(),
                                                    ToastOptions::new()
                                                        .duration(Duration::from_secs(2))
                                                        .permanent(false),
                                                );
                                            }
                                            Err(e) => toast.error(
                                                "Claim failed".to_string(),
                                                ToastOptions::new()
                                                    .description(e)
                                                    .duration(Duration::from_secs(3))
                                                    .permanent(false),
                                            ),
                                        }
                                    });
                                }
                            },
                            if *claiming.read() { "Saving…" } else { "Confirm" }
                        }
                    }
                }
            }
        }
    }
}

/// Horizontal short-form cooking video **Bites** shelf (`kind 22` / `34236`).
#[component]
pub fn RecipeBitesShelf(#[props(default = 12)] limit: usize) -> Element {
    let nav = navigator();
    let mut bites = use_signal(Vec::<NostrEvent>::new);
    let mut loading = use_signal(|| true);
    let guard = use_stale_guard();

    use_effect(move || {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = guard.bump();
        loading.set(true);
        spawn(async move {
            if let Ok(found) = recipe_store::fetch_recipe_bites(limit).await
                && !guard.is_stale(stamp)
            {
                bites.set(found);
            }
            if !guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    });

    let items = bites.read().clone();
    if !*loading.read() && items.is_empty() {
        return rsx! {};
    }

    let open_bites_at = move |initial_index: usize| {
        let all_bites = bites.peek().clone();
        if !all_bites.is_empty() {
            let oldest = all_bites
                .iter()
                .map(|e| e.created_at.as_secs())
                .min()
                .map(|ts| ts.saturating_sub(1));
            set_verts_playlist_handoff(VertsPlaylistHandoff {
                source: VertsSessionSource::Hashtags {
                    label: "Recipe Bites".to_string(),
                    tags: RECIPE_BITE_HASHTAGS.iter().map(|t| (*t).to_string()).collect(),
                },
                events: all_bites,
                initial_index,
                has_more: true,
                oldest_timestamp: oldest,
                back_route: Some(nostrblue_core::route_paths::recipes_home().into()),
            });
        }
        nav.push(Route::VideosVerts {});
    };

    rsx! {
        section { class: "space-y-3",
            div { class: "flex items-center justify-between gap-2",
                h2 { class: "text-base font-bold text-foreground flex items-center gap-2",
                    VideoIcon { class: "w-4 h-4 text-primary".to_string() }
                    "Recipe Bites"
                    span { class: "text-xs font-normal text-muted-foreground", "Short cooking clips" }
                }
                button {
                    r#type: "button",
                    class: "text-xs font-medium text-primary hover:underline cursor-pointer",
                    onclick: move |_| open_bites_at(0),
                    "Watch Bites →"
                }
            }
            if *loading.read() {
                div { class: "flex gap-3 overflow-x-auto pb-1 animate-pulse",
                    for i in 0..5 {
                        div { key: "bite-sk-{i}", class: "w-36 h-56 shrink-0 rounded-2xl bg-muted" }
                    }
                }
            } else {
                div { class: "flex gap-3 overflow-x-auto pb-2 scrollbar-none",
                    for (idx, ev) in items.iter().enumerate() {
                        {
                            let title = ev
                                .tags
                                .iter()
                                .find(|t| t.kind() == "title")
                                .and_then(|t| t.content())
                                .unwrap_or("Cooking Bite")
                                .to_string();
                            let thumb = ev.tags.iter().find_map(|t| {
                                let s = t.as_slice();
                                if s.first().map(String::as_str) == Some("thumb")
                                    || s.first().map(String::as_str) == Some("image")
                                {
                                    s.get(1).filter(|u| is_valid_http_url(u)).cloned()
                                } else if s.first().map(String::as_str) == Some("imeta") {
                                    s.iter()
                                        .find_map(|p| p.strip_prefix("image "))
                                        .filter(|u| is_valid_http_url(u))
                                        .map(str::to_string)
                                } else {
                                    None
                                }
                            });
                            rsx! {
                                button {
                                    key: "{ev.id}",
                                    r#type: "button",
                                    class: "group relative w-36 h-56 shrink-0 rounded-2xl overflow-hidden border border-border/70 bg-muted hover:border-primary/50 transition text-left cursor-pointer",
                                    onclick: move |_| open_bites_at(idx),
                                    if let Some(ref img) = thumb {
                                        img {
                                            src: "{img}",
                                            alt: "{title}",
                                            class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                                            loading: "lazy",
                                        }
                                    } else {
                                        div { class: "w-full h-full bg-gradient-to-br from-orange-500/20 via-muted to-amber-500/15 flex items-center justify-center",
                                            SparklesIcon { class: "w-7 h-7 text-primary/60".to_string() }
                                        }
                                    }
                                    div { class: "absolute inset-0 bg-gradient-to-t from-black/80 via-black/15 to-transparent" }
                                    span { class: "absolute top-2 right-2 w-7 h-7 rounded-full bg-black/55 backdrop-blur-sm text-white flex items-center justify-center",
                                        PlaySolidIcon { class: "w-3 h-3".to_string() }
                                    }
                                    div { class: "absolute inset-x-0 bottom-0 p-2.5",
                                        p { class: "text-white text-xs font-semibold line-clamp-2", "{title}" }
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
