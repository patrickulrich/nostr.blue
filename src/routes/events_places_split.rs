//! Events, Calendar, Maps, Places & DeFlock vertical route wrappers and coarse `wasm-split` boundary.
//!
//! All `/maps`, `/events`, `/calendar/*`, `/places/*`, `/deflock` routes,
//! calendar/place address viewers, `GuideBody`, and `MiniMap` dispatch through
//! a single `EVENTS_PLACES_LOADER` split module (`module = "events_places"`).

use std::sync::Once;

use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostrblue_core::lifecycle;
use nostrblue_core::stores::memory_trim::TrimLevel;
use nostrblue_protocol::places::Point;

use crate::components::lazy_vertical::LazyVerticalBoundary;
use crate::routes::MapQuery;

static EVENTS_PLACES_CHUNK_INIT: Once = Once::new();

fn ensure_events_places_chunk_initialized() {
    EVENTS_PLACES_CHUNK_INIT.call_once(|| {
        nostrblue_events_places::init();
        nostrblue_events_places::stores::downloads::maps::init_map_packs();
        nostrblue_platform::map::register_offline_pack_resolver(
            nostrblue_events_places::stores::downloads::maps::resolve_pack_url,
        );
        lifecycle::register_vertical_signal_reset_hook(|| {
            nostrblue_events_places::stores::calendar_store::clear_caches();
            nostrblue_events_places::stores::trip_companion_store::clear_trip_companion_state();
        });
        lifecycle::register_calendar_reminders_tick_hook(|| {
            Box::pin(nostrblue_events_places::stores::calendar_store::tick_background_reminders())
        });
        lifecycle::register_vertical_trim_hook(|level| match level {
            TrimLevel::Moderate => {
                #[cfg(feature = "places")]
                {
                    nostrblue_events_places::stores::places_store::trim_places_caches(1_000);
                    nostrblue_events_places::stores::deflock_store::trim_deflock_caches(2_500);
                }
            }
            TrimLevel::Critical => {
                #[cfg(feature = "places")]
                {
                    nostrblue_events_places::services::places_directory::clear_cache();
                    nostrblue_events_places::stores::places_store::trim_places_caches(250);
                    nostrblue_events_places::stores::deflock_store::trim_deflock_caches(500);
                }
            }
        });
    });
}

#[cfg(test)]
pub fn ensure_events_places_chunk_initialized_for_test() {
    ensure_events_places_chunk_initialized();
}

#[derive(Clone, PartialEq)]
pub enum EventsPlacesChunkArgs {
    EnsureInit,
    Maps { query: MapQuery },
    Events,
    Calendar,
    CalendarEventDetail { naddr: String, from: Option<String> },
    CalendarEventNew {
        edit_naddr: Option<String>,
        g: Option<String>,
        date: Option<String>,
        time: Option<String>,
        duplicate: Option<String>,
    },
    #[cfg(feature = "places")]
    PlacesHome,
    #[cfg(feature = "places")]
    OsmPlace { osm_type: String, osm_id: u64 },
    #[cfg(feature = "places")]
    PlaceGuide { naddr: String },
    #[cfg(feature = "places")]
    PlacesMap,
    #[cfg(feature = "places")]
    DeflockHome,
    AvailabilityViewer { naddr: String },
    CalendarCollectionViewer { naddr: String },
    CalendarEventViewer { naddr: String, from: Option<String> },
    #[cfg(feature = "places")]
    PlaceViewer { naddr: String },
    #[cfg(feature = "places")]
    GuideBody { naddr: String, event: Option<Box<NostrEvent>> },
    MiniMap {
        point: Point,
        label: String,
        query: Option<MapQuery>,
    },
    CalendarEventEmbed {
        event: Box<NostrEvent>,
        compact: bool,
        show_rsvp_row: bool,
        show_save: bool,
    },
    CalendarCollectionEmbed {
        event: Box<NostrEvent>,
    },
    CalendarRsvpEmbed {
        event: Box<NostrEvent>,
    },
    AvailabilityEmbed {
        event: Box<NostrEvent>,
    },
    MeetingSpaceEmbed {
        event: Box<NostrEvent>,
    },
    MeetingRoomEmbed {
        event: Box<NostrEvent>,
    },
}

fn render_events_places_chunk(args: EventsPlacesChunkArgs) -> Element {
    ensure_events_places_chunk_initialized();
    match args {
        EventsPlacesChunkArgs::EnsureInit => rsx! {},
        EventsPlacesChunkArgs::Maps { query } => {
            rsx! { nostrblue_events_places::routes::maps::Maps { query } }
        }
        EventsPlacesChunkArgs::Events => rsx! { nostrblue_events_places::routes::events::Events {} },
        EventsPlacesChunkArgs::Calendar => {
            rsx! { nostrblue_events_places::routes::events::Calendar {} }
        }
        EventsPlacesChunkArgs::CalendarEventDetail { naddr, from } => {
            rsx! { nostrblue_events_places::routes::events::CalendarEventDetail { naddr, from } }
        }
        EventsPlacesChunkArgs::CalendarEventNew {
            edit_naddr,
            g,
            date,
            time,
            duplicate,
        } => {
            rsx! {
                nostrblue_events_places::routes::events::CalendarEventNew {
                    edit_naddr,
                    g,
                    date,
                    time,
                    duplicate,
                }
            }
        }
        #[cfg(feature = "places")]
        EventsPlacesChunkArgs::PlacesHome => {
            rsx! { nostrblue_events_places::routes::places::PlacesHome {} }
        }
        #[cfg(feature = "places")]
        EventsPlacesChunkArgs::OsmPlace { osm_type, osm_id } => {
            rsx! { nostrblue_events_places::routes::places::OsmPlace { osm_type, osm_id } }
        }
        #[cfg(feature = "places")]
        EventsPlacesChunkArgs::PlaceGuide { naddr } => {
            rsx! { nostrblue_events_places::routes::places::PlaceGuide { naddr } }
        }
        #[cfg(feature = "places")]
        EventsPlacesChunkArgs::PlacesMap => {
            rsx! { nostrblue_events_places::routes::places::PlacesMap {} }
        }
        #[cfg(feature = "places")]
        EventsPlacesChunkArgs::DeflockHome => {
            rsx! { nostrblue_events_places::routes::deflock::DeflockHome {} }
        }
        EventsPlacesChunkArgs::AvailabilityViewer { naddr } => {
            rsx! { nostrblue_events_places::components::viewers::availability_viewer::AvailabilityViewer { naddr } }
        }
        EventsPlacesChunkArgs::CalendarCollectionViewer { naddr } => {
            rsx! { nostrblue_events_places::components::viewers::calendar_collection_viewer::CalendarCollectionViewer { naddr } }
        }
        EventsPlacesChunkArgs::CalendarEventViewer { naddr, from } => {
            rsx! { nostrblue_events_places::components::viewers::calendar_event_viewer::CalendarEventViewer { naddr, from } }
        }
        #[cfg(feature = "places")]
        EventsPlacesChunkArgs::PlaceViewer { naddr } => {
            rsx! { nostrblue_events_places::components::viewers::place_viewer::PlaceViewer { naddr } }
        }
        #[cfg(feature = "places")]
        EventsPlacesChunkArgs::GuideBody { naddr, event } => {
            rsx! { nostrblue_events_places::routes::places::guides::GuideBody { naddr, event: event.map(|e| *e) } }
        }
        EventsPlacesChunkArgs::MiniMap {
            point,
            label,
            query,
        } => {
            rsx! { nostrblue_events_places::components::map::MiniMap { point, label, query } }
        }
        EventsPlacesChunkArgs::CalendarEventEmbed {
            event,
            compact,
            show_rsvp_row,
            show_save,
        } => {
            if let Ok(cal_event) = crate::utils::nip52::parse_calendar_event(&event) {
                rsx! {
                    nostrblue_events_places::components::calendar::CalendarEventEmbedCard {
                        event: cal_event,
                        compact,
                        show_rsvp_row,
                        show_save,
                    }
                }
            } else {
                rsx! {}
            }
        }
        EventsPlacesChunkArgs::CalendarCollectionEmbed { event } => {
            if let Ok(calendar) = crate::utils::nip52::parse_calendar(&event) {
                rsx! {
                    nostrblue_events_places::components::calendar::CalendarCollectionCard {
                        calendar,
                    }
                }
            } else {
                rsx! {}
            }
        }
        EventsPlacesChunkArgs::CalendarRsvpEmbed { event } => {
            if let Ok(rsvp) = crate::utils::nip52::parse_calendar_rsvp(&event) {
                rsx! {
                    nostrblue_events_places::components::calendar::CalendarRsvpCard { rsvp }
                }
            } else {
                rsx! {}
            }
        }
        EventsPlacesChunkArgs::AvailabilityEmbed { event } => {
            if let Ok(template) = crate::utils::nip52::parse_availability_template(&event) {
                rsx! {
                    nostrblue_events_places::components::calendar::AvailabilityEmbedCard {
                        template,
                    }
                }
            } else {
                rsx! {}
            }
        }
        EventsPlacesChunkArgs::MeetingSpaceEmbed { event } => {
            if let Ok(space) = crate::utils::nip53::parse_meeting_space(&event) {
                rsx! {
                    nostrblue_events_places::components::calendar::MeetingEmbedCard {
                        live: crate::utils::nip53::LiveActivityEvent::Space(space),
                    }
                }
            } else {
                rsx! {}
            }
        }
        EventsPlacesChunkArgs::MeetingRoomEmbed { event } => {
            if let Ok(room) = crate::utils::nip53::parse_meeting_room_event(&event) {
                rsx! {
                    nostrblue_events_places::components::calendar::MeetingEmbedCard {
                        live: crate::utils::nip53::LiveActivityEvent::Meeting(room),
                    }
                }
            } else {
                rsx! {}
            }
        }
    }
}

crate::define_vertical_loader!(
    pub static EVENTS_PLACES_LOADER: EventsPlacesChunkArgs,
    module = "events_places",
    entry = render_events_places_chunk
);

/// Ensure the `events_places` split chunk is loaded and has registered the
/// background calendar-reminders hook without statically importing
/// `nostrblue_events_places` into `main.wasm`.
pub async fn ensure_events_places_loaded() -> bool {
    if !EVENTS_PLACES_LOADER.load().await {
        return false;
    }
    let _ = EVENTS_PLACES_LOADER.try_call(EventsPlacesChunkArgs::EnsureInit);
    true
}

#[component]
pub fn Maps(query: MapQuery) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::Maps { query }, label: "Maps".to_string() } }
}
#[component]
pub fn Events() -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::Events, label: "Events".to_string() } }
}
#[component]
pub fn Calendar() -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::Calendar, label: "Calendar".to_string() } }
}
#[component]
pub fn CalendarEventDetail(naddr: String, from: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::CalendarEventDetail { naddr, from }, label: "Calendar Event".to_string() } }
}
#[component]
pub fn CalendarEventNew(
    edit_naddr: Option<String>,
    g: Option<String>,
    date: Option<String>,
    time: Option<String>,
    duplicate: Option<String>,
) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::CalendarEventNew { edit_naddr, g, date, time, duplicate }, label: "New Event".to_string() } }
}
#[cfg(feature = "places")]
#[component]
pub fn PlacesHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::PlacesHome, label: "Places".to_string() } }
}
#[cfg(feature = "places")]
#[component]
pub fn OsmPlace(osm_type: String, osm_id: u64) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::OsmPlace { osm_type, osm_id }, label: "Place".to_string() } }
}
#[cfg(feature = "places")]
#[component]
pub fn PlaceGuide(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::PlaceGuide { naddr }, label: "Place Guide".to_string() } }
}
#[cfg(feature = "places")]
#[component]
pub fn PlacesMap() -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::PlacesMap, label: "Places Map".to_string() } }
}
#[cfg(feature = "places")]
#[component]
pub fn DeflockHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::DeflockHome, label: "DeFlock".to_string() } }
}
#[component]
pub fn AvailabilityViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::AvailabilityViewer { naddr }, label: "Availability".to_string() } }
}
#[component]
pub fn CalendarCollectionViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::CalendarCollectionViewer { naddr }, label: "Calendar".to_string() } }
}
#[component]
pub fn CalendarEventViewerLazy(naddr: String, from: Option<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::CalendarEventViewer { naddr, from }, label: "Calendar Event".to_string() } }
}
#[cfg(feature = "places")]
#[component]
pub fn PlaceViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::PlaceViewer { naddr }, label: "Place".to_string() } }
}
#[cfg(feature = "places")]
#[component]
pub fn GuideBodyLazy(naddr: String, event: Option<Box<NostrEvent>>) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::GuideBody { naddr, event }, label: "Place Guide".to_string(), compact: true } }
}
#[component]
pub fn MiniMapLazy(point: Point, label: String, query: Option<MapQuery>) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::MiniMap { point, label, query }, label: "Map".to_string(), compact: true } }
}
#[component]
pub fn CalendarEventEmbedCardLazy(
    event: Box<NostrEvent>,
    #[props(default = false)] compact: bool,
    #[props(default = true)] show_rsvp_row: bool,
    #[props(default = true)] show_save: bool,
) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: EVENTS_PLACES_LOADER,
            args: EventsPlacesChunkArgs::CalendarEventEmbed {
                event,
                compact,
                show_rsvp_row,
                show_save,
            },
            label: "Calendar Event".to_string(),
            compact: true,
        }
    }
}
#[component]
pub fn CalendarCollectionCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::CalendarCollectionEmbed { event }, label: "Calendar".to_string(), compact: true } }
}
#[component]
pub fn CalendarRsvpCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::CalendarRsvpEmbed { event }, label: "RSVP".to_string(), compact: true } }
}
#[component]
pub fn AvailabilityEmbedCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::AvailabilityEmbed { event }, label: "Availability".to_string(), compact: true } }
}
#[component]
pub fn MeetingSpaceEmbedCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::MeetingSpaceEmbed { event }, label: "Meeting Space".to_string(), compact: true } }
}
#[component]
pub fn MeetingRoomEmbedCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! { LazyVerticalBoundary { loader: EVENTS_PLACES_LOADER, args: EventsPlacesChunkArgs::MeetingRoomEmbed { event }, label: "Meeting Room".to_string(), compact: true } }
}
