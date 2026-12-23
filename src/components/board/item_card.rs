//! Pin Card Component
//! Displays individual pins (Kind 39067) with content type-specific SVG rendering,
//! curator Tasting Notes quote strip, nested board mini-collage stack, frameless Moodboard mode,
//! per-board unpin support, and PinDetailModal inspection.
use super::pin_menu::PinToBoardRequest;
use crate::components::icons::{
    AwardIcon, BookOpenIcon, CalendarIcon, ChefHatIcon, CodeBracketIcon, FileTextIcon, FilmIcon,
    ImageAltIcon, LayersIcon, LinkIcon, MapPinIcon, MessageCircleIcon, MusicIcon, PinIcon,
    PlaySolidIcon, PodcastIcon, RadioIcon, ShieldIcon, ShoppingBagIcon, UserIcon, UsersIcon,
};
use crate::components::PinMenu;
use crate::routes::{MapQuery, Route};
use crate::stores::pin_boards_store::{Pin, PinContentType, PinMetadata, PinReference};
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostr::nips::nip01::Coordinate;
use nostr_sdk::prelude::{FromBech32, ToBech32};
use std::collections::HashMap;

/// Convert an address to naddr format.
/// Supports both coordinate format ("kind:pubkey:d-tag") and naddr format.
pub fn to_naddr(address: &str) -> String {
    if address.starts_with("naddr1") {
        return address.to_string();
    }
    if let Ok(coord) = Coordinate::parse(address)
        && let Ok(naddr) = coord.to_bech32()
    {
        return naddr;
    }
    address.to_string()
}

/// Parse a coordinate from address supporting both formats.
fn parse_coordinate(address: &str) -> Option<Coordinate> {
    if address.starts_with("naddr1") {
        Coordinate::from_bech32(address).ok()
    } else {
        Coordinate::parse(address).ok()
    }
}

/// Resolve the internal `Route` for any `PinReference` + `PinContentType`.
pub fn resolve_pin_route(reference: &PinReference, content_type: &PinContentType) -> Option<Route> {
    match reference {
        PinReference::Event { id, .. } => Some(Route::Nip19Handler {
            identifier: id.clone(),
        }),
        PinReference::Coordinate { address, .. } => {
            let naddr = to_naddr(address);
            match content_type {
                PinContentType::Recipe => Some(Route::RecipeDetail { naddr }),
                PinContentType::Community => Some(Route::CommunityPage { naddr }),
                PinContentType::Badge => Some(Route::BadgeDetail { naddr }),
                PinContentType::Pinboard => Some(Route::PinBoardDetail { naddr }),
                PinContentType::Publication => Some(Route::PublicationDetail { naddr }),
                PinContentType::Product => {
                    #[cfg(feature = "marketplace")]
                    {
                        Some(Route::ShopProductDetail { naddr })
                    }
                    #[cfg(not(feature = "marketplace"))]
                    {
                        Some(Route::AddressViewer { address: naddr })
                    }
                }
                PinContentType::Profile => {
                    parse_coordinate(address).map(|coord| Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(
                            &coord.public_key.to_hex(),
                        ),
                    })
                }
                PinContentType::CodeRepo
                | PinContentType::CalendarEvent
                | PinContentType::Article
                | PinContentType::LiveStream
                | PinContentType::Wiki
                | PinContentType::Attestation
                | PinContentType::Spec
                | PinContentType::Location
                | PinContentType::Music
                | PinContentType::Podcast
                | PinContentType::Video
                | PinContentType::Topic => Some(Route::AddressViewer { address: naddr }),
                _ => Some(Route::AddressViewer { address: naddr }),
            }
        }
        PinReference::External { content, .. } => match content {
            nostr::nips::nip73::ExternalContentId::Geohash(hash)
                if nostrblue_protocol::places::Bounds::decode(hash).is_some() =>
            {
                Some(Route::Maps {
                    query: MapQuery::geohash(hash),
                })
            }
            _ => None,
        },
    }
}

/// Crisp SVG icon indicator for every `PinContentType` (zero raw emojis)
#[component]
pub fn ContentTypeIcon(
    content_type: PinContentType,
    #[props(default = "w-3.5 h-3.5".to_string())] class: String,
) -> Element {
    let label = content_type.display_name();
    rsx! {
        span {
            class: "inline-flex items-center gap-1 text-[11px] font-medium text-foreground/90",
            title: "{label}",
            match content_type {
                PinContentType::Text | PinContentType::Note | PinContentType::Article => rsx! {
                    FileTextIcon { class: class.clone() }
                },
                PinContentType::Link => rsx! { LinkIcon { class: class.clone() } },
                PinContentType::Image => rsx! { ImageAltIcon { class: class.clone() } },
                PinContentType::Video => rsx! { FilmIcon { class: class.clone() } },
                PinContentType::Profile => rsx! { UserIcon { class: class.clone() } },
                PinContentType::Recipe => rsx! { ChefHatIcon { class: class.clone() } },
                PinContentType::Community => rsx! { UsersIcon { class: class.clone() } },
                PinContentType::CodeRepo => rsx! { CodeBracketIcon { class: class.clone() } },
                PinContentType::Podcast => rsx! { PodcastIcon { class: class.clone() } },
                PinContentType::Music => rsx! { MusicIcon { class: class.clone() } },
                PinContentType::CalendarEvent => rsx! { CalendarIcon { class: class.clone() } },
                PinContentType::LiveStream => rsx! { RadioIcon { class: class.clone() } },
                PinContentType::Badge => rsx! { AwardIcon { class: class.clone() } },
                PinContentType::Pinboard => rsx! { LayersIcon { class: class.clone() } },
                PinContentType::Book | PinContentType::Wiki | PinContentType::Publication | PinContentType::Spec => rsx! {
                    BookOpenIcon { class: class.clone() }
                },
                PinContentType::Location => rsx! { MapPinIcon { class: class.clone() } },
                PinContentType::Product => rsx! { ShoppingBagIcon { class: class.clone() } },
                PinContentType::Topic => rsx! { MessageCircleIcon { class: class.clone() } },
                PinContentType::Attestation => rsx! { ShieldIcon { class: class.clone() } },
            }
        }
    }
}

/// Reusable placeholder graphic when a pin has no preview image (zero emojis)
#[component]
pub fn PinPlaceholderGraphic(content_type: PinContentType) -> Element {
    let gradient = match content_type {
        PinContentType::Text => "from-slate-500/15 to-slate-600/5 text-slate-500",
        PinContentType::Link => "from-blue-500/15 to-blue-600/5 text-blue-500",
        PinContentType::Image => "from-emerald-500/15 to-emerald-600/5 text-emerald-500",
        PinContentType::Video => "from-rose-500/15 to-rose-600/5 text-rose-500",
        PinContentType::Profile => "from-purple-500/15 to-purple-600/5 text-purple-500",
        PinContentType::Note => "from-amber-500/15 to-amber-600/5 text-amber-500",
        PinContentType::Recipe => "from-orange-500/15 to-orange-600/5 text-orange-500",
        PinContentType::Community => "from-indigo-500/15 to-indigo-600/5 text-indigo-500",
        PinContentType::CodeRepo => "from-emerald-500/15 to-teal-600/5 text-emerald-500",
        PinContentType::Podcast => "from-pink-500/15 to-pink-600/5 text-pink-500",
        PinContentType::Music => "from-violet-500/15 to-violet-600/5 text-violet-500",
        PinContentType::CalendarEvent => "from-cyan-500/15 to-cyan-600/5 text-cyan-500",
        PinContentType::Article => "from-slate-500/15 to-zinc-600/5 text-slate-500",
        PinContentType::LiveStream => "from-red-500/15 to-rose-600/5 text-red-500",
        PinContentType::Badge => "from-yellow-500/15 to-amber-600/5 text-amber-500",
        PinContentType::Pinboard => "from-primary/20 to-primary/5 text-primary",
        PinContentType::Book => "from-amber-500/15 to-yellow-600/5 text-amber-600",
        PinContentType::Location => "from-teal-500/15 to-emerald-600/5 text-teal-500",
        PinContentType::Product => "from-emerald-500/15 to-cyan-600/5 text-emerald-600",
        PinContentType::Wiki => "from-sky-500/15 to-blue-600/5 text-sky-500",
        PinContentType::Publication => "from-indigo-500/15 to-violet-600/5 text-indigo-500",
        PinContentType::Topic => "from-orange-500/15 to-amber-600/5 text-orange-500",
        PinContentType::Attestation => "from-emerald-500/15 to-teal-600/5 text-emerald-500",
        PinContentType::Spec => "from-blue-500/15 to-indigo-600/5 text-blue-500",
    };

    // Nested Pinboard pins render as a miniature 2x2 board collage stack!
    if matches!(content_type, PinContentType::Pinboard) {
        return rsx! {
            div { class: "w-full h-full bg-gradient-to-br {gradient} flex flex-col items-center justify-center p-4 gap-2",
                div { class: "grid grid-cols-2 gap-1.5 w-20 h-16 p-1.5 rounded-xl bg-background/70 border border-border/60 shadow-xs",
                    div { class: "rounded-md bg-primary/25" }
                    div { class: "rounded-md bg-primary/15" }
                    div { class: "rounded-md bg-primary/15" }
                    div { class: "rounded-md bg-primary/30 flex items-center justify-center",
                        PinIcon { class: "w-3 h-3 text-primary".to_string(), filled: true }
                    }
                }
                span { class: "text-[11px] font-semibold uppercase tracking-wide text-primary/90",
                    "Nested Board"
                }
            }
        };
    }

    rsx! {
        div { class: "w-full h-full bg-gradient-to-br {gradient} flex items-center justify-center",
            ContentTypeIcon {
                content_type,
                class: "w-10 h-10 opacity-75".to_string(),
            }
        }
    }
}

/// Resolve the best display image for a pin (`pin.image` -> `metadata.image` -> image URL ref)
fn resolve_pin_image(
    pin: &Pin,
    content_type: &PinContentType,
    metadata: Option<&PinMetadata>,
    display_ref: &str,
) -> Option<String> {
    if let Some(ref img) = pin.image
        && is_valid_http_url(img)
    {
        return Some(img.clone());
    }
    if matches!(content_type, PinContentType::Image) && is_valid_http_url(display_ref) {
        return Some(display_ref.to_string());
    }
    metadata
        .and_then(|m| m.image.as_ref())
        .filter(|url| is_valid_http_url(url))
        .cloned()
}

/// Card display for a single pin (Kind 39067)
#[component]
pub fn PinCard(
    pin: Pin,
    /// Whether the current user owns this pin (can remove/delete)
    #[props(default = false)]
    is_owner: bool,
    /// Current board coordinate for per-board unpin
    #[props(default)]
    current_board_a_tag: Option<String>,
    #[props(default)] on_delete: Option<EventHandler<String>>,
    #[props(default)] content_type_override: Option<PinContentType>,
    #[props(default)] metadata: Option<PinMetadata>,
    #[props(default)] on_pin_to_board: Option<EventHandler<PinToBoardRequest>>,
    #[props(default)] on_inspect_pin: Option<EventHandler<(Pin, Option<PinMetadata>)>>,
) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(pin.event.clone());
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }
    let content_type = metadata
        .as_ref()
        .and_then(|m| m.content_type.clone())
        .or(content_type_override)
        .unwrap_or_else(|| pin.content_type());
    let title = metadata
        .as_ref()
        .and_then(|m| m.title.clone())
        .or_else(|| pin.title.clone())
        .unwrap_or_else(|| content_type.display_name().to_string());
    let display_ref = pin.reference.display_ref();
    let image_url = resolve_pin_image(&pin, &content_type, metadata.as_ref(), &display_ref);
    let summary = metadata.as_ref().and_then(|m| m.summary.clone());
    let tasting_notes = if pin.content.trim().is_empty() {
        None
    } else {
        Some(pin.content.trim().to_string())
    };
    let item_route = resolve_pin_route(&pin.reference, &content_type);
    let pin_for_menu = pin.clone();
    let pin_for_inspect = pin.clone();
    let meta_for_inspect = metadata.clone();
    let is_playable = pin.is_playable();
    let is_nested_board = matches!(content_type, PinContentType::Pinboard);

    rsx! {
        div { class: "group relative bg-card rounded-xl border border-border overflow-hidden hover:border-primary/50 transition-all duration-200 hover:shadow-md",
            if let Some(inspect_handler) = on_inspect_pin {
                div {
                    class: "block cursor-pointer",
                    onclick: move |_| inspect_handler.call((pin_for_inspect.clone(), meta_for_inspect.clone())),
                    PinContent {
                        content_type: content_type.clone(),
                        title: title.clone(),
                        summary: summary.clone(),
                        tasting_notes: tasting_notes.clone(),
                        reference: display_ref.clone(),
                        image: image_url.clone(),
                        is_playable,
                        is_nested_board,
                    }
                }
            } else if let Some(route) = item_route {
                Link { to: route, class: "block",
                    PinContent {
                        content_type: content_type.clone(),
                        title: title.clone(),
                        summary: summary.clone(),
                        tasting_notes: tasting_notes.clone(),
                        reference: display_ref.clone(),
                        image: image_url.clone(),
                        is_playable,
                        is_nested_board,
                    }
                }
            } else if is_valid_http_url(&display_ref) {
                a {
                    href: "{display_ref}",
                    target: "_blank",
                    rel: "noopener noreferrer",
                    class: "block",
                    PinContent {
                        content_type: content_type.clone(),
                        title: title.clone(),
                        summary: summary.clone(),
                        tasting_notes: tasting_notes.clone(),
                        reference: display_ref.clone(),
                        image: image_url.clone(),
                        is_playable,
                        is_nested_board,
                    }
                }
            } else {
                div { class: "block",
                    PinContent {
                        content_type: content_type.clone(),
                        title: title.clone(),
                        summary: summary.clone(),
                        tasting_notes: tasting_notes.clone(),
                        reference: display_ref.clone(),
                        image: image_url.clone(),
                        is_playable,
                        is_nested_board,
                    }
                }
            }
            div { class: "absolute top-2 left-2 px-2 py-1 rounded-full bg-background/85 backdrop-blur-sm shadow-xs",
                ContentTypeIcon { content_type: content_type.clone() }
            }
            div { class: "absolute top-2 right-2 opacity-0 group-hover:opacity-100 focus-within:opacity-100 transition-opacity bg-background/85 backdrop-blur-sm rounded-full shadow-xs",
                PinMenu {
                    pin: pin_for_menu,
                    is_owner,
                    current_board_a_tag,
                    on_delete,
                    on_pin_to_board,
                }
            }
        }
    }
}

/// Inner content rendering for standard grid pin cards
#[component]
fn PinContent(
    content_type: PinContentType,
    title: String,
    summary: Option<String>,
    tasting_notes: Option<String>,
    reference: String,
    #[props(default)] image: Option<String>,
    #[props(default = false)] is_playable: bool,
    #[props(default = false)] is_nested_board: bool,
) -> Element {
    let is_external = matches!(
        content_type,
        PinContentType::Link
            | PinContentType::Video
            | PinContentType::Podcast
            | PinContentType::Music
    );
    rsx! {
        div { class: "w-full",
            div { class: "relative w-full aspect-video bg-muted overflow-hidden",
                if let Some(ref img_url) = image {
                    img {
                        src: "{img_url}",
                        alt: "{title}",
                        class: "w-full h-full object-cover",
                        loading: "lazy",
                    }
                    if is_nested_board {
                        div { class: "absolute bottom-2 left-2 px-2 py-0.5 rounded-full bg-black/70 text-white text-[10px] font-semibold flex items-center gap-1",
                            LayersIcon { class: "w-3 h-3".to_string() }
                            "Board"
                        }
                    }
                } else {
                    PinPlaceholderGraphic { content_type: content_type.clone() }
                }
                if is_playable {
                    div { class: "absolute bottom-2 right-2 w-7 h-7 rounded-full bg-black/70 text-white flex items-center justify-center backdrop-blur-xs",
                        PlaySolidIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }
            div { class: "p-3 space-y-1.5",
                h4 { class: "font-semibold text-sm line-clamp-2 group-hover:text-primary transition-colors",
                    "{title}"
                }
                if let Some(ref notes) = tasting_notes {
                    p { class: "text-xs text-foreground/85 italic border-l-2 border-primary/50 pl-2 line-clamp-2",
                        "\"{notes}\""
                    }
                } else if let Some(ref desc) = summary {
                    p { class: "text-xs text-muted-foreground line-clamp-2", "{desc}" }
                }
                if is_external && is_valid_http_url(&reference) {
                    p { class: "text-[11px] text-muted-foreground flex items-center gap-1 pt-0.5",
                        LinkIcon { class: "w-3 h-3 shrink-0".to_string() }
                        span { class: "truncate", {extract_domain(&reference)} }
                    }
                }
            }
        }
    }
}

/// Extract domain from URL for display
fn extract_domain(url: &str) -> String {
    url.trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("www.")
        .split('/')
        .next()
        .unwrap_or(url)
        .to_string()
}

/// Loading skeleton for PinCard
#[component]
pub fn PinCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card rounded-xl border border-border overflow-hidden animate-pulse",
            div { class: "w-full aspect-video bg-muted" }
            div { class: "p-3 space-y-2",
                div { class: "h-4 bg-muted rounded w-full" }
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-3 bg-muted rounded w-full mt-2" }
            }
        }
    }
}

/// Grid layout for pins (standard responsive grid)
#[component]
pub fn PinGrid(
    pins: Vec<Pin>,
    #[props(default = false)] is_owner: bool,
    #[props(default)] current_board_a_tag: Option<String>,
    #[props(default)] on_delete: Option<EventHandler<String>>,
    #[props(default = false)] loading: bool,
    #[props(default = 8)] skeleton_count: usize,
    #[props(default)] content_type_overrides: HashMap<String, PinContentType>,
    #[props(default)] metadata_map: HashMap<String, PinMetadata>,
    #[props(default)] on_pin_to_board: Option<EventHandler<PinToBoardRequest>>,
    #[props(default)] on_inspect_pin: Option<EventHandler<(Pin, Option<PinMetadata>)>>,
) -> Element {
    rsx! {
        div { class: "grid gap-4 grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 auto-rows-auto",
            for pin in pins.iter() {
                {
                    let meta = metadata_map.get(&pin.event_id).cloned();
                    let override_type = content_type_overrides.get(&pin.event_id).cloned();
                    rsx! {
                        PinCard {
                            key: "{pin.event_id}",
                            pin: pin.clone(),
                            is_owner,
                            current_board_a_tag: current_board_a_tag.clone(),
                            on_delete,
                            content_type_override: override_type,
                            metadata: meta,
                            on_pin_to_board,
                            on_inspect_pin,
                        }
                    }
                }
            }
            if loading {
                for i in 0..skeleton_count {
                    PinCardSkeleton { key: "skeleton-{i}" }
                }
            }
        }
    }
}

/// Masonry-style mosaic card for pins with natural image aspect ratios.
/// Supports `frameless: true` for Moodboard presentation mode (pure photography + hover overlay).
#[component]
pub fn PinCardMosaic(
    pin: Pin,
    #[props(default = false)] is_owner: bool,
    #[props(default)] current_board_a_tag: Option<String>,
    #[props(default)] on_delete: Option<EventHandler<String>>,
    #[props(default)] content_type_override: Option<PinContentType>,
    #[props(default)] metadata: Option<PinMetadata>,
    #[props(default)] size_variant: Option<String>,
    #[props(default = false)] frameless: bool,
    #[props(default)] on_pin_to_board: Option<EventHandler<PinToBoardRequest>>,
    #[props(default)] on_inspect_pin: Option<EventHandler<(Pin, Option<PinMetadata>)>>,
) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(pin.event.clone());
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }
    let content_type = metadata
        .as_ref()
        .and_then(|m| m.content_type.clone())
        .or(content_type_override)
        .unwrap_or_else(|| pin.content_type());
    let title = metadata
        .as_ref()
        .and_then(|m| m.title.clone())
        .or_else(|| pin.title.clone())
        .unwrap_or_else(|| content_type.display_name().to_string());
    let display_ref = pin.reference.display_ref();
    let image_url = resolve_pin_image(&pin, &content_type, metadata.as_ref(), &display_ref);
    let summary = metadata.as_ref().and_then(|m| m.summary.clone());
    let tasting_notes = if pin.content.trim().is_empty() {
        None
    } else {
        Some(pin.content.trim().to_string())
    };
    let item_route = resolve_pin_route(&pin.reference, &content_type);
    let pin_for_menu = pin.clone();
    let pin_for_inspect = pin.clone();
    let meta_for_inspect = metadata.clone();
    let is_playable = pin.is_playable();
    let is_nested_board = matches!(content_type, PinContentType::Pinboard);
    let section_labels = pin.section_labels();

    let placeholder_height = match size_variant.as_deref() {
        Some("small") => "h-32",
        Some("large") => "h-64",
        _ => "h-48",
    };

    let card_shell = if frameless {
        "group relative bg-muted rounded-lg overflow-hidden transition-all duration-200 hover:shadow-xl break-inside-avoid mb-2"
    } else {
        "group relative bg-card rounded-xl border border-border overflow-hidden hover:border-primary/50 transition-all duration-200 hover:shadow-lg break-inside-avoid mb-3"
    };

    rsx! {
        div { class: "{card_shell}",
            if let Some(inspect_handler) = on_inspect_pin {
                div {
                    class: "block cursor-pointer",
                    onclick: move |_| inspect_handler.call((pin_for_inspect.clone(), meta_for_inspect.clone())),
                    PinMosaicContent {
                        content_type: content_type.clone(),
                        title: title.clone(),
                        summary: summary.clone(),
                        tasting_notes: tasting_notes.clone(),
                        section_labels: section_labels.clone(),
                        reference: display_ref.clone(),
                        image: image_url.clone(),
                        placeholder_height: placeholder_height.to_string(),
                        frameless,
                        is_playable,
                        is_nested_board,
                    }
                }
            } else if let Some(route) = item_route {
                Link { to: route, class: "block",
                    PinMosaicContent {
                        content_type: content_type.clone(),
                        title: title.clone(),
                        summary: summary.clone(),
                        tasting_notes: tasting_notes.clone(),
                        section_labels: section_labels.clone(),
                        reference: display_ref.clone(),
                        image: image_url.clone(),
                        placeholder_height: placeholder_height.to_string(),
                        frameless,
                        is_playable,
                        is_nested_board,
                    }
                }
            } else if is_valid_http_url(&display_ref) {
                a {
                    href: "{display_ref}",
                    target: "_blank",
                    rel: "noopener noreferrer",
                    class: "block",
                    PinMosaicContent {
                        content_type: content_type.clone(),
                        title: title.clone(),
                        summary: summary.clone(),
                        tasting_notes: tasting_notes.clone(),
                        section_labels: section_labels.clone(),
                        reference: display_ref.clone(),
                        image: image_url.clone(),
                        placeholder_height: placeholder_height.to_string(),
                        frameless,
                        is_playable,
                        is_nested_board,
                    }
                }
            } else {
                div { class: "block",
                    PinMosaicContent {
                        content_type: content_type.clone(),
                        title: title.clone(),
                        summary: summary.clone(),
                        tasting_notes: tasting_notes.clone(),
                        section_labels: section_labels.clone(),
                        reference: display_ref.clone(),
                        image: image_url.clone(),
                        placeholder_height: placeholder_height.to_string(),
                        frameless,
                        is_playable,
                        is_nested_board,
                    }
                }
            }
            if !frameless {
                div { class: "absolute top-2 left-2 px-2 py-1 rounded-full bg-background/85 backdrop-blur-sm shadow-xs",
                    ContentTypeIcon { content_type: content_type.clone() }
                }
            }
            div { class: "absolute top-2 right-2 opacity-0 group-hover:opacity-100 focus-within:opacity-100 transition-opacity bg-background/85 backdrop-blur-sm rounded-full shadow-xs",
                PinMenu {
                    pin: pin_for_menu,
                    is_owner,
                    current_board_a_tag,
                    on_delete,
                    on_pin_to_board,
                }
            }
        }
    }
}

/// Inner content for mosaic pin cards with natural image aspect ratios
#[component]
fn PinMosaicContent(
    content_type: PinContentType,
    title: String,
    summary: Option<String>,
    tasting_notes: Option<String>,
    section_labels: Vec<String>,
    reference: String,
    image: Option<String>,
    placeholder_height: String,
    frameless: bool,
    is_playable: bool,
    is_nested_board: bool,
) -> Element {
    let is_external = matches!(
        content_type,
        PinContentType::Link
            | PinContentType::Video
            | PinContentType::Podcast
            | PinContentType::Music
    );

    if frameless && let Some(ref img_url) = image {
        return rsx! {
            div { class: "relative w-full overflow-hidden",
                img {
                    src: "{img_url}",
                    alt: "{title}",
                    class: "w-full h-auto object-cover group-hover:scale-[1.02] transition-transform duration-300",
                    loading: "lazy",
                }
                div { class: "absolute inset-x-0 bottom-0 p-2.5 bg-gradient-to-t from-black/75 via-black/30 to-transparent opacity-0 group-hover:opacity-100 transition-opacity duration-200",
                    p { class: "text-xs font-semibold text-white line-clamp-1", "{title}" }
                    if let Some(ref notes) = tasting_notes {
                        p { class: "text-[11px] text-white/80 italic line-clamp-1 mt-0.5", "\"{notes}\"" }
                    }
                }
            }
        };
    }

    rsx! {
        if let Some(ref img_url) = image {
            div { class: "w-full",
                div { class: "relative w-full bg-muted overflow-hidden",
                    img {
                        src: "{img_url}",
                        alt: "{title}",
                        class: "w-full h-auto object-cover",
                        loading: "lazy",
                    }
                    if is_nested_board {
                        div { class: "absolute bottom-2 left-2 px-2 py-0.5 rounded-full bg-black/75 text-white text-[10px] font-semibold flex items-center gap-1",
                            LayersIcon { class: "w-3 h-3".to_string() }
                            "Board"
                        }
                    }
                    if is_playable {
                        div { class: "absolute bottom-2 right-2 w-7 h-7 rounded-full bg-black/70 text-white flex items-center justify-center backdrop-blur-xs",
                            PlaySolidIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
                div { class: "p-3 space-y-1.5",
                    h4 { class: "font-semibold text-sm line-clamp-2 group-hover:text-primary transition-colors",
                        "{title}"
                    }
                    if let Some(ref notes) = tasting_notes {
                        p { class: "text-xs text-foreground/85 italic border-l-2 border-primary/50 pl-2 line-clamp-3",
                            "\"{notes}\""
                        }
                    } else if let Some(ref desc) = summary {
                        p { class: "text-xs text-muted-foreground line-clamp-3", "{desc}" }
                    }
                    if !section_labels.is_empty() {
                        div { class: "flex flex-wrap gap-1 pt-0.5",
                            for label in section_labels.iter().take(2) {
                                span {
                                    key: "{label}",
                                    class: "px-1.5 py-0.5 text-[10px] font-medium rounded-full bg-primary/10 text-primary",
                                    "{label}"
                                }
                            }
                        }
                    }
                }
            }
        } else {
            div { class: "relative w-full {placeholder_height} bg-muted overflow-hidden flex items-center justify-center",
                PinPlaceholderGraphic { content_type: content_type.clone() }
                if is_playable {
                    div { class: "absolute bottom-2 right-2 w-7 h-7 rounded-full bg-black/70 text-white flex items-center justify-center backdrop-blur-xs",
                        PlaySolidIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }
            div { class: "p-3 space-y-1.5",
                h4 { class: "font-semibold text-sm line-clamp-2 group-hover:text-primary transition-colors",
                    "{title}"
                }
                if let Some(ref notes) = tasting_notes {
                    p { class: "text-xs text-foreground/85 italic border-l-2 border-primary/50 pl-2 line-clamp-3",
                        "\"{notes}\""
                    }
                } else if let Some(ref desc) = summary {
                    p { class: "text-xs text-muted-foreground line-clamp-3", "{desc}" }
                }
                if !section_labels.is_empty() {
                    div { class: "flex flex-wrap gap-1 pt-0.5",
                        for label in section_labels.iter().take(2) {
                            span {
                                key: "{label}",
                                class: "px-1.5 py-0.5 text-[10px] font-medium rounded-full bg-primary/10 text-primary",
                                "{label}"
                            }
                        }
                    }
                }
                if is_external && is_valid_http_url(&reference) {
                    p { class: "text-[11px] text-muted-foreground pt-0.5 flex items-center gap-1",
                        LinkIcon { class: "w-3 h-3 shrink-0".to_string() }
                        span { class: "truncate", {extract_domain(&reference)} }
                    }
                }
            }
        }
    }
}

/// Loading skeleton for PinCardMosaic with varied heights
#[component]
pub fn PinCardMosaicSkeleton(#[props(default)] height_variant: Option<String>) -> Element {
    let height_class = match height_variant.as_deref() {
        Some("small") => "h-32",
        Some("large") => "h-64",
        _ => "h-48",
    };
    rsx! {
        div { class: "bg-card rounded-xl border border-border overflow-hidden animate-pulse break-inside-avoid mb-3",
            div { class: "w-full {height_class} bg-muted" }
            div { class: "p-3 space-y-2",
                div { class: "h-4 bg-muted rounded w-full" }
                div { class: "h-4 bg-muted rounded w-3/4" }
                if matches!(height_variant.as_deref(), Some("large")) {
                    div { class: "h-3 bg-muted rounded w-full mt-1" }
                    div { class: "h-3 bg-muted rounded w-2/3" }
                }
            }
        }
    }
}

const PIN_SIZE_VARIANTS: [&str; 3] = ["small", "medium", "large"];

/// Masonry grid layout for pins using CSS columns
#[component]
pub fn PinMosaicGrid(
    pins: Vec<Pin>,
    #[props(default = false)] is_owner: bool,
    #[props(default)] current_board_a_tag: Option<String>,
    #[props(default)] on_delete: Option<EventHandler<String>>,
    #[props(default = false)] loading: bool,
    #[props(default = 8)] skeleton_count: usize,
    #[props(default)] content_type_overrides: HashMap<String, PinContentType>,
    #[props(default)] metadata_map: HashMap<String, PinMetadata>,
    #[props(default)] on_load_more: Option<EventHandler<()>>,
    #[props(default = true)] has_more: bool,
    #[props(default = false)] loading_more: bool,
    #[props(default = false)] frameless: bool,
    #[props(default)] on_pin_to_board: Option<EventHandler<PinToBoardRequest>>,
    #[props(default)] on_inspect_pin: Option<EventHandler<(Pin, Option<PinMetadata>)>>,
) -> Element {
    let grid_class = if frameless {
        "columns-2 sm:columns-3 md:columns-4 lg:columns-5 xl:columns-6 gap-2"
    } else {
        "columns-1 sm:columns-2 md:columns-3 lg:columns-4 xl:columns-5 gap-3"
    };
    rsx! {
        div { class: "{grid_class}",
            for (idx , pin) in pins.iter().enumerate() {
                {
                    let meta = metadata_map.get(&pin.event_id).cloned();
                    let override_type = content_type_overrides.get(&pin.event_id).cloned();
                    let has_image = pin.image.is_some()
                        || meta.as_ref().and_then(|m| m.image.as_ref()).is_some();
                    rsx! {
                        PinCardMosaic {
                            key: "{pin.event_id}",
                            pin: pin.clone(),
                            is_owner,
                            current_board_a_tag: current_board_a_tag.clone(),
                            on_delete,
                            content_type_override: override_type,
                            metadata: meta,
                            size_variant: if has_image { None } else { Some(PIN_SIZE_VARIANTS[idx % 3].to_string()) },
                            frameless,
                            on_pin_to_board,
                            on_inspect_pin,
                        }
                    }
                }
            }
            if loading {
                for i in 0..skeleton_count {
                    PinCardMosaicSkeleton {
                        key: "mosaic-skeleton-{i}",
                        height_variant: Some(PIN_SIZE_VARIANTS[i % 3].to_string()),
                    }
                }
            }
        }
        if !loading && has_more && on_load_more.is_some() {
            div { class: "flex justify-center py-8",
                if loading_more {
                    div { class: "flex items-center gap-2 text-muted-foreground",
                        div { class: "w-5 h-5 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                        span { "Loading more..." }
                    }
                } else {
                    button {
                        r#type: "button",
                        class: "px-6 py-2.5 bg-primary/10 hover:bg-primary/20 text-primary rounded-full text-sm font-medium transition-colors cursor-pointer",
                        onclick: move |_| {
                            if let Some(ref handler) = on_load_more {
                                handler.call(());
                            }
                        },
                        "Load more pins"
                    }
                }
            }
        }
    }
}
