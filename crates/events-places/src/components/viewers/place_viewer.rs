use crate::components::icons::{ArrowLeftIcon, MapPinIcon};
use crate::components::{ClientInitializing, PublishQueueIndicator};
use crate::routes::places::detail::PlaceDetailView;
use crate::services::places;
use crate::stores::nostr_client::{self, CLIENT_INITIALIZED};
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use crate::utils::nips::nip19::parse_naddr;
use dioxus::prelude::*;

#[component]
pub fn PlaceViewer(naddr: String) -> Element {
    if !*CLIENT_INITIALIZED.read() {
        return rsx! { ClientInitializing {} };
    }
    rsx! {
        for naddr in std::iter::once(naddr) {
            SignedPlace { key: "{naddr}", naddr }
        }
    }
}

#[component]
fn SignedPlace(naddr: String) -> Element {
    let addr = naddr.clone();
    let place = use_resource(move || {
        let addr = addr.clone();
        async move {
            let parsed = parse_naddr(&addr)?;
            let event = nostr_client::fetch_event_by_coordinate_with_relays(
                parsed.kind,
                parsed.pubkey,
                parsed.identifier,
                parsed.relay_hints,
            )
            .await?
            .ok_or("Place not found")?;
            let place = places::parse_place(&event).ok_or("Failed to parse place")?;
            profiles::queue_profile_request(place.pubkey.clone());
            Ok::<_, String>(place)
        }
    });

    let header_title = match &*place.read() {
        Some(Ok(p)) => p.name.clone(),
        _ => "Place".to_string(),
    };

    rsx! {
        div { class: "min-h-screen",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-3xl mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            to: crate::route_paths::places_home(),
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                            title: "Back to Places",
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        MapPinIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        span { class: "text-sm sm:text-base font-bold text-foreground truncate",
                            "{header_title}"
                        }
                    }
                    PublishQueueIndicator {}
                }
            }
            div { class: "max-w-3xl mx-auto",
                match &*place.read() {
                    None => rsx! {
                        div { class: "p-4 space-y-4",
                            div { class: "h-8 bg-muted rounded w-1/2 animate-pulse" }
                            div { class: "h-48 bg-muted rounded-2xl animate-pulse" }
                            div { class: "h-4 bg-muted rounded w-3/4 animate-pulse" }
                        }
                    },
                    Some(Err(e)) => rsx! {
                        p { class: "p-6 text-center text-muted-foreground", "{e}" }
                    },
                    Some(Ok(p)) => {
                        let creator = profiles::get_profile_tracked(&p.pubkey)
                            .as_ref()
                            .and_then(profiles::display_name_or_name)
                            .unwrap_or_else(|| format_npub_short(&p.pubkey));
                        rsx! {
                            for (place, creator_name, naddr) in std::iter::once((p.clone(), creator, Some(naddr.clone()))) {
                                PlaceDetailView {
                                    key: "{place.id}",
                                    place,
                                    creator_name,
                                    naddr,
                                }
                            }
                        }
                    },
                }
            }
        }
    }
}
