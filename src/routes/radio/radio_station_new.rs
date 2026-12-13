use crate::components::icons;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::nostr_client;
use crate::utils::radio::fetch_station_by_naddr;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Coordinate, EventBuilder, Kind, Tag, ToBech32};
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
    let navigator = use_navigator();
    let is_logged_in = auth_store::get_pubkey().is_some();
    let mut name = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut thumbnail_url = use_signal(String::new);
    let mut website = use_signal(String::new);
    let mut location = use_signal(String::new);
    let mut country_code = use_signal(String::new);
    let mut genres = use_signal(String::new);
    let mut languages = use_signal(String::new);
    let mut streams = use_signal(|| vec![StreamEntry::default()]);
    let mut is_submitting = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut edit_d_tag = use_signal(|| None::<String>);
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
        calculate_multi_hash(&[
            &name.read(),
            &description.read(),
            &thumbnail_url.read(),
            &website.read(),
            &location.read(),
            &country_code.read(),
            &genres.read(),
            &languages.read(),
            &streams_repr,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);
    let is_edit = edit_naddr.is_some();
    use_effect(use_reactive((&edit_naddr,), move |(edit_naddr,)| {
        if let Some(naddr) = edit_naddr {
            let naddr = naddr.clone();
            spawn(async move {
                match fetch_station_by_naddr(&naddr).await {
                    Ok(station) => {
                        name.set(station.name.clone());
                        description.set(station.description.clone().unwrap_or_default());
                        thumbnail_url.set(station.thumbnail.clone().unwrap_or_default());
                        website.set(station.website.clone().unwrap_or_default());
                        location.set(station.location.clone().unwrap_or_default());
                        country_code.set(station.country_code.clone().unwrap_or_default());
                        genres.set(station.genres.join(", "));
                        languages.set(station.languages.join(", "));
                        edit_d_tag.set(Some(station.d_tag.clone()));
                        let entries: Vec<StreamEntry> = station.streams.iter().map(|s| {
                            let mime = match &s.format {
                                crate::utils::radio::StreamFormat::Hls => "application/vnd.apple.mpegurl",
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
        }).collect();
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
            });
        }
    }));
    if !is_logged_in {
        return rsx! {
            div { class: "min-h-screen flex items-center justify-center",
                div { class: "text-center space-y-4",
                    div { class: "w-16 h-16 rounded-full bg-muted flex items-center justify-center mx-auto",
                        icons::LockIcon { class: "w-5 h-5 text-muted-foreground" }
                    }
                    h1 { class: "text-xl font-bold", "Authentication Required" }
                    p { class: "text-muted-foreground", "Please log in to add a radio station" }
                    Link {
                        to: Route::RadioHome {},
                        class: "inline-block mt-4 px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                        "Back to Radio"
                    }
                }
            }
        };
    }
    let mut handle_submit = move |_| {
        if *is_submitting.read() {
            return;
        }
        let name_val = name.read().clone();
        let description_val = description.read().clone();
        let thumbnail_val = thumbnail_url.read().clone();
        let website_val = website.read().clone();
        let location_val = location.read().clone();
        let country_val = country_code.read().clone();
        let genres_val = genres.read().clone();
        let languages_val = languages.read().clone();
        let streams_val = streams.read().clone();
        if name_val.trim().is_empty() {
            error.set(Some("Station name is required".to_string()));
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
                    navigator.push(Route::RadioStation { naddr });
                }
                Err(e) => {
                    log::error!("Failed to publish radio station: {}", e);
                    error.set(Some(e));
                    is_submitting.set(false);
                }
            }
        });
    };
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-30 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "px-4 py-3 flex items-center gap-3",
                    Link {
                        to: Route::RadioHome {},
                        class: "p-2 hover:bg-muted rounded-lg transition",
                        icons::ArrowLeftIcon { class: "w-5 h-5" }
                    }
                    h1 { class: "text-lg font-bold", {if is_edit { "Edit Radio Station" } else { "Add Radio Station" }} }
                }
            }
            div { class: "p-4 max-w-xl mx-auto",
                if let Some(err) = error.read().as_ref() {
                    div { class: "mb-4 p-3 bg-destructive/10 border border-destructive/20 rounded-lg text-destructive text-sm",
                        "{err}"
                    }
                }
                form {
                    class: "space-y-6",
                    onsubmit: move |e| {
                        e.prevent_default();
                        handle_submit(());
                    },
                    div { class: "space-y-2",
                        label { class: "block text-sm font-medium", r#for: "name", "Station Name *" }
                        input {
                            id: "name",
                            r#type: "text",
                            class: "w-full px-3 py-2 bg-muted border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                            placeholder: "e.g., Nostr FM",
                            value: "{name}",
                            oninput: move |e| name.set(e.value()),
                        }
                    }
                    div { class: "space-y-2",
                        label {
                            class: "block text-sm font-medium",
                            r#for: "description",
                            "Description"
                        }
                        textarea {
                            id: "description",
                            class: "w-full px-3 py-2 bg-muted border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary min-h-[100px] resize-y",
                            placeholder: "Describe your radio station...",
                            value: "{description}",
                            oninput: move |e| description.set(e.value()),
                        }
                    }
                    div { class: "space-y-2",
                        label {
                            class: "block text-sm font-medium",
                            r#for: "thumbnail",
                            "Thumbnail URL"
                        }
                        input {
                            id: "thumbnail",
                            r#type: "url",
                            class: "w-full px-3 py-2 bg-muted border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                            placeholder: "https://example.com/logo.png",
                            value: "{thumbnail_url}",
                            oninput: move |e| thumbnail_url.set(e.value()),
                        }
                    }
                    div { class: "space-y-2",
                        label {
                            class: "block text-sm font-medium",
                            r#for: "website",
                            "Website"
                        }
                        input {
                            id: "website",
                            r#type: "url",
                            class: "w-full px-3 py-2 bg-muted border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                            placeholder: "https://yourstation.com",
                            value: "{website}",
                            oninput: move |e| website.set(e.value()),
                        }
                    }
                    div { class: "grid grid-cols-2 gap-4",
                        div { class: "space-y-2",
                            label {
                                class: "block text-sm font-medium",
                                r#for: "location",
                                "Location"
                            }
                            input {
                                id: "location",
                                r#type: "text",
                                class: "w-full px-3 py-2 bg-muted border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                                placeholder: "e.g., New York",
                                value: "{location}",
                                oninput: move |e| location.set(e.value()),
                            }
                        }
                        div { class: "space-y-2",
                            label {
                                class: "block text-sm font-medium",
                                r#for: "country",
                                "Country Code"
                            }
                            input {
                                id: "country",
                                r#type: "text",
                                class: "w-full px-3 py-2 bg-muted border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                                placeholder: "e.g., US",
                                maxlength: "2",
                                value: "{country_code}",
                                oninput: move |e| country_code.set(e.value().to_uppercase()),
                            }
                        }
                    }
                    div { class: "space-y-2",
                        label {
                            class: "block text-sm font-medium",
                            r#for: "genres",
                            "Genres (comma-separated)"
                        }
                        input {
                            id: "genres",
                            r#type: "text",
                            class: "w-full px-3 py-2 bg-muted border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                            placeholder: "e.g., rock, indie, alternative",
                            value: "{genres}",
                            oninput: move |e| genres.set(e.value()),
                        }
                    }
                    div { class: "space-y-2",
                        label {
                            class: "block text-sm font-medium",
                            r#for: "languages",
                            "Languages (comma-separated)"
                        }
                        input {
                            id: "languages",
                            r#type: "text",
                            class: "w-full px-3 py-2 bg-muted border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                            placeholder: "e.g., en, es",
                            value: "{languages}",
                            oninput: move |e| languages.set(e.value()),
                        }
                    }
                    div { class: "space-y-3",
                        div { class: "flex items-center justify-between",
                            label { class: "block text-sm font-medium", "Stream URLs *" }
                            button {
                                r#type: "button",
                                class: "text-sm text-primary hover:underline",
                                onclick: move |_| {
                                    let mut current = streams.read().clone();
                                    current.push(StreamEntry::default());
                                    streams.set(current);
                                },
                                "+ Add Stream"
                            }
                        }
                        for (idx , stream) in streams.read().iter().enumerate() {
                            div {
                                key: "{idx}",
                                class: "p-3 bg-muted/50 rounded-lg space-y-3",
                                div { class: "flex gap-2",
                                    input {
                                        r#type: "url",
                                        class: "flex-1 px-3 py-2 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary text-sm",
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
                                    if streams.read().len() > 1 {
                                        button {
                                            r#type: "button",
                                            class: "p-2 text-destructive hover:bg-destructive/10 rounded-lg transition",
                                            onclick: move |_| {
                                                let mut current = streams.read().clone();
                                                current.remove(idx);
                                                streams.set(current);
                                            },
                                            icons::TrashIcon { class: "w-4 h-4" }
                                        }
                                    }
                                }
                                div { class: "flex gap-2 items-center",
                                    select {
                                        class: "px-2 py-1.5 bg-background border border-border rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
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
                                        option { value: "application/vnd.apple.mpegurl",
                                            "HLS"
                                        }
                                    }
                                    input {
                                        r#type: "number",
                                        class: "w-20 px-2 py-1.5 bg-background border border-border rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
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
                                    label { class: "flex items-center gap-1.5 text-sm cursor-pointer",
                                        input {
                                            r#type: "checkbox",
                                            class: "w-4 h-4",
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
                    button {
                        r#type: "submit",
                        class: "w-full py-3 bg-primary text-primary-foreground rounded-lg font-medium hover:bg-primary/90 transition disabled:opacity-50 disabled:cursor-not-allowed",
                        disabled: *is_submitting.read(),
                        if *is_submitting.read() {
                            "Publishing..."
                        } else {
                            "Publish Station"
                        }
                    }
                }
            }
        }
    }
}
/// Publish a radio station event (Kind 31237)
/// Uses wavefunc-compatible tag format for interoperability
async fn publish_station(
    form: StationFormData,
    existing_d_tag: Option<String>,
) -> std::result::Result<String, String> {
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
    let d_tag = if let Some(ref existing) = existing_d_tag {
        existing.clone()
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
    if !description.trim().is_empty() {
        tags.push(Tag::custom("description",
            vec![description],
        ));
    }
    if !thumbnail.trim().is_empty() {
        tags.push(Tag::custom("thumbnail", vec![thumbnail]));
    }
    if !website.trim().is_empty() {
        tags.push(Tag::custom("website", vec![website]));
    }
    if !location.trim().is_empty() {
        tags.push(Tag::custom("location", vec![location]));
    }
    if !country_code.trim().is_empty() {
        tags.push(Tag::custom("country",
            vec![country_code.to_uppercase()],
        ));
    }
    for genre in genres.split(',') {
        let genre = genre.trim().to_lowercase();
        if !genre.is_empty() {
            tags.push(Tag::custom("c",
                vec![genre, "genre".to_string()],
            ));
        }
    }
    for lang in languages.split(',') {
        let lang = lang.trim().to_lowercase();
        if !lang.is_empty() {
            tags.push(Tag::custom("l", vec![lang]));
        }
    }
    for stream in streams.iter() {
        if stream.url.trim().is_empty() {
            continue;
        }
        let bitrate: u32 = stream.bitrate.parse().unwrap_or(128);
        let codec = if !stream.codec.is_empty() {
            stream.codec.clone()
        } else {
            match stream.format.as_str() {
                "audio/mpeg" => "mp3".to_string(),
                "audio/aac" => "aac".to_string(),
                "audio/ogg" => "vorbis".to_string(),
                "application/vnd.apple.mpegurl" => "aac".to_string(),
                _ => "mp3".to_string(),
            }
        };
        let sample_rate: u32 = stream.sample_rate.parse().unwrap_or(44100);
        let quality_json = format!(
            r#"{{"bitrate":{},"codec":"{}","sampleRate":{}}}"#,
            bitrate, codec, sample_rate,
        );
        let mut stream_values = vec![
            stream.url.trim().to_string(),
            if !stream.format.is_empty() {
                stream.format.clone()
            } else {
                "audio/mpeg".to_string()
            },
            quality_json,
        ];
        if stream.is_primary {
            stream_values.push("primary".to_string());
        }
        tags.push(Tag::custom("stream", stream_values));
    }
    let event_builder = EventBuilder::new(Kind::from(31237), "").tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(event_builder)
        .await
        .map_err(|e| format!("Failed to sign: {}", e))?;
    let event_id = event.id.to_string();
    if let Some(client) = nostr_client::get_client() {
        crate::stores::relay::ensure_radio_relay_connected(&client).await;
    }
    crate::stores::publish_queue::enqueue_and_await(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("radio".to_string()),
        None,
        std::collections::HashMap::new(),
    )
    .await?;
    let pubkey = nostr_client::get_cached_pubkey()?;
    let coordinate = Coordinate::new(Kind::from(31237), pubkey).identifier(d_tag);
    let naddr = coordinate
        .to_bech32()
        .map_err(|e| format!("Failed to encode naddr: {}", e))?;
    log::info!("Published radio station: {} ({})", event_id, naddr);
    Ok(naddr)
}
