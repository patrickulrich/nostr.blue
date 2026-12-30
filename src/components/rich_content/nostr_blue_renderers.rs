use crate::components::icons;
use crate::components::{PhotoCard, VoiceMessageCard};
use crate::hooks::use_fetch_event_by_id;
use crate::routes::Route;
use crate::services::wavlake;
use crate::stores::nostr_music::parse_playlist_event;
use crate::stores::profiles;
use crate::utils::nip52::{
    parse_availability_template, parse_calendar, parse_calendar_event, parse_calendar_rsvp,
};
use crate::utils::nip53::{parse_meeting_room_event, parse_meeting_space};
use crate::utils::nip58::parse_badge_definition;
use crate::utils::nip99::parse_product;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, PublicKey};

use super::minicards::{render_channel_minicard, render_playlist_minicard};

/// Generic loading skeleton for nostr.blue content cards
pub(super) fn nostr_blue_loading_skeleton() -> Element {
    rsx! {
        div { class: "flex items-center gap-3 p-4 bg-muted border border-border rounded-lg animate-pulse",
            div { class: "w-12 h-12 bg-muted-foreground/30 rounded-lg shrink-0" }
            div { class: "flex-1 min-w-0",
                div { class: "h-4 bg-muted-foreground/30 rounded w-3/4 mb-2" }
                div { class: "h-3 bg-muted-foreground/20 rounded w-1/2" }
            }
        }
    }
}

/// Generic error display for nostr.blue content
pub(super) fn nostr_blue_error(message: &str) -> Element {
    rsx! {
        div { class: "p-4 bg-destructive/10 text-destructive rounded-lg text-sm",
            "{message}"
        }
    }
}

/// Renders a nostr.blue livestream link via the coalesced coordinate resolver.
#[component]
pub(super) fn NostrBlueLiveStreamRenderer(id: String) -> Element {
    rsx! {
        crate::routes::video_live_split::LiveStreamCoordRendererLazy { address: id }
    }
}

/// Renders a nostr.blue video link
#[component]
pub(super) fn NostrBlueVideoRenderer(id: String) -> Element {
    let fetch = use_fetch_event_by_id(id, &[21, 22], "Video not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                crate::routes::video_live_split::VideoCardLazy { event: Box::new(ev.clone()) }
            }
        }
    }
}

/// Renders a nostr.blue photo link
#[component]
pub(super) fn NostrBluePhotoRenderer(id: String) -> Element {
    let fetch = use_fetch_event_by_id(id, &[20], "Photo not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                PhotoCard { event: ev.clone() }
            }
        }
    }
}

/// Renders a nostr.blue voice message link
#[component]
pub(super) fn NostrBlueVoiceRenderer(id: String) -> Element {
    let fetch = use_fetch_event_by_id(id, &[1222, 1244], "Voice message not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                VoiceMessageCard { event: ev.clone() }
            }
        }
    }
}

/// Renders a nostr.blue podcast show link
#[component]
pub(super) fn NostrBluePodcastShowRenderer(id: String) -> Element {
    let id_for_link = id.clone();
    let fetch = use_fetch_event_by_id(id, &[], "Podcast not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                {render_podcast_show_card(ev, &id_for_link)}
            }
        }
    }
}

fn render_podcast_show_card(event: &Event, naddr: &str) -> Element {
    #[cfg(feature = "podcasts")]
    {
        rsx! {
            crate::routes::audio_split::PodcastShowCardFromEventLazy {
                event: Box::new(event.clone()),
                naddr: naddr.to_string(),
            }
        }
    }
    #[cfg(not(feature = "podcasts"))]
    {
        let _ = event;
        rsx! {
            Link {
                to: Route::AddressViewer {
                    address: naddr.to_string(),
                },
                class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                icons::MusicIcon { class: "w-4 h-4" }
                "View Podcast"
            }
        }
    }
}

/// Renders a nostr.blue podcast episode link
#[component]
pub(super) fn NostrBluePodcastEpisodeRenderer(id: String) -> Element {
    let id_for_link = id.clone();
    let fetch = use_fetch_event_by_id(id, &[], "Episode not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                {render_podcast_episode_card(ev, &id_for_link)}
            }
        }
    }
}

fn render_podcast_episode_card(event: &Event, naddr: &str) -> Element {
    #[cfg(feature = "podcasts")]
    {
        rsx! {
            crate::routes::audio_split::PodcastEpisodeCardFromEventLazy {
                event: Box::new(event.clone()),
                naddr: naddr.to_string(),
            }
        }
    }
    #[cfg(not(feature = "podcasts"))]
    {
        let _ = event;
        rsx! {
            Link {
                to: Route::AddressViewer {
                    address: naddr.to_string(),
                },
                class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                icons::MusicIcon { class: "w-4 h-4" }
                "View Episode"
            }
        }
    }
}

/// Renders a nostr.blue RSS podcast episode link with playback
#[component]
pub(super) fn NostrBlueRssPodcastEpisodeRenderer(
    podcast_id: String,
    episode_id: String,
) -> Element {
    #[cfg(not(feature = "podcasts"))]
    {
        let href = format!(
            "https://podcastindex.org/podcast/{}",
            urlencoding::encode(&podcast_id)
        );
        let _ = episode_id;
        rsx! {
            div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
                a {
                    href: "{href}",
                    target: "_blank",
                    rel: "noopener noreferrer",
                    class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                    icons::MusicIcon { class: "w-4 h-4" }
                    "View Episode"
                }
            }
        }
    }
    #[cfg(feature = "podcasts")]
    {
        rsx! {
            crate::routes::audio_split::RssPodcastEpisodeEmbedLazy { podcast_id, episode_id }
        }
    }
}

/// Renders a nostr.blue RSS podcast show link
#[component]
pub(super) fn NostrBlueRssPodcastShowRenderer(podcast_id: String) -> Element {
    #[cfg(not(feature = "podcasts"))]
    {
        let href = format!(
            "https://podcastindex.org/podcast/{}",
            urlencoding::encode(&podcast_id)
        );
        rsx! {
            div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
                a {
                    href: "{href}",
                    target: "_blank",
                    rel: "noopener noreferrer",
                    class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                    icons::MusicIcon { class: "w-4 h-4" }
                    "View Podcast"
                }
            }
        }
    }
    #[cfg(feature = "podcasts")]
    {
        rsx! {
            crate::routes::audio_split::RssPodcastShowEmbedLazy { podcast_id }
        }
    }
}

/// Renders a nostr.blue music playlist link
#[component]
pub(super) fn NostrBlueMusicPlaylistRenderer(id: String) -> Element {
    let id_for_link = id.clone();
    let fetch = use_fetch_event_by_id(id, &[], "Playlist not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                if let Ok(playlist) = parse_playlist_event(ev) {
                    {render_playlist_minicard(&playlist, &id_for_link)}
                } else {
                    Link {
                        to: Route::MusicPlaylistDetail {
                            naddr: id_for_link.clone(),
                        },
                        class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                        icons::MusicIcon { class: "w-4 h-4" }
                        "View Playlist"
                    }
                }
            }
        }
    }
}

/// Renders a nostr.blue radio station link
#[component]
pub(super) fn NostrBlueRadioStationRenderer(id: String) -> Element {
    let id_for_link = id.clone();
    let fetch = use_fetch_event_by_id(id, &[], "Radio station not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                {render_radio_station_card(ev, &id_for_link)}
            }
        }
    }
}

fn render_radio_station_card(event: &Event, naddr: &str) -> Element {
    rsx! {
        crate::routes::audio_split::RadioCardFromEventLazy {
            event: Box::new(event.clone()),
            naddr: naddr.to_string(),
        }
    }
}

/// Renders a nostr.blue article link
#[component]
pub(super) fn NostrBlueArticleRenderer(id: String) -> Element {
    let fetch = use_fetch_event_by_id(id, &[], "Article not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                crate::routes::knowledge_base_split::ArticleCardLazy { event: Box::new(ev.clone()) }
            }
        }
    }
}

/// Renders a nostr.blue recipe link
#[component]
pub(super) fn NostrBlueRecipeRenderer(id: String) -> Element {
    let id_for_link = id.clone();
    let fetch = use_fetch_event_by_id(id, &[], "Recipe not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                crate::routes::extras_split::RecipeCardFromEventLazy {
                    event: Box::new(ev.clone()),
                    naddr: id_for_link.clone(),
                }
            }
        }
    }
}

/// Renders a nostr.blue note link
#[component]
pub(super) fn NostrBlueNoteRenderer(id: String) -> Element {
    let fetch = use_fetch_event_by_id(id, &[1, 6, 16], "Note not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                {render_note_minicard(ev, &ev.id.to_hex())}
            }
        }
    }
}

fn render_note_minicard(event: &Event, note_id: &str) -> Element {
    let content_preview = {
        let char_count = event.content.chars().count();
        if char_count > 200 {
            let truncated: String = event.content.chars().take(200).collect();
            format!("{}...", truncated)
        } else {
            event.content.clone()
        }
    };
    let author_pk = event.pubkey.to_hex();
    rsx! {
        Link {
            to: Route::AddressViewer {
                address: crate::utils::nips::nip19_urls::note_route_id_with_kind(note_id, Some(&author_pk), Some(event.kind)),
            },
            class: "block p-3 bg-card border border-border rounded-lg hover:bg-accent/50 transition",
            div { class: "text-sm text-foreground line-clamp-3 whitespace-pre-wrap",
                "{content_preview}"
            }
        }
    }
}

/// Renders a nostr.blue profile link
#[component]
pub(super) fn NostrBlueProfileRenderer(id: String) -> Element {
    let mut profile = use_signal(|| None::<profiles::Profile>);
    let mut loading = use_signal(|| true);
    let mut valid_pubkey_hex = use_signal(|| None::<String>);
    use_effect(move || {
        let id_clone = id.clone();
        spawn(async move {
            if let Ok(pubkey) = PublicKey::parse(&id_clone) {
                let hex = pubkey.to_hex();
                valid_pubkey_hex.set(Some(hex.clone()));
                if let Ok(fetched) = profiles::fetch_profile(hex).await {
                    profile.set(Some(fetched));
                }
            }
            loading.set(false);
        });
    });
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if *loading.read() {
                {nostr_blue_loading_skeleton()}
            } else {
                {
                    render_profile_minicard(
                        profile.read().as_ref(),
                        valid_pubkey_hex.read().as_deref(),
                    )
                }
            }
        }
    }
}

fn render_profile_minicard(
    profile: Option<&profiles::Profile>,
    valid_pubkey: Option<&str>,
) -> Element {
    let display_name = profile
        .map(|p| p.get_display_name())
        .unwrap_or_else(|| "Unknown".to_string());
    let picture = profile.and_then(|p| p.picture.clone());
    let about = profile.and_then(|p| p.about.clone());
    let avatar_initial = display_name.chars().next().unwrap_or('?');
    if let Some(pubkey) = valid_pubkey {
        rsx! {
            Link {
                to: Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::profile_route_id(pubkey),
                },
                class: "flex items-center gap-3 p-3 bg-card border border-border rounded-lg hover:bg-accent/50 transition",
                if let Some(ref pic) = picture.as_ref().filter(|u| is_valid_http_url(u)) {
                    img {
                        src: "{pic}",
                        class: "w-12 h-12 rounded-full object-cover shrink-0",
                    }
                } else {
                    div { class: "w-12 h-12 rounded-full bg-muted flex items-center justify-center shrink-0 text-lg font-medium",
                        "{avatar_initial}"
                    }
                }
                div { class: "flex-1 min-w-0",
                    div { class: "font-medium text-foreground truncate", "{display_name}" }
                    if let Some(ref bio) = about {
                        div { class: "text-sm text-muted-foreground line-clamp-1", "{bio}" }
                    }
                }
            }
        }
    } else {
        rsx! {
            div { class: "flex items-center gap-3 p-3 border border-border rounded-lg bg-muted/50",
                if let Some(ref pic) = picture.as_ref().filter(|u| is_valid_http_url(u)) {
                    img {
                        src: "{pic}",
                        class: "w-12 h-12 rounded-full object-cover shrink-0",
                    }
                } else {
                    div { class: "w-12 h-12 rounded-full bg-muted flex items-center justify-center shrink-0 text-lg font-medium",
                        "{avatar_initial}"
                    }
                }
                div { class: "flex-1 min-w-0",
                    div { class: "font-medium text-foreground truncate", "{display_name}" }
                    if let Some(ref bio) = about {
                        div { class: "text-sm text-muted-foreground line-clamp-1", "{bio}" }
                    }
                }
            }
        }
    }
}

/// Renders a nostr.blue calendar event / collection / RSVP / meeting link
#[component]
pub(super) fn NostrBlueCalendarEventRenderer(id: String) -> Element {
    let id_for_link = id.clone();
    let fetch = use_fetch_event_by_id(id, &[], "Event not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                match ev.kind.as_u16() {
                    31922 | 31923 => {
                        if parse_calendar_event(ev).is_ok() {
                            rsx! {
                                crate::routes::events_places_split::CalendarEventEmbedCardLazy {
                                    event: Box::new(ev.clone()),
                                    compact: false,
                                    show_rsvp_row: true,
                                    show_save: true,
                                }
                            }
                        } else {
                            rsx! {
                                Link {
                                    to: Route::AddressViewer { address: id_for_link.clone() },
                                    class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                                    "View Event"
                                }
                            }
                        }
                    }
                    31924 => {
                        if parse_calendar(ev).is_ok() {
                            rsx! {
                                crate::routes::events_places_split::CalendarCollectionCardLazy {
                                    event: Box::new(ev.clone()),
                                }
                            }
                        } else {
                            rsx! {
                                Link {
                                    to: Route::AddressViewer { address: id_for_link.clone() },
                                    class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg text-sm",
                                    "View Calendar"
                                }
                            }
                        }
                    }
                    31925 => {
                        if parse_calendar_rsvp(ev).is_ok() {
                            rsx! {
                                crate::routes::events_places_split::CalendarRsvpCardLazy {
                                    event: Box::new(ev.clone()),
                                }
                            }
                        } else {
                            rsx! {
                                Link {
                                    to: Route::AddressViewer { address: id_for_link.clone() },
                                    class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg text-sm",
                                    "View RSVP"
                                }
                            }
                        }
                    }
                    31926 => {
                        if parse_availability_template(ev).is_ok() {
                            rsx! {
                                crate::routes::events_places_split::AvailabilityEmbedCardLazy {
                                    event: Box::new(ev.clone()),
                                }
                            }
                        } else {
                            rsx! {
                                Link {
                                    to: Route::AddressViewer { address: id_for_link.clone() },
                                    class: "inline-flex items-center gap-2 px-3 py-2 bg-emerald-100 dark:bg-emerald-900/30 text-emerald-800 dark:text-emerald-200 rounded-lg text-sm",
                                    "Book Time"
                                }
                            }
                        }
                    }
                    30312 => {
                        if parse_meeting_space(ev).is_ok() {
                            rsx! {
                                crate::routes::events_places_split::MeetingSpaceEmbedCardLazy {
                                    event: Box::new(ev.clone()),
                                }
                            }
                        } else {
                            rsx! {
                                Link {
                                    to: Route::AddressViewer { address: id_for_link.clone() },
                                    class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg text-sm",
                                    "View Meeting Space"
                                }
                            }
                        }
                    }
                    30313 => {
                        if parse_meeting_room_event(ev).is_ok() {
                            rsx! {
                                crate::routes::events_places_split::MeetingRoomEmbedCardLazy {
                                    event: Box::new(ev.clone()),
                                }
                            }
                        } else {
                            rsx! {
                                Link {
                                    to: Route::AddressViewer { address: id_for_link.clone() },
                                    class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg text-sm",
                                    "View Meeting Room"
                                }
                            }
                        }
                    }
                    _ => rsx! {
                        Link {
                            to: Route::AddressViewer { address: id_for_link.clone() },
                            class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                            "View Event"
                        }
                    },
                }
            }
        }
    }
}

/// Renders a nostr.blue wiki link - dispatches to appropriate renderer based on id type
#[component]
pub(super) fn NostrBlueWikiRenderer(id: String) -> Element {
    if id.starts_with("naddr1") {
        rsx! {
            NostrBlueWikiNaddrRenderer { id }
        }
    } else {
        rsx! {
            NostrBlueWikiTopicRenderer { id }
        }
    }
}

/// Renders wiki topic links (simple d-tag identifier) - no hooks needed
#[component]
fn NostrBlueWikiTopicRenderer(id: String) -> Element {
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            Link {
                to: Route::WikiSlug {
                    slug: id.clone(),
                    prefer: None,
                },
                class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                "Wiki: {id}"
            }
        }
    }
}

/// Renders wiki naddr links with event fetching
#[component]
fn NostrBlueWikiNaddrRenderer(id: String) -> Element {
    let id_for_link = id.clone();
    let fetch = use_fetch_event_by_id(id, &[], "Wiki page not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                {render_wiki_card(ev, &id_for_link)}
            }
        }
    }
}

fn render_wiki_card(event: &Event, identifier: &str) -> Element {
    rsx! {
        crate::routes::knowledge_base_split::WikiCardCompactLazy {
            event: Box::new(event.clone()),
            identifier: identifier.to_string(),
        }
    }
}

/// Renders a nostr.blue protocol spec link (`/nips/<id>`)
#[component]
pub(super) fn NostrBlueNipRenderer(id: String) -> Element {
    let spec = crate::utils::nips_registry::registry::find(&id);
    let badge = spec
        .map(|s| s.badge())
        .unwrap_or_else(|| id.to_ascii_uppercase());
    let title = spec
        .map(|s| s.title.to_string())
        .unwrap_or_else(|| "Protocol Specification".to_string());
    let kinds = spec.and_then(|s| s.kinds);
    let target = if id.starts_with("naddr1") {
        Route::AddressViewer { address: id }
    } else {
        Route::NipDetail { nip_id: id }
    };
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            Link {
                to: target,
                class: "bg-card border border-border rounded-xl p-3.5 flex items-center gap-3 hover:bg-accent/50 transition",
                div { class: "w-10 h-10 rounded-lg bg-primary/12 text-primary flex items-center justify-center shrink-0",
                    crate::components::icons::FileTextIcon { class: "w-5 h-5" }
                }
                div { class: "flex-1 min-w-0",
                    p { class: "text-[11px] font-semibold uppercase tracking-wide text-primary font-mono", "{badge}" }
                    p { class: "font-semibold text-sm text-foreground truncate", "{title}" }
                    if let Some(k) = kinds {
                        p { class: "text-xs font-mono text-muted-foreground truncate", "Kinds: {k}" }
                    }
                }
            }
        }
    }
}

/// Renders a nostr.blue publication link
#[component]
pub(super) fn NostrBluePublicationRenderer(id: String) -> Element {
    let id_for_link = id.clone();
    let fetch = use_fetch_event_by_id(id, &[], "Publication not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                crate::routes::knowledge_base_split::PublicationCardCompactLazy {
                    event: Box::new(ev.clone()),
                    naddr: id_for_link.clone(),
                }
            }
        }
    }
}

/// Renders a nostr.blue pinboard link
#[component]
pub(super) fn NostrBluePinboardRenderer(id: String) -> Element {
    let id_for_link = id.clone();
    let fetch = use_fetch_event_by_id(id, &[], "Pinboard not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                crate::routes::extras_split::PinBoardCardFromEventLazy {
                    event: Box::new(ev.clone()),
                    naddr: id_for_link.clone(),
                }
            }
        }
    }
}

/// Renders a nostr.blue badge link
#[component]
pub(super) fn NostrBlueBadgeRenderer(id: String) -> Element {
    let id_for_link = id.clone();
    let fetch = use_fetch_event_by_id(id, &[], "Badge not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                {render_badge_card(ev, &id_for_link)}
            }
        }
    }
}

fn render_badge_card(event: &Event, naddr: &str) -> Element {
    if let Ok(badge) = parse_badge_definition(event) {
        let name = badge.name.clone().unwrap_or_else(|| "Badge".to_string());
        let desc = badge.description.clone();
        let image = badge.image.clone();
        let thumb = badge.thumb.clone();
        rsx! {
            Link {
                to: Route::BadgeDetail {
                    naddr: naddr.to_string(),
                },
                class: "flex items-center gap-3 p-3 bg-card border border-border rounded-lg hover:bg-accent/50 transition",
                if let Some(img_url) = image {
                    img {
                        src: "{img_url}",
                        class: "w-12 h-12 rounded-lg object-cover shrink-0",
                    }
                } else if let Some(thumb_url) = thumb {
                    img {
                        src: "{thumb_url}",
                        class: "w-12 h-12 rounded-lg object-cover shrink-0",
                    }
                } else {
                    div { class: "w-12 h-12 rounded-lg bg-muted flex items-center justify-center shrink-0",
                        "🏆"
                    }
                }
                div { class: "flex-1 min-w-0",
                    div { class: "font-medium text-foreground truncate", "{name}" }
                    if let Some(description) = desc {
                        div { class: "text-sm text-muted-foreground line-clamp-1", "{description}" }
                    }
                }
            }
        }
    } else {
        rsx! {
            Link {
                to: Route::BadgeDetail {
                    naddr: naddr.to_string(),
                },
                class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                "View Badge"
            }
        }
    }
}

/// Renders a nostr.blue product link
#[component]
pub(super) fn NostrBlueProductRenderer(id: String) -> Element {
    let id_for_link = id.clone();
    let fetch = use_fetch_event_by_id(id, &[], "Product not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                {render_product_card(ev, &id_for_link)}
            }
        }
    }
}

fn render_product_card(event: &Event, naddr: &str) -> Element {
    #[cfg(feature = "marketplace")]
    let dest = Route::ShopProductDetail {
        naddr: naddr.to_string(),
    };
    #[cfg(not(feature = "marketplace"))]
    let dest = Route::AddressViewer {
        address: naddr.to_string(),
    };
    if let Ok(product) = parse_product(event) {
        let title = product.title.clone();
        let image_url = product.images.first().map(|img| img.url.clone());
        let price_display = product.price.display();
        let status = product.listing_status();
        rsx! {
            Link {
                to: dest,
                class: "flex items-center gap-3 p-3 bg-card border border-border rounded-xl hover:bg-accent/50 transition",
                if let Some(img_url) = image_url {
                    img {
                        src: "{img_url}",
                        alt: "{title}",
                        class: "w-16 h-16 rounded-lg object-cover shrink-0",
                    }
                } else {
                    div { class: "w-16 h-16 rounded-lg bg-muted flex items-center justify-center shrink-0 text-muted-foreground",
                        crate::components::icons::ShoppingBagIcon { class: "w-6 h-6" }
                    }
                }
                div { class: "flex-1 min-w-0 space-y-0.5",
                    div { class: "flex items-center gap-1.5",
                        div { class: "font-medium text-foreground truncate", "{title}" }
                        if let Some(lbl) = status.badge_label() {
                            span { class: "px-1.5 py-0.5 rounded text-[10px] font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300 shrink-0",
                                "{lbl}"
                            }
                        }
                    }
                    div { class: "text-sm font-semibold text-primary tabular-nums",
                        "{price_display}"
                    }
                }
            }
        }
    } else {
        rsx! {
            Link {
                to: dest,
                class: "inline-flex items-center gap-2 px-3 py-2 bg-primary/10 text-primary rounded-lg hover:bg-primary/15 transition text-sm font-medium",
                "View Product"
            }
        }
    }
}

/// Renders a nostr.blue code repo link
#[component]
pub(super) fn NostrBlueCodeRepoRenderer(id: String) -> Element {
    #[cfg(not(feature = "code_hosting"))]
    {
        return rsx! {
            div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
                Link {
                    to: Route::AddressViewer { address: id },
                    class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                    "View Repository"
                }
            }
        };
    }
    #[cfg(feature = "code_hosting")]
    {
        let id_for_link = id.clone();
        let fetch = use_fetch_event_by_id(id, &[], "Repository not found");
        rsx! {
            div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
                if fetch.is_loading() {
                    {nostr_blue_loading_skeleton()}
                } else if let Some(err) = fetch.error().as_ref() {
                    {nostr_blue_error(err)}
                } else if let Some(ev) = fetch.event().as_ref() {
                    crate::routes::code_split::CodeRepoCardCompactLazy {
                        event: Box::new(ev.clone()),
                        fallback_naddr: Some(id_for_link.clone()),
                    }
                }
            }
        }
    }
}

/// Renders a nostr.blue community link hydrated into a rich `CommunityEmbedCard`.
#[component]
pub(super) fn NostrBlueCommunityRenderer(id: String) -> Element {
    rsx! {
        crate::routes::social_spaces_split::CommunityEmbedByNaddrLazy { naddr: id }
    }
}

/// Renders a nostr.blue channel (NIP-28) link as a card
#[component]
pub(super) fn NostrBlueChannelRenderer(id: String) -> Element {
    let fetch = use_fetch_event_by_id(id.clone(), &[40], "Channel not found");
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            if fetch.is_loading() {
                {nostr_blue_loading_skeleton()}
            } else if let Some(err) = fetch.error().as_ref() {
                {nostr_blue_error(err)}
            } else if let Some(ev) = fetch.event().as_ref() {
                {render_channel_minicard(ev, &ev.id.to_hex())}
            }
        }
    }
}

fn is_nostr_pubkey(id: &str) -> bool {
    id.len() == 64 && id.chars().all(|c| c.is_ascii_hexdigit())
}

fn render_music_error_card(err: &str, label: &str, route: Route) -> Element {
    rsx! {
        div { class: "my-2 p-3 border border-border rounded-lg bg-card",
            p { class: "text-sm text-muted-foreground mb-2", "{err}" }
            Link {
                to: route,
                class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                icons::MusicIcon { class: "w-4 h-4" }
                "View {label}"
            }
        }
    }
}

#[component]
pub(super) fn NostrBlueRssMusicAlbumRenderer(feed_id: String) -> Element {
    rsx! {
        crate::routes::audio_split::RssMusicAlbumEmbedLazy { feed_id }
    }
}

#[component]
pub(super) fn NostrBlueTrackRenderer(track_id: String) -> Element {
    rsx! {
        crate::routes::audio_split::MusicTrackEmbedLazy { track_id }
    }
}

#[component]
pub(super) fn NostrBlueAlbumRenderer(album_id: String) -> Element {
    rsx! {
        crate::routes::audio_split::MusicAlbumEmbedLazy { album_id }
    }
}

#[allow(clippy::type_complexity)]
#[component]
pub(super) fn NostrBlueArtistRenderer(artist_id: String) -> Element {
    let artist_id_for_link = artist_id.clone();
    let is_pubkey = is_nostr_pubkey(&artist_id);
    let resource: Resource<Result<(String, Option<String>, Option<usize>), String>> =
        use_resource(move || {
            let id = artist_id.clone();
            let is_pk = is_pubkey;
            async move {
                if is_pk {
                    let profile = profiles::fetch_profile(id.clone())
                        .await
                        .map_err(|e| e.to_string())?;
                    let name = profile
                        .display_name
                        .or(profile.name)
                        .unwrap_or_else(|| id.clone());
                    Ok((name, profile.picture, None))
                } else {
                    let artist = wavlake::get_artist(&id).await?;
                    let image = artist.artist_art_url.clone();
                    Ok((artist.name, image, Some(artist.albums.len())))
                }
            }
        });
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            match resource.read_unchecked().as_ref() {
                None => nostr_blue_loading_skeleton(),
                Some(Err(err)) => render_music_error_card(
                    err,
                    "Artist",
                    Route::MusicArtist { artist_id: artist_id_for_link },
                ),
                Some(Ok((name, image, album_count))) => {
                    let name_clone = name.clone();
                    let image_clone = image.clone();
                    let subtitle = match album_count {
                        Some(c) => format!("{} {}", c, if *c == 1 { "album" } else { "albums" }),
                        None => "Nostr Artist".to_string(),
                    };
                    let link = Route::MusicArtist { artist_id: artist_id_for_link.clone() };
                    rsx! {
                        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
                            Link {
                                to: link,
                                class: "flex items-center gap-3 p-3 border border-border rounded-lg bg-card hover:bg-accent/10 transition",
                                div { class: "w-12 h-12 rounded-full bg-muted shrink-0 overflow-hidden",
                                    if let Some(ref img) = image_clone {
                                        img {
                                            src: "{img}",
                                            alt: "{name_clone}",
                                            class: "w-full h-full object-cover",
                                            loading: "lazy",
                                        }
                                    } else {
                                        div { class: "w-full h-full flex items-center justify-center",
                                            icons::UserIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
                                        }
                                    }
                                }
                                div { class: "flex-1 min-w-0",
                                    p { class: "font-medium text-sm truncate", "{name_clone}" }
                                    p { class: "text-xs text-muted-foreground", "{subtitle}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Renders an in-note nostr.blue `/maps` or `/map` link as an internal map card.
#[component]
pub(super) fn NostrBlueMapRenderer(query: String) -> Element {
    let route = if query.is_empty() {
        Route::Maps {
            query: crate::routes::MapQuery::default(),
        }
    } else if let Ok(Route::Maps { query: parsed }) = format!("/maps?{query}").parse::<Route>() {
        Route::Maps { query: parsed }
    } else {
        Route::Maps {
            query: <crate::routes::MapQuery as dioxus::router::FromQuery>::from_query(&query),
        }
    };
    let (title, subtitle) = match &route {
        Route::Maps { query: q } => {
            let title = q
                .label
                .clone()
                .or_else(|| q.q.clone())
                .or_else(|| q.g.as_ref().map(|g| format!("Location {g}")))
                .unwrap_or_else(|| "Map location".to_string());
            let subtitle = if let Some(pt) = q.point {
                format!("{:.4}, {:.4}", pt.lat, pt.lon)
            } else if let Some(ref g) = q.g {
                format!("Geohash {g}")
            } else if let Some(ref layers) = q.layer {
                format!("{} layer(s)", layers.len())
            } else {
                "Interactive map".to_string()
            };
            (title, subtitle)
        }
        _ => ("Map location".to_string(), "Interactive map".to_string()),
    };
    rsx! {
        div { class: "my-2", onclick: move |e: MouseEvent| e.stop_propagation(),
            Link {
                to: route,
                class: "flex items-center gap-3 p-3 border border-border rounded-lg bg-card hover:bg-accent/10 transition max-w-sm",
                div { class: "w-10 h-10 rounded-lg bg-primary/10 text-primary shrink-0 flex items-center justify-center",
                    icons::MapPinIcon { class: "w-5 h-5" }
                }
                div { class: "flex-1 min-w-0",
                    p { class: "font-medium text-sm truncate", "{title}" }
                    p { class: "text-xs text-muted-foreground truncate", "{subtitle}" }
                    span { class: "text-xs text-primary", "Open in Maps →" }
                }
            }
        }
    }
}
