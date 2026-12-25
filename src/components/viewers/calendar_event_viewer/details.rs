//! Location/Map, Meeting Join, Room Presence, About Markdown, Hashtags, and
//! Organizer/Participants cards for [`super::CalendarEventViewer`].

use crate::components::icons::{ExternalLinkIcon, MapPinOutlineAltIcon, VideoCameraAltIcon};
use crate::components::map::{ExternalNavMenu, MiniMap};
use crate::components::{AuthorHeader, UserAvatar};
use crate::routes::{MapQuery, Route};
use crate::stores::calendar_store::{CalendarEvent, UnifiedEvent};
use crate::stores::profiles;
use crate::utils::nip52::is_online_location;
use crate::utils::nip53::RoomPresence;
use crate::utils::truncate_pubkey;
use crate::utils::validation::safe_external_href;
use dioxus::prelude::*;
use nostrblue_protocol::places::Point;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LinkedPlaceInfo {
    pub(super) name: String,
    pub(super) formatted_address: Option<String>,
    pub(super) naddr: String,
}

#[component]
pub(super) fn LocationAndAboutSection(
    evt: UnifiedEvent,
    cal_event_opt: Option<CalendarEvent>,
    map_point: Option<Point>,
    linked_place: Option<LinkedPlaceInfo>,
    parent_space_url: ReadSignal<Option<String>>,
    room_presence: ReadSignal<Vec<RoomPresence>>,
    org_name: String,
    org_pic: Option<String>,
) -> Element {
    rsx! {
        // Venue, Locations, Linked Place, & Unified Map Card
        if !evt.locations().is_empty() || evt.venue_name().is_some() || map_point.is_some() {
            div { class: "rounded-xl border border-border bg-card p-4 space-y-3",
                h2 { class: "text-sm font-semibold text-foreground", "Location" }
                if let Some(venue) = evt.venue_name() {
                    p { class: "text-sm font-semibold text-foreground", "{venue}" }
                }
                if let Some(ref cal) = cal_event_opt {
                    if let Some(ref hint) = cal.location_clarification {
                        p { class: "text-xs text-muted-foreground", "{hint}" }
                    }
                }
                for location in evt.locations().iter() {
                    div { class: "flex items-center gap-2 text-sm text-muted-foreground",
                        if is_online_location(location) {
                            VideoCameraAltIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                        } else {
                            MapPinOutlineAltIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                        }
                        if let Some(href) = safe_external_href(location) {
                            a {
                                href: "{href}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "text-primary hover:underline break-all",
                                "{location}"
                            }
                        } else {
                            span { class: "break-words", "{location}" }
                        }
                    }
                }
                // Clickable Kind-37515 Place venue card when linked
                if let Some(ref place_info) = linked_place {
                    Link {
                        to: Route::AddressViewer { address: place_info.naddr.clone() },
                        class: "flex items-center justify-between gap-2 p-2.5 rounded-lg bg-muted/60 hover:bg-accent transition text-xs",
                        div {
                            p { class: "font-semibold text-foreground", "📍 {place_info.name}" }
                            if let Some(ref addr_str) = place_info.formatted_address {
                                p { class: "text-muted-foreground", "{addr_str}" }
                            }
                        }
                        span { class: "text-primary font-medium shrink-0", "View Place →" }
                    }
                }
                if let Some(point) = map_point {
                    {
                        let physical_address = evt
                            .locations()
                            .iter()
                            .find(|loc| !is_online_location(loc) && !loc.starts_with("http"))
                            .cloned();
                        let view_query =
                            MapQuery::pin(point, evt.title().to_string()).with_naddr(evt.naddr());
                        let dir_query = view_query.clone().with_directions();
                        rsx! {
                            MiniMap {
                                point,
                                label: evt.title().to_string(),
                                query: Some(view_query),
                            }
                            div { class: "flex flex-wrap items-center gap-2",
                                Link {
                                    to: Route::Maps { query: dir_query },
                                    class: "rounded-xl bg-primary text-primary-foreground px-3 py-2 text-sm font-medium",
                                    "Directions"
                                }
                            }
                            ExternalNavMenu {
                                point,
                                label: evt.title().to_string(),
                                address: physical_address,
                                naddr: Some(evt.naddr().to_string()),
                            }
                        }
                    }
                }
            }
        }

        // Meeting Join CTA (NIP-53)
        {
            let join_url = evt
                .join_url()
                .map(str::to_string)
                .or_else(|| parent_space_url.read().clone())
                .and_then(|u| safe_external_href(&u));
            if let Some(href) = join_url {
                rsx! {
                    a {
                        href: "{href}",
                        target: "_blank",
                        rel: "noopener noreferrer",
                        class: "w-full flex items-center justify-center gap-2 px-4 py-3 bg-primary text-primary-foreground rounded-xl hover:bg-primary/90 transition font-medium",
                        VideoCameraAltIcon { class: "w-5 h-5".to_string() }
                        "Join Meeting"
                    }
                }
            } else {
                rsx! {}
            }
        }

        // Live Room Presence (NIP-53)
        if !room_presence.read().is_empty() {
            div { class: "rounded-xl border border-border bg-card p-4 space-y-2",
                h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                    "In Room Now ({room_presence.read().len()})"
                }
                div { class: "flex flex-wrap gap-2",
                    for p in room_presence.read().iter().take(12) {
                        {
                            let pm = profiles::get_profile_tracked(&p.pubkey);
                            let pname = pm
                                .as_ref()
                                .and_then(profiles::display_name_or_name)
                                .unwrap_or_else(|| truncate_pubkey(&p.pubkey));
                            let ppic = pm.and_then(|m| m.picture);
                            rsx! {
                                Link {
                                    key: "pres-{p.pubkey}",
                                    to: Route::AddressViewer {
                                        address: crate::utils::nips::nip19_urls::profile_route_id(&p.pubkey),
                                    },
                                    class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-muted text-xs",
                                    UserAvatar {
                                        picture: ppic,
                                        name: pname.clone(),
                                        class: "w-5 h-5 rounded-full".to_string(),
                                        disc_class: "bg-primary/20 text-primary text-[9px] font-bold".to_string(),
                                        alt: "Participant".to_string(),
                                    }
                                    span { "{pname}" }
                                    if p.hand_raised { span { "✋" } }
                                }
                            }
                        }
                    }
                }
            }
        }

        // About / Markdown Description + References
        if evt.summary().is_some_and(|s| !s.is_empty()) || !evt.content().is_empty() {
            div { class: "rounded-xl border border-border bg-card p-4 space-y-3",
                h2 { class: "text-sm font-semibold text-foreground", "About" }
                if let Some(summary) = evt.summary().filter(|s| !s.trim().is_empty()) {
                    p { class: "text-sm text-foreground/90 whitespace-pre-wrap", "{summary}" }
                }
                if !evt.content().trim().is_empty() {
                    {
                        let rendered = crate::utils::markdown::render_markdown(evt.content());
                        rsx! {
                            div {
                                class: "prose prose-sm dark:prose-invert max-w-none",
                                dangerous_inner_html: "{rendered}",
                            }
                        }
                    }
                }
                if let Some(ref cal) = cal_event_opt {
                    if cal.external_url.is_some() || !cal.references.is_empty() {
                        div { class: "pt-2 border-t border-border/60 flex flex-wrap gap-2 text-xs",
                            if let Some(href) = cal.external_url.as_deref().and_then(safe_external_href) {
                                a {
                                    href: "{href}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "inline-flex items-center gap-1 text-primary hover:underline",
                                    ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Event Website"
                                }
                            }
                            for r_url in cal.references.iter() {
                                if let Some(href) = safe_external_href(r_url) {
                                    a {
                                        key: "ref-{r_url}",
                                        href: "{href}",
                                        target: "_blank",
                                        rel: "noopener noreferrer",
                                        class: "inline-flex items-center gap-1 text-primary hover:underline break-all",
                                        ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                        "{r_url}"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Hashtags
        if !evt.hashtags().is_empty() {
            div { class: "flex flex-wrap gap-1.5",
                for tag in evt.hashtags() {
                    span {
                        key: "dtag-{tag}",
                        class: "px-2.5 py-1 rounded-full bg-muted text-muted-foreground text-xs font-medium",
                        "#{tag}"
                    }
                }
            }
        }

        // Organizer + Role-Labeled Participants
        div { class: "rounded-xl border border-border bg-card p-4 space-y-3",
            h2 { class: "text-sm font-semibold text-foreground", "Organizer" }
            AuthorHeader {
                pubkey: evt.pubkey().to_string(),
                name: org_name,
                picture: org_pic,
                avatar_class: "w-10 h-10 rounded-full".to_string(),
                disc_class: "bg-primary/20 text-primary font-bold".to_string(),
                name_class: "font-semibold text-sm hover:underline".to_string(),
            }
            if let Some(ref cal) = cal_event_opt {
                if !cal.participants.is_empty() {
                    div { class: "pt-2 border-t border-border/60 space-y-2",
                        h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                            "Speakers & Participants ({cal.participants.len()})"
                        }
                        div { class: "flex flex-wrap gap-2",
                            for p in cal.participants.iter() {
                                {
                                    let pm = profiles::get_profile_tracked(&p.pubkey);
                                    let pname = pm
                                        .as_ref()
                                        .and_then(profiles::display_name_or_name)
                                        .unwrap_or_else(|| truncate_pubkey(&p.pubkey));
                                    let ppic = pm.and_then(|m| m.picture);
                                    rsx! {
                                        Link {
                                            key: "part-{p.pubkey}",
                                            to: Route::AddressViewer {
                                                address: crate::utils::nips::nip19_urls::profile_route_id(&p.pubkey),
                                            },
                                            class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-muted hover:bg-accent transition text-xs",
                                            UserAvatar {
                                                picture: ppic,
                                                name: pname.clone(),
                                                class: "w-5 h-5 rounded-full".to_string(),
                                                disc_class: "bg-primary/20 text-primary text-[9px] font-bold".to_string(),
                                                alt: "Participant".to_string(),
                                            }
                                            span { class: "font-medium", "{pname}" }
                                            if let Some(ref role) = p.role {
                                                span { class: "text-muted-foreground", "· {role}" }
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
