use crate::components::composer::{
    ComposerCard, ComposerField, ComposerShell, ComposerTagChips, ComposerWidth,
};
use crate::components::icons;
use crate::components::MediaUploader;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::auth_store;
use crate::stores::nostr_client;
use crate::utils::radio::{build_station_naddr, fetch_station_by_naddr, KIND_RADIO_STATION};
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventBuilder, Kind, Tag};
use std::collections::HashMap;
/// A stream entry in the form
#[derive(Clone, Default)]
struct StreamEntry {
    url: String,
    format: String,
    bitrate: String,
    codec: String,
    sample_rate: String,
    is_primary: bool,
}
/// Form data for creating a radio station
#[derive(Clone, Default)]
struct StationFormData {
    name: String,
    description: String,
    thumbnail: String,
    website: String,
    location: String,
    country_code: String,
    genres: String,
    languages: String,
    streams: Vec<StreamEntry>,
}
#[component]
pub fn RadioStationNew(edit_naddr: Option<String>) -> Element {
    let edit_naddr = edit_naddr.filter(|s| !s.trim().is_empty());
    let navigator = use_navigator();
    let mut name = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut thumbnail_url = use_signal(String::new);
    let mut website = use_signal(String::new);
    let mut location = use_signal(String::new);
    let mut country_code = use_signal(String::new);
    let mut genres = use_signal(Vec::<String>::new);
    let mut languages = use_signal(String::new);
    let mut streams = use_signal(|| vec![StreamEntry::default()]);
    let mut is_submitting = use_signal(|| false);
    let mut is_loading_edit = use_signal(|| edit_naddr.is_some());
    let mut error = use_signal(|| None::<String>);
    let mut edit_d_tag = use_signal(|| None::<String>);
    let mut edit_unauthorized = use_signal(|| false);
    let content_hash = use_memo(move || {
        let streams_repr = streams
            .read()
            .iter()
            .map(|s| {
                format!(
                    "{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}",
                    s.url, s.format, s.bitrate, s.codec, s.sample_rate, s.is_primary
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let genres_joined = genres.read().join(",");
        calculate_multi_hash(&[
            &name.read(),
            &description.read(),
            &thumbnail_url.read(),
            &website.read(),
            &location.read(),
            &country_code.read(),
            &genres_joined,
            &languages.read(),
            &streams_repr,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);
    let is_edit = edit_naddr.is_some();
    let edit_naddr_for_effect = edit_naddr.clone();
    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let Some(naddr) = edit_naddr_for_effect.clone() else {
            is_loading_edit.set(false);
            return;
        };
        if !client_initialized {
            return;
        }
        is_loading_edit.set(true);
        edit_unauthorized.set(false);
        error.set(None);
        spawn(async move {
            match fetch_station_by_naddr(&naddr).await {
                Ok(station) => {
                    let current_pk = auth_store::get_pubkey();
                    if current_pk.as_deref() != Some(station.pubkey.as_str()) {
                        edit_unauthorized.set(true);
                        error.set(Some(
                            "You can only edit radio stations published by your account"
                                .to_string(),
                        ));
                        is_loading_edit.set(false);
                        return;
                    }
                    name.set(station.name.clone());
                    description.set(station.description.clone().unwrap_or_default());
                    thumbnail_url.set(station.thumbnail.clone().unwrap_or_default());
                    website.set(station.website.clone().unwrap_or_default());
                    location.set(station.location.clone().unwrap_or_default());
                    country_code.set(station.country_code.clone().unwrap_or_default());
                    genres.set(station.genres.clone());
                    languages.set(station.languages.join(", "));
                    edit_d_tag.set(Some(station.d_tag.clone()));
                    let entries: Vec<StreamEntry> = station
                        .streams
                        .iter()
                        .map(|s| {
                            let mime = match &s.format {
                                crate::utils::radio::StreamFormat::Hls => {
                                    "application/vnd.apple.mpegurl"
                                }
                                crate::utils::radio::StreamFormat::Mp3 => "audio/mpeg",
                                crate::utils::radio::StreamFormat::Aac => "audio/aac",
                                crate::utils::radio::StreamFormat::Ogg => "audio/ogg",
                                crate::utils::radio::StreamFormat::Unknown => "",
                            };
                            StreamEntry {
                                url: s.url.clone(),
                                format: mime.to_string(),
                                bitrate: s.quality.bitrate.to_string(),
                                codec: s.quality.codec.clone(),
                                sample_rate: s.quality.sample_rate.to_string(),
                                is_primary: s.is_primary,
                            }
                        })
                        .collect();
                    if !entries.is_empty() {
                        streams.set(entries);
                    }
                    unsaved.mark_saved(*content_hash.read());
                }
                Err(e) => {
                    log::error!("Failed to load station for edit: {}", e);
                    error.set(Some(format!("Failed to load station: {}", e)));
                }
            }
            is_loading_edit.set(false);
        });
    });
    let mut handle_submit = move |_| {
        if *is_submitting.read()
            || *is_loading_edit.read()
            || *edit_unauthorized.read()
            || (is_edit && edit_d_tag.read().is_none())
        {
            return;
        }
        let name_val = name.read().clone();
        let description_val = description.read().clone();
        let thumbnail_val = thumbnail_url.read().clone();
        let website_val = website.read().clone();
        let location_val = location.read().clone();
        let country_val = country_code.read().clone();
        let genres_val = genres.read().join(", ");
        let languages_val = languages.read().clone();
        let streams_val = streams.read().clone();
        if name_val.trim().is_empty() {
            error.set(Some("Station name is required".to_string()));
            return;
        }
        if !thumbnail_val.trim().is_empty() && !is_valid_http_url(thumbnail_val.trim()) {
            error.set(Some(
                "Thumbnail URL must start with http:// or https://".to_string(),
            ));
            return;
        }
        if !website_val.trim().is_empty() && !is_valid_http_url(website_val.trim()) {
            error.set(Some(
                "Website URL must start with http:// or https://".to_string(),
            ));
            return;
        }
        let valid_streams: Vec<_> = streams_val
            .iter()
            .filter(|s| !s.url.trim().is_empty())
            .collect();
        if valid_streams.is_empty() {
            error.set(Some("At least one stream URL is required".to_string()));
            return;
        }
        if valid_streams
            .iter()
            .any(|s| !is_valid_http_url(s.url.trim()))
        {
            error.set(Some(
                "All stream URLs must start with http:// or https://".to_string(),
            ));
            return;
        }
        is_submitting.set(true);
        error.set(None);
        spawn(async move {
            let form_data = StationFormData {
                name: name_val,
                description: description_val,
                thumbnail: thumbnail_val,
                website: website_val,
                location: location_val,
                country_code: country_val,
                genres: genres_val,
                languages: languages_val,
                streams: streams_val,
            };
            match publish_station(form_data, (*edit_d_tag.read()).clone()).await {
                Ok(naddr) => {
                    unsaved.mark_saved(*content_hash.read());
                    navigator.push(crate::route_paths::radio_station(&(naddr)));
                }
                Err(e) => {
                    log::error!("Failed to publish radio station: {}", e);
                    error.set(Some(e));
                    is_submitting.set(false);
                }
            }
        });
    };
    let can_submit = !*is_submitting.read()
        && !*is_loading_edit.read()
        && !*edit_unauthorized.read()
        && !(is_edit && edit_d_tag.read().is_none())
        && !name.read().trim().is_empty()
        && streams.read().iter().any(|s| !s.url.trim().is_empty());

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::RadioIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::RadioIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-teal-500"),
            title: if is_edit {
                "Edit Radio Station".to_string()
            } else {
                "Add Radio Station".to_string()
            },
            subtitle: Some("Kind 31237 · Internet radio stream".to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(crate::route_paths::radio_home().into()),
            submit_label: if is_edit {
                "Save Station".to_string()
            } else {
                "Publish Station".to_string()
            },
            submitting_label: "Publishing…".to_string(),
            can_submit,
            is_submitting: *is_submitting.read(),
            on_submit: move |_| handle_submit(()),
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            form {
                class: "space-y-5",
                onsubmit: move |e| {
                    e.prevent_default();
                    handle_submit(());
                },
                ComposerCard {
                    title: Some("Station Identity".to_string()),
                    ComposerField { label: "Station Name".to_string(), required: true,
                        input {
                            id: "name",
                            r#type: "text",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            placeholder: "e.g., Nostr FM",
                            value: "{name}",
                            oninput: move |e| name.set(e.value()),
                        }
                    }
                    ComposerField { label: "Description".to_string(),
                        textarea {
                            id: "description",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 min-h-[100px] resize-y",
                            placeholder: "Describe your radio station...",
                            value: "{description}",
                            oninput: move |e| description.set(e.value()),
                        }
                    }
                    ComposerField { label: "Station Logo / Thumbnail".to_string(),
                        div { class: "space-y-2.5",
                            input {
                                id: "thumbnail",
                                r#type: "url",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "https://example.com/logo.png or upload below",
                                value: "{thumbnail_url}",
                                oninput: move |e| thumbnail_url.set(e.value()),
                            }
                            MediaUploader {
                                button_label: "Upload Logo to Blossom".to_string(),
                                accept: "image/*",
                                on_upload: move |url: String| thumbnail_url.set(url),
                            }
                        }
                    }
                    ComposerField { label: "Website".to_string(),
                        input {
                            id: "website",
                            r#type: "url",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            placeholder: "https://yourstation.com",
                            value: "{website}",
                            oninput: move |e| website.set(e.value()),
                        }
                    }
                }

                ComposerCard {
                    title: Some("Location & Discovery".to_string()),
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                        ComposerField { label: "Location".to_string(),
                            input {
                                id: "location",
                                r#type: "text",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "e.g., New York",
                                value: "{location}",
                                oninput: move |e| location.set(e.value()),
                            }
                        }
                        ComposerField { label: "Country Code".to_string(),
                            input {
                                id: "country",
                                r#type: "text",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "e.g., US",
                                maxlength: "2",
                                value: "{country_code}",
                                oninput: move |e| country_code.set(e.value().to_uppercase()),
                            }
                        }
                    }
                    ComposerField { label: "Genres".to_string(),
                        ComposerTagChips {
                            tags: genres,
                            placeholder: "rock, indie, jazz, electronic…".to_string(),
                            suggestions: vec![
                                "rock".to_string(),
                                "electronic".to_string(),
                                "jazz".to_string(),
                                "ambient".to_string(),
                                "news".to_string(),
                            ],
                        }
                    }
                    ComposerField { label: "Languages (comma-separated ISO codes)".to_string(),
                        input {
                            id: "languages",
                            r#type: "text",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            placeholder: "e.g., en, es",
                            value: "{languages}",
                            oninput: move |e| languages.set(e.value()),
                        }
                    }
                }

                ComposerCard {
                    title: Some("Audio Streams".to_string()),
                    description: Some("Add one or more HTTP/HTTPS stream URLs (MP3, AAC, OGG, or HLS).".to_string()),
                    header_right: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "px-3 py-1 rounded-full text-xs font-semibold bg-blue-500/12 text-blue-500 hover:bg-blue-500/20 transition cursor-pointer",
                            onclick: move |_| {
                                let mut current = streams.read().clone();
                                current.push(StreamEntry::default());
                                streams.set(current);
                            },
                            "+ Add Stream"
                        }
                    }),
                    div { class: "space-y-3",
                        for (idx , stream) in streams.read().iter().enumerate() {
                            div {
                                key: "{idx}",
                                class: "p-3.5 bg-muted/40 border border-border/70 rounded-xl space-y-3",
                                div { class: "flex gap-2",
                                    input {
                                        r#type: "url",
                                        class: "flex-1 px-3 py-2 bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 text-sm font-mono",
                                        placeholder: "https://stream.example.com/live.mp3",
                                        value: "{stream.url}",
                                        oninput: move |e| {
                                            let mut current = streams.read().clone();
                                            if let Some(s) = current.get_mut(idx) {
                                                s.url = e.value();
                                            }
                                            streams.set(current);
                                        },
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-2 text-xs font-medium bg-blue-500/12 text-blue-600 dark:text-blue-400 hover:bg-blue-500/20 rounded-xl transition cursor-pointer disabled:opacity-40 inline-flex items-center gap-1 shrink-0",
                                        disabled: !is_valid_http_url(stream.url.trim()),
                                        title: "Test stream in player",
                                        onclick: {
                                            let test_url = stream.url.clone();
                                            let test_name = name.read().clone();
                                            move |_| {
                                                let url = test_url.trim().to_string();
                                                if !is_valid_http_url(&url) {
                                                    return;
                                                }
                                                let preview_station = crate::utils::radio::RadioStation {
                                                    event_id: String::new(),
                                                    pubkey: String::new(),
                                                    d_tag: format!("preview-{idx}"),
                                                    coordinate: format!("31237:preview:stream-{idx}"),
                                                    naddr: None,
                                                    name: if test_name.trim().is_empty() {
                                                        "Stream Preview".to_string()
                                                    } else {
                                                        format!("{} (Preview)", test_name.trim())
                                                    },
                                                    description: None,
                                                    thumbnail: None,
                                                    website: None,
                                                    location: None,
                                                    country_code: None,
                                                    genres: Vec::new(),
                                                    languages: Vec::new(),
                                                    streams: vec![crate::utils::radio::RadioStream {
                                                        url,
                                                        format: crate::utils::radio::StreamFormat::Unknown,
                                                        quality: crate::utils::radio::StreamQuality::default(),
                                                        is_primary: true,
                                                    }],
                                                    created_at: crate::platform::timestamp::now_secs(),
                                                };
                                                crate::stores::music_player::play_radio_station(&preview_station, None);
                                            }
                                        },
                                        icons::PlayIcon { class: "w-3.5 h-3.5" }
                                        "Test"
                                    }
                                    if streams.read().len() > 1 {
                                        button {
                                            r#type: "button",
                                            class: "p-2 text-destructive hover:bg-destructive/10 rounded-xl transition cursor-pointer",
                                            onclick: move |_| {
                                                let mut current = streams.read().clone();
                                                current.remove(idx);
                                                streams.set(current);
                                            },
                                            icons::TrashIcon { class: "w-4 h-4" }
                                        }
                                    }
                                }
                                div { class: "flex flex-wrap gap-2.5 items-center",
                                    select {
                                        class: "px-2.5 py-1.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                        value: "{stream.format}",
                                        onchange: move |e| {
                                            let mut current = streams.read().clone();
                                            if let Some(s) = current.get_mut(idx) {
                                                s.format = e.value();
                                            }
                                            streams.set(current);
                                        },
                                        option { value: "", "Format" }
                                        option { value: "audio/mpeg", "MP3" }
                                        option { value: "audio/aac", "AAC" }
                                        option { value: "audio/ogg", "OGG" }
                                        option { value: "application/vnd.apple.mpegurl", "HLS" }
                                    }
                                    input {
                                        r#type: "number",
                                        class: "w-24 px-2.5 py-1.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                        placeholder: "kbps",
                                        value: "{stream.bitrate}",
                                        oninput: move |e| {
                                            let mut current = streams.read().clone();
                                            if let Some(s) = current.get_mut(idx) {
                                                s.bitrate = e.value();
                                            }
                                            streams.set(current);
                                        },
                                    }
                                    label { class: "flex items-center gap-1.5 text-sm cursor-pointer select-none",
                                        input {
                                            r#type: "checkbox",
                                            class: "w-4 h-4 accent-blue-500",
                                            checked: stream.is_primary,
                                            onchange: move |e| {
                                                let mut current = streams.read().clone();
                                                if e.checked() {
                                                    for (i, s) in current.iter_mut().enumerate() {
                                                        s.is_primary = i == idx;
                                                    }
                                                } else if let Some(s) = current.get_mut(idx) {
                                                    s.is_primary = false;
                                                }
                                                streams.set(current);
                                            },
                                        }
                                        "Primary"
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

/// Build the Kind 31237 `EventBuilder` + resolved `d` tag from form input.
///
/// Emits canonical WaveFunc interop shape:
/// - `content`: JSON `{"description": ..., "streams": [...]}` (indexed by
///   WaveFunc's Bleve NIP-50 search and validated by its content schema).
/// - `tags`: `d`, `name`, `description`, `thumbnail`, `website`, `location`,
///   `country` + `countryCode`, `c` (`genre`), `l` (languages), and `stream`
///   tags with `serde_json`-encoded quality metadata (bitrate in kbps, matching
///   live WaveFunc clients).
///
/// Pure helper — unit-testable without a signer or relay.
fn build_station_event_builder(
    form: StationFormData,
    existing_d_tag: Option<String>,
) -> std::result::Result<(EventBuilder, String), String> {
    let StationFormData {
        name,
        description,
        thumbnail,
        website,
        location,
        country_code,
        genres,
        languages,
        streams,
    } = form;

    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("Station name is required".to_string());
    }
    let description = description.trim().to_string();
    let thumbnail = thumbnail.trim().to_string();
    let website = website.trim().to_string();
    let location = location.trim().to_string();
    let country_upper = country_code.trim().to_uppercase();

    if !thumbnail.is_empty() && !is_valid_http_url(&thumbnail) {
        return Err("Thumbnail URL must start with http:// or https://".to_string());
    }
    if !website.is_empty() && !is_valid_http_url(&website) {
        return Err("Website URL must start with http:// or https://".to_string());
    }

    let d_tag = if let Some(ref existing) = existing_d_tag
        && !existing.trim().is_empty()
    {
        existing.trim().to_string()
    } else {
        let base = name
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == ' ')
            .collect::<String>()
            .replace(' ', "-");
        let timestamp_ms = crate::platform::timestamp::now_millis();
        let random_component = uuid::Uuid::new_v4()
            .to_string()
            .split('-')
            .next()
            .unwrap_or("")
            .to_string();
        format!("{}-{}-{}", base, timestamp_ms, random_component)
    };

    let mut tags: Vec<Tag> = vec![
        Tag::custom("d", vec![d_tag.clone()]),
        Tag::custom("name", vec![name.clone()]),
    ];
    if !description.is_empty() {
        tags.push(Tag::custom("description", vec![description.clone()]));
    }
    if !thumbnail.is_empty() {
        tags.push(Tag::custom("thumbnail", vec![thumbnail]));
    }
    if !website.is_empty() {
        tags.push(Tag::custom("website", vec![website]));
    }
    if !location.is_empty() {
        tags.push(Tag::custom("location", vec![location]));
    }
    if !country_upper.is_empty() {
        tags.push(Tag::custom(
            "c",
            vec![country_upper.clone(), "ISO 3166-1".to_string()],
        ));
        tags.push(Tag::custom("country", vec![country_upper.clone()]));
        tags.push(Tag::custom("countryCode", vec![country_upper]));
    }
    for genre in genres.split(',') {
        let genre = genre.trim().to_lowercase();
        if !genre.is_empty() {
            tags.push(Tag::custom("c", vec![genre, "genre".to_string()]));
        }
    }
    for lang in languages.split(',') {
        let lang = lang.trim().to_lowercase();
        if !lang.is_empty() {
            tags.push(Tag::custom("l", vec![lang]));
        }
    }

    let mut content_streams: Vec<serde_json::Value> = Vec::new();
    for stream in streams.iter() {
        let url = stream.url.trim();
        if url.is_empty() {
            continue;
        }
        if !is_valid_http_url(url) {
            return Err(format!("Invalid stream URL '{url}': must start with http:// or https://"));
        }
        let bitrate: u32 = crate::utils::radio::normalize_bitrate_kbps(
            stream.bitrate.trim().parse().unwrap_or(128),
        );
        let format_mime = if !stream.format.trim().is_empty() {
            stream.format.trim().to_string()
        } else {
            "audio/mpeg".to_string()
        };
        let codec = if !stream.codec.trim().is_empty() {
            stream.codec.trim().to_string()
        } else {
            match format_mime.as_str() {
                "audio/mpeg" => "mp3".to_string(),
                "audio/aac" => "aac".to_string(),
                "audio/ogg" => "vorbis".to_string(),
                "application/vnd.apple.mpegurl" => "aac".to_string(),
                _ => "mp3".to_string(),
            }
        };
        let sample_rate: u32 = stream
            .sample_rate
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|&sr| sr > 0)
            .unwrap_or(44100);
        let quality_obj = serde_json::json!({
            "bitrate": bitrate,
            "codec": codec,
            "sampleRate": sample_rate,
        });
        let quality_json = quality_obj.to_string();
        let mut stream_values = vec![url.to_string(), format_mime.clone(), quality_json];
        if stream.is_primary {
            stream_values.push("primary".to_string());
        }
        tags.push(Tag::custom("stream", stream_values));

        let mut stream_entry = serde_json::json!({
            "url": url,
            "format": format_mime,
            "quality": quality_obj,
        });
        if stream.is_primary
            && let Some(obj) = stream_entry.as_object_mut()
        {
            obj.insert("primary".to_string(), serde_json::Value::Bool(true));
        }
        content_streams.push(stream_entry);
    }

    if content_streams.is_empty() {
        return Err("At least one stream URL is required".to_string());
    }

    let content_json = serde_json::json!({
        "description": description,
        "streams": content_streams,
    })
    .to_string();

    let builder = EventBuilder::new(Kind::from(KIND_RADIO_STATION), content_json).tags(tags);
    Ok((builder, d_tag))
}

/// Publish a radio station event (Kind 31237) to both the user's write relays
/// and the dedicated radio relay (`wss://relay.wavefunc.live`).
async fn publish_station(
    form: StationFormData,
    existing_d_tag: Option<String>,
) -> std::result::Result<String, String> {
    let (event_builder, d_tag) = build_station_event_builder(form, existing_d_tag)?;
    let event = crate::stores::publish_queue::signing::sign_event_builder(event_builder)
        .await
        .map_err(|e| format!("Failed to sign: {}", e))?;
    let event_id = event.id.to_string();
    if let Some(client) = nostr_client::get_client() {
        crate::stores::relay::ensure_radio_relay_connected(&client).await;
    }
    let targets = crate::stores::relay::radio_publish_target_relays();
    let mut metadata = HashMap::new();
    metadata.insert(
        crate::stores::publish_queue::processor::ALLOW_WRITE_FALLBACK.to_string(),
        "1".to_string(),
    );
    crate::stores::publish_queue::enqueue_and_await(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("radio".to_string()),
        Some(targets),
        metadata,
    )
    .await?;
    crate::stores::audio::radio_cache::clear_all();
    let pubkey = nostr_client::get_cached_pubkey()?;
    let naddr = build_station_naddr(&pubkey.to_hex(), &d_tag)
        .ok_or_else(|| "Failed to encode naddr".to_string())?;
    log::info!("Published radio station: {} ({})", event_id, naddr);
    Ok(naddr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr_sdk::prelude::{FinalizeEvent, Keys};

    #[test]
    fn test_build_station_event_builder_wavefunc_parity_and_validation() {
        let form = StationFormData {
            name: "Nostr Jazz FM".to_string(),
            description: "24/7 smooth jazz".to_string(),
            thumbnail: "https://example.com/logo.png".to_string(),
            website: "https://example.com".to_string(),
            location: "Austin, TX".to_string(),
            country_code: "us".to_string(),
            genres: "Jazz, Ambient".to_string(),
            languages: "EN, ES".to_string(),
            streams: vec![StreamEntry {
                url: "https://stream.example.com/live.mp3".to_string(),
                format: "audio/mpeg".to_string(),
                bitrate: "192".to_string(),
                codec: r#"mp3"quoted"#.to_string(),
                sample_rate: "48000".to_string(),
                is_primary: true,
            }],
        };

        let (builder, d_tag) =
            build_station_event_builder(form, Some("custom-d-tag".to_string())).unwrap();
        assert_eq!(d_tag, "custom-d-tag");
        let keys = Keys::generate();
        let event = builder.finalize(&keys).unwrap();

        // Content JSON carries both description and streams for WaveFunc Bleve + Zod parity.
        let content: serde_json::Value = serde_json::from_str(&event.content).unwrap();
        assert_eq!(content["description"], "24/7 smooth jazz");
        assert_eq!(content["streams"][0]["url"], "https://stream.example.com/live.mp3");
        assert_eq!(content["streams"][0]["quality"]["bitrate"], 192);
        assert_eq!(content["streams"][0]["quality"]["codec"], r#"mp3"quoted"#);
        assert_eq!(content["streams"][0]["primary"], true);

        // Round-trip through RadioStation::from_event succeeds cleanly.
        let parsed = crate::utils::radio::RadioStation::from_event(&event).unwrap();
        assert_eq!(parsed.name, "Nostr Jazz FM");
        assert_eq!(parsed.description.as_deref(), Some("24/7 smooth jazz"));
        assert_eq!(parsed.country_code.as_deref(), Some("US"));
        assert_eq!(parsed.genres, vec!["jazz", "ambient"]);
        assert_eq!(parsed.languages, vec!["en", "es"]);
        assert_eq!(parsed.streams[0].bitrate(), Some(192));

        // Reject javascript: stream URLs.
        let bad_form = StationFormData {
            name: "Bad Station".to_string(),
            streams: vec![StreamEntry {
                url: "javascript:alert(1)".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(build_station_event_builder(bad_form, None).is_err());
    }
}
