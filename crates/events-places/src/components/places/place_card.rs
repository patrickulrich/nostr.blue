use crate::components::icons::{
    BitcoinIcon, BookOpenIcon, CompassIcon, DumbbellIcon, FilmIcon, HeartPulseIcon, HomeIcon,
    MapPinIcon, MountainIcon, ShieldIcon, ShoppingBagIcon, ShoppingCartIcon, StarFilledIcon,
    UtensilsIcon, WalletIcon,
};
use crate::components::PinSaveButton;
use crate::services::places::{self, Place};
use nostrblue_protocol::pinboards::{BoardDomainId, PinContentType, PinGeoHint};
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct PlaceCardProps {
    pub place: Place,
    pub user_lat: f64,
    pub user_lon: f64,
    pub rating: f64,
    pub count: usize,
    /// Optional evaluated open/closed status for a future time offset ("Open At…").
    #[props(default)]
    pub open_override: Option<Option<bool>>,
    /// Compact horizontal layout (default) vs photography-forward editorial grid card.
    #[props(default = false)]
    pub compact: bool,
}

#[component]
pub fn PlaceCard(props: PlaceCardProps) -> Element {
    let p = &props.place;
    let visibility = crate::stores::social::content_policy::use_metadata_visibility(
        p.id.clone(),
        p.pubkey.clone(),
        p.created_at,
        format!("{} {}", p.name, p.description.as_deref().unwrap_or("")),
    );
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }
    let dist = places::haversine_km(
        props.user_lat,
        props.user_lon,
        p.coordinates[1],
        p.coordinates[0],
    );
    let dist_str = places::format_distance_km(dist);

    let amenity_label = p.amenity.as_deref().map(places::amenity_display_name);
    let is_open = props.open_override.unwrap_or_else(|| places::open_now(p));
    let photo = crate::services::places_directory::photos(&p.photos)
        .next()
        .or(p.logo_url.as_deref())
        .map(str::trim)
        .filter(|s| {
            crate::utils::validation::is_public_media_url(s)
                && !crate::platform::http::is_full_proxy_active()
        })
        .map(str::to_string);

    let pin_ref = places::place_pin_reference(p);
    let pin_geo = PinGeoHint::new(p.coordinates[1], p.coordinates[0]);
    let tone = amenity_tone(amenity_label.unwrap_or_default());

    rsx! {
        div { class: "relative bg-card border border-border/80 rounded-2xl overflow-hidden hover:border-primary/40 hover:shadow-sm transition group",
            Link {
                to: crate::routes::places::place_route(p),
                class: "block",
                div { class: "flex gap-3.5 p-3.5",
                    // Photography-forward thumbnail or crisp tinted SVG emblem
                    div { class: "relative w-20 h-20 shrink-0 rounded-xl overflow-hidden flex items-center justify-center {tone.bg}",
                        if let Some(ref logo) = photo {
                            img {
                                src: "{logo}",
                                class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                                loading: "lazy",
                                alt: "{p.name}",
                            }
                        } else {
                            AmenitySvg {
                                amenity: amenity_label.unwrap_or_default().to_string(),
                                class: format!("w-7 h-7 {}", tone.fg),
                            }
                        }
                        if p.btcmap_match.is_some() {
                            span {
                                class: "absolute bottom-1 left-1 inline-flex items-center justify-center w-5 h-5 rounded-full bg-orange-500 text-white shadow-xs",
                                title: "Accepts Bitcoin",
                                BitcoinIcon { class: "w-3 h-3".to_string() }
                            }
                        }
                    }

                    div { class: "flex-1 min-w-0 pr-7",
                        div { class: "flex items-start justify-between gap-2",
                            h3 { class: "font-semibold text-sm text-foreground line-clamp-1 group-hover:text-primary transition-colors",
                                "{p.name}"
                            }
                            span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground whitespace-nowrap shrink-0",
                                "{dist_str}"
                            }
                        }

                        div { class: "flex flex-wrap items-center gap-1.5 mt-1",
                            if let Some(label) = amenity_label {
                                span { class: "inline-flex items-center px-2 py-0.5 rounded-full text-[11px] font-medium {tone.pill}",
                                    "{label}"
                                }
                            }
                            if let Some(open) = is_open {
                                span { class: "inline-flex items-center gap-1 text-[11px] font-medium",
                                    span {
                                        class: if open { "w-1.5 h-1.5 rounded-full bg-emerald-500" } else { "w-1.5 h-1.5 rounded-full bg-rose-500" },
                                    }
                                    span {
                                        class: if open { "text-emerald-600 dark:text-emerald-400" } else { "text-rose-500 dark:text-rose-400" },
                                        if open { "Open" } else { "Closed" }
                                    }
                                }
                            }
                        }

                        div { class: "flex flex-wrap items-center gap-2.5 text-xs mt-1.5",
                            if props.count > 0 {
                                span { class: "inline-flex items-center gap-1 text-amber-600 dark:text-amber-400 font-semibold",
                                    StarFilledIcon { class: "w-3.5 h-3.5".to_string() }
                                    "{props.rating:.1}"
                                    span { class: "text-muted-foreground font-normal", "({props.count})" }
                                }
                            }
                            if let Some(ref m) = p.btcmap_match {
                                span { class: "inline-flex items-center gap-1 text-orange-600 dark:text-orange-400 font-medium",
                                    BitcoinIcon { class: "w-3 h-3".to_string() }
                                    if m.payments().any(|pay| pay == "Lightning") {
                                        "Lightning"
                                    } else {
                                        "Bitcoin"
                                    }
                                }
                            }
                        }

                        if let Some(ref addr) = p.address
                            && let Some(ref street) = addr.street
                        {
                            p { class: "text-xs text-muted-foreground mt-1 line-clamp-1",
                                "{street}"
                            }
                        }
                    }
                }
            }

            // Tier-3 quiet Pin-to-Trip-Board action (top-right corner, stop propagation)
            if let Some(reference) = pin_ref {
                div {
                    class: "absolute bottom-2.5 right-2.5 z-10",
                    onclick: move |evt| evt.stop_propagation(),
                    PinSaveButton {
                        content_type: PinContentType::Location,
                        reference,
                        title: Some(p.name.clone()),
                        image: photo,
                        geo: pin_geo,
                        domain_preset: Some(BoardDomainId::TripBoard),
                        label: Some("Add to Trip Board".to_string()),
                        saved_label: Some("In Trip".to_string()),
                        icon_only: true,
                    }
                }
            }
        }
    }
}

struct AmenityTone {
    bg: &'static str,
    fg: &'static str,
    pill: &'static str,
}

fn amenity_tone(amenity: &str) -> AmenityTone {
    match amenity {
        "Restaurant" | "Fast Food" | "Cafe" | "Bar" | "Pub" | "Bakery" => AmenityTone {
            bg: "bg-amber-500/12",
            fg: "text-amber-600 dark:text-amber-400",
            pill: "bg-amber-500/10 text-amber-700 dark:text-amber-300",
        },
        "Hotel" | "Hostel" | "Place of Worship" => AmenityTone {
            bg: "bg-indigo-500/12",
            fg: "text-indigo-600 dark:text-indigo-400",
            pill: "bg-indigo-500/10 text-indigo-700 dark:text-indigo-300",
        },
        "Supermarket" | "Convenience Store" | "Marketplace" | "Laundry" | "Hairdresser" => {
            AmenityTone {
                bg: "bg-emerald-500/12",
                fg: "text-emerald-600 dark:text-emerald-400",
                pill: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
            }
        }
        "Pharmacy" | "Hospital" | "Clinic" | "Dentist" | "Doctor" | "Veterinary" => AmenityTone {
            bg: "bg-rose-500/12",
            fg: "text-rose-600 dark:text-rose-400",
            pill: "bg-rose-500/10 text-rose-700 dark:text-rose-300",
        },
        "Park" | "Gym" | "Fitness" => AmenityTone {
            bg: "bg-teal-500/12",
            fg: "text-teal-600 dark:text-teal-400",
            pill: "bg-teal-500/10 text-teal-700 dark:text-teal-300",
        },
        "Museum" | "Library" | "School" | "University" | "Theater" | "Cinema" => AmenityTone {
            bg: "bg-violet-500/12",
            fg: "text-violet-600 dark:text-violet-400",
            pill: "bg-violet-500/10 text-violet-700 dark:text-violet-300",
        },
        "Bank" | "ATM" => AmenityTone {
            bg: "bg-orange-500/12",
            fg: "text-orange-600 dark:text-orange-400",
            pill: "bg-orange-500/10 text-orange-700 dark:text-orange-300",
        },
        _ => AmenityTone {
            bg: "bg-primary/10",
            fg: "text-primary",
            pill: "bg-muted text-muted-foreground",
        },
    }
}

#[component]
fn AmenitySvg(amenity: String, class: String) -> Element {
    match amenity.as_str() {
        "Restaurant" | "Fast Food" | "Cafe" | "Bar" | "Pub" | "Bakery" => rsx! {
            UtensilsIcon { class }
        },
        "Hotel" | "Hostel" => rsx! {
            HomeIcon { class }
        },
        "Supermarket" | "Convenience Store" => rsx! {
            ShoppingCartIcon { class }
        },
        "Marketplace" | "Laundry" | "Hairdresser" => rsx! {
            ShoppingBagIcon { class }
        },
        "Bank" | "ATM" => rsx! {
            WalletIcon { class }
        },
        "Gym" | "Fitness" => rsx! {
            DumbbellIcon { class }
        },
        "Hospital" | "Clinic" | "Pharmacy" | "Dentist" | "Doctor" | "Veterinary" => rsx! {
            HeartPulseIcon { class }
        },
        "Library" | "School" | "University" => rsx! {
            BookOpenIcon { class }
        },
        "Theater" | "Cinema" => rsx! {
            FilmIcon { class }
        },
        "Park" => rsx! {
            MountainIcon { class }
        },
        "Police" | "Fire Station" => rsx! {
            ShieldIcon { class }
        },
        "Museum" | "Gas Station" | "Parking" | "Car Rental" | "Car Repair" | "Post Office"
        | "Place of Worship" => rsx! {
            CompassIcon { class }
        },
        _ => rsx! {
            MapPinIcon { class }
        },
    }
}
