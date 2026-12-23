//! Pinboard Card Component
//! Displays a pinboard in card, mosaic, or compact format with domain badges,
//! collaborative pills, 3-tile auto-composed cover fallbacks, and clean npub formatting.
use crate::components::icons::{
    ChevronRightAlt2Icon, PinIcon, UsersIcon, ZapOutlineIcon,
};
use crate::hooks::use_author_metadata;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::pin_boards_store::{
    fetch_pinboard_reaction_state, preset_for, toggle_pinboard_reaction, BoardDomainId, Pinboard,
};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;

/// Hashtag badge for displaying board tags
#[component]
pub fn HashtagBadge(tag: String) -> Element {
    rsx! {
        span { class: "px-2 py-0.5 text-xs font-medium text-primary bg-primary/10 rounded-full",
            "#{tag}"
        }
    }
}

/// Domain tint gradient for boards without an explicit cover image
fn domain_gradient_class(domain: BoardDomainId) -> &'static str {
    match domain {
        BoardDomainId::TripBoard => "from-teal-500/30 via-emerald-500/20 to-sky-500/20",
        BoardDomainId::Cookbook => "from-orange-500/30 via-amber-500/20 to-rose-500/20",
        BoardDomainId::Moodboard => "from-fuchsia-500/25 via-purple-500/20 to-indigo-500/20",
        BoardDomainId::Mixtape => "from-violet-500/30 via-indigo-500/20 to-cyan-500/20",
        BoardDomainId::Wishlist => "from-emerald-500/30 via-teal-500/20 to-amber-500/15",
        BoardDomainId::Reading => "from-sky-500/25 via-blue-500/20 to-slate-500/20",
        BoardDomainId::General => "from-primary/25 via-purple-500/15 to-pink-500/15",
    }
}

/// Render a 3-tile collage fallback when `preview_images` are provided and no cover image is set.
#[component]
fn BoardCoverVisual(
    title: String,
    cover_image: Option<String>,
    preview_images: Vec<String>,
    domain: BoardDomainId,
    height_class: String,
) -> Element {
    let gradient = domain_gradient_class(domain);
    if let Some(ref img_url) = cover_image {
        return rsx! {
            img {
                src: "{img_url}",
                alt: "{title}",
                class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                loading: "lazy",
            }
        };
    }
    if preview_images.len() >= 3 {
        let a = preview_images[0].clone();
        let b = preview_images[1].clone();
        let c = preview_images[2].clone();
        return rsx! {
            div { class: "grid grid-cols-3 gap-0.5 w-full {height_class} bg-background",
                div { class: "col-span-2 h-full overflow-hidden",
                    img { src: "{a}", alt: "{title}", class: "w-full h-full object-cover", loading: "lazy" }
                }
                div { class: "col-span-1 grid grid-rows-2 gap-0.5 h-full",
                    img { src: "{b}", alt: "{title}", class: "w-full h-full object-cover", loading: "lazy" }
                    img { src: "{c}", alt: "{title}", class: "w-full h-full object-cover", loading: "lazy" }
                }
            }
        };
    }
    if let Some(first) = preview_images.first() {
        return rsx! {
            img {
                src: "{first}",
                alt: "{title}",
                class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-300",
                loading: "lazy",
            }
        };
    }
    rsx! {
        div { class: "w-full {height_class} bg-gradient-to-br {gradient} flex items-center justify-center",
            PinIcon {
                class: "w-11 h-11 text-foreground/25".to_string(),
                filled: false,
            }
        }
    }
}

/// Pinboard card for grid/list display
#[component]
pub fn PinBoardCard(
    board: Pinboard,
    #[props(default)] pin_count: Option<usize>,
    #[props(default)] preview_images: Vec<String>,
) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(board.event.clone());
    let title = board.display_title().to_string();
    let description = board.description.clone();
    let cover_image = board.image.clone();
    let tags = board.tags.clone();
    let naddr = board.naddr.clone();
    let author_pubkey = board.pubkey.clone();
    let domain = board.domain_id();
    let preset = preset_for(domain);
    let author_metadata = use_author_metadata(author_pubkey.clone());
    let display_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| format_npub_short(&author_pubkey));
    let profile_picture = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());
    let avatar_letter = display_name
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string();
    let pin_text = pin_count.map(|c| {
        if c == 1 {
            "1 pin".to_string()
        } else {
            format!("{c} pins")
        }
    });
    let is_owner = auth_store::get_pubkey()
        .map(|pk| pk == author_pubkey)
        .unwrap_or(false);
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }
    rsx! {
        div { class: "group bg-card rounded-xl border border-border overflow-hidden hover:border-primary/50 transition-all duration-200 hover:shadow-lg flex flex-col",
            Link {
                to: Route::PinBoardDetail {
                    naddr: naddr.clone(),
                },
                class: "block flex-1 flex flex-col",
                div { class: "relative w-full h-40 bg-muted overflow-hidden",
                    BoardCoverVisual {
                        title: title.clone(),
                        cover_image,
                        preview_images,
                        domain,
                        height_class: "h-40".to_string(),
                    }
                    div { class: "absolute inset-0 bg-gradient-to-t from-black/65 via-transparent to-transparent pointer-events-none" }
                    // Top badges
                    div { class: "absolute top-2.5 left-2.5 right-2.5 flex items-center justify-between gap-1.5 pointer-events-none",
                        if domain != BoardDomainId::General {
                            span { class: "px-2 py-0.5 text-[10px] font-semibold rounded-full bg-background/85 backdrop-blur-sm text-foreground",
                                "{preset.display_name}"
                            }
                        } else {
                            span {}
                        }
                        if board.collaborative {
                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 text-[10px] font-semibold rounded-full bg-background/85 backdrop-blur-sm text-foreground",
                                UsersIcon { class: "w-3 h-3 text-primary".to_string() }
                                "Collaborative"
                            }
                        }
                    }
                    div { class: "absolute bottom-0 left-0 right-0 p-3",
                        h3 { class: "text-white font-bold text-base line-clamp-2 drop-shadow-md",
                            "{title}"
                        }
                        if let Some(ref text) = pin_text {
                            p { class: "text-white/80 text-xs mt-0.5", "{text}" }
                        }
                    }
                }
                div { class: "p-3 flex-1 flex flex-col gap-2",
                    div { class: "flex flex-wrap items-center gap-1.5",
                        for tag in tags.iter().take(2) {
                            HashtagBadge { key: "{tag}", tag: tag.clone() }
                        }
                        if is_owner {
                            span { class: "px-2 py-0.5 text-[11px] font-medium text-primary bg-primary/10 rounded-full",
                                "Your Board"
                            }
                        }
                    }
                    if let Some(ref desc) = description {
                        p { class: "text-xs text-muted-foreground line-clamp-2", "{desc}" }
                    }
                    div { class: "flex-1" }
                    div { class: "flex items-center gap-2 pt-2 border-t border-border/70",
                        div { class: "w-5 h-5 rounded-full overflow-hidden bg-muted flex items-center justify-center shrink-0",
                            if let Some(ref pic_url) = profile_picture {
                                img {
                                    src: "{pic_url}",
                                    alt: "{display_name}",
                                    class: "w-full h-full object-cover",
                                    loading: "lazy",
                                }
                            } else {
                                span { class: "text-[10px] font-semibold text-muted-foreground",
                                    "{avatar_letter}"
                                }
                            }
                        }
                        span { class: "text-xs text-muted-foreground truncate flex-1",
                            "{display_name}"
                        }
                    }
                }
            }
        }
    }
}

/// Masonry-style mosaic card with clean domain + collaborative pills and hover-reveal actions
#[component]
pub fn PinBoardCardMosaic(
    board: Pinboard,
    #[props(default)] on_click: Option<EventHandler<Pinboard>>,
    #[props(default)] on_zap_request: Option<EventHandler<Pinboard>>,
    #[props(default)] size_variant: Option<String>,
    #[props(default)] preview_images: Vec<String>,
) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(board.event.clone());
    let title = board.display_title().to_string();
    let cover_image = board.image.clone();
    let naddr = board.naddr.clone();
    let author_pubkey = board.pubkey.clone();
    let domain = board.domain_id();
    let preset = preset_for(domain);
    let _board_for_click = board.clone();
    let board_for_zap = board.clone();
    let board_for_react = board.clone();
    let author_metadata = use_author_metadata(author_pubkey.clone());
    let can_react = *HAS_SIGNER.read() && auth_store::get_pubkey().is_some();
    let mut has_reacted = use_signal(|| false);
    let mut reaction_count = use_signal(|| 0usize);
    let mut reaction_loading = use_signal(|| false);
    let reaction_request_gen = use_stale_guard();
    let mut reaction_bootstrapped = use_signal(|| false);
    let mut reaction_error = use_signal(|| None::<String>);
    let a_tag_for_reactions = board.a_tag.clone();

    use_effect(use_reactive(
        (
            &a_tag_for_reactions,
            &crate::stores::auth_store::AUTH_STATE.read().pubkey,
        ),
        move |(a_tag, _pubkey)| {
            let a_tag = a_tag.clone();
            let current_gen = reaction_request_gen.bump();
            reaction_loading.set(true);
            reaction_error.set(None);
            reaction_bootstrapped.set(false);
            spawn(async move {
                match fetch_pinboard_reaction_state(&a_tag).await {
                    Ok((count, reacted)) => {
                        if reaction_request_gen.current() != current_gen {
                            return;
                        }
                        reaction_count.set(count);
                        has_reacted.set(reacted);
                        reaction_bootstrapped.set(true);
                        reaction_error.set(None);
                        reaction_loading.set(false);
                    }
                    Err(_) => {
                        if reaction_request_gen.current() != current_gen {
                            return;
                        }
                        has_reacted.set(false);
                        reaction_bootstrapped.set(false);
                        reaction_count.set(0);
                        reaction_error
                            .set(Some("Failed to load reactions. Tap to retry.".to_string()));
                        reaction_loading.set(false);
                    }
                }
            });
        },
    ));

    let display_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| format_npub_short(&author_pubkey));
    let profile_picture = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());
    let avatar_letter = display_name
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string();
    let heart_fill_class = if *has_reacted.read() {
        "fill-red-500 text-red-500"
    } else {
        ""
    };
    let heart_button_class = if *has_reacted.read() {
        "text-red-500"
    } else {
        "text-gray-600 hover:text-red-500"
    };
    let placeholder_height = match size_variant.as_deref() {
        Some("small") => "h-32",
        Some("large") => "h-64",
        _ => "h-48",
    };

    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    rsx! {
        Link {
            to: Route::PinBoardDetail {
                naddr: naddr.clone(),
            },
            class: "group relative overflow-hidden rounded-xl bg-muted border border-border/60 cursor-pointer break-inside-avoid mb-3 shadow-xs hover:shadow-lg transition-all duration-300 block",
            if let Some(ref img_url) = cover_image {
                img {
                    src: "{img_url}",
                    alt: "{title}",
                    class: "w-full object-cover group-hover:scale-[1.03] transition-transform duration-300",
                    loading: "lazy",
                }
            } else {
                BoardCoverVisual {
                    title: title.clone(),
                    cover_image: None,
                    preview_images,
                    domain,
                    height_class: placeholder_height.to_string(),
                }
            }
            // Subtle bottom readability gradient (always visible so board title stays readable on mobile too)
            div { class: "absolute inset-0 bg-gradient-to-t from-black/80 via-black/15 to-transparent pointer-events-none z-[1]" }
            // Top-left domain + collaborative pills
            div { class: "absolute top-2.5 left-2.5 flex flex-wrap gap-1 z-[3] pointer-events-none",
                if domain != BoardDomainId::General {
                    span { class: "px-2 py-0.5 text-[10px] font-semibold rounded-full bg-background/85 backdrop-blur-sm text-foreground shadow-xs",
                        "{preset.display_name}"
                    }
                }
                if board.collaborative {
                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 text-[10px] font-semibold rounded-full bg-background/85 backdrop-blur-sm text-foreground shadow-xs",
                        UsersIcon { class: "w-2.5 h-2.5 text-primary".to_string() }
                        "Collab"
                    }
                }
            }
            // Top-right hover actions (like + zap)
            div { class: "absolute top-2.5 right-2.5 flex flex-wrap gap-1.5 z-[4] opacity-0 translate-x-1 group-hover:opacity-100 group-hover:translate-x-0 transition-all duration-200",
                button {
                    r#type: "button",
                    class: "rounded-full p-2 bg-white/90 hover:bg-white shadow-md backdrop-blur-sm {heart_button_class} transition-colors disabled:opacity-50",
                    disabled: *reaction_loading.read() || !can_react,
                    onclick: move |e| {
                        e.stop_propagation();
                        e.prevent_default();
                        if *reaction_loading.read() || !can_react {
                            return;
                        }
                        if !*reaction_bootstrapped.read() {
                            let next_gen = reaction_request_gen.bump();
                            let current_gen = next_gen;
                            let a_tag = board_for_react.a_tag.clone();
                            reaction_loading.set(true);
                            reaction_error.set(None);
                            spawn(async move {
                                match fetch_pinboard_reaction_state(&a_tag).await {
                                    Ok((count, reacted)) => {
                                        if reaction_request_gen.current() != current_gen {
                                            return;
                                        }
                                        reaction_count.set(count);
                                        has_reacted.set(reacted);
                                        reaction_bootstrapped.set(true);
                                        reaction_error.set(None);
                                        reaction_loading.set(false);
                                    }
                                    Err(_) => {
                                        if reaction_request_gen.current() != current_gen {
                                            return;
                                        }
                                        reaction_error.set(Some(
                                            "Failed to load reactions. Tap heart to retry."
                                                .to_string(),
                                        ));
                                        reaction_loading.set(false);
                                    }
                                }
                            });
                            return;
                        }
                        reaction_request_gen.bump();
                        let board = board_for_react.clone();
                        let currently_reacted = *has_reacted.peek();
                        let current_count = *reaction_count.peek();
                        reaction_error.set(None);
                        has_reacted.set(!currently_reacted);
                        if currently_reacted {
                            reaction_count.set(current_count.saturating_sub(1));
                        } else {
                            reaction_count.set(current_count + 1);
                        }
                        reaction_loading.set(true);
                        let current_gen = reaction_request_gen.current();
                        spawn(async move {
                            match toggle_pinboard_reaction(&board, "+").await {
                                Ok(added) => {
                                    if reaction_request_gen.current() != current_gen {
                                        return;
                                    }
                                    if added == currently_reacted {
                                        match fetch_pinboard_reaction_state(&board.a_tag).await {
                                            Ok((count, reacted)) => {
                                                if reaction_request_gen.current() != current_gen {
                                                    return;
                                                }
                                                has_reacted.set(reacted);
                                                reaction_count.set(count);
                                                reaction_error.set(None);
                                            }
                                            Err(_) => {
                                                reaction_count.set(current_count);
                                                has_reacted.set(currently_reacted);
                                            }
                                        }
                                    } else {
                                        has_reacted.set(added);
                                        reaction_error.set(None);
                                    }
                                }
                                Err(e) => {
                                    if reaction_request_gen.current() != current_gen {
                                        return;
                                    }
                                    log::error!("Failed to toggle reaction: {}", e);
                                    has_reacted.set(currently_reacted);
                                    reaction_count.set(current_count);
                                }
                            }
                            if reaction_request_gen.current() == current_gen {
                                reaction_loading.set(false);
                            }
                        });
                    },
                    title: if let Some(ref err) = *reaction_error.read() {
                        "{err}"
                    } else if *has_reacted.read() {
                        "Unlike"
                    } else {
                        "Like"
                    },
                    svg {
                        "aria-hidden": "true",
                        class: "w-4 h-4 {heart_fill_class}",
                        fill: if *has_reacted.read() { "currentColor" } else { "none" },
                        stroke: "currentColor",
                        stroke_width: "2",
                        view_box: "0 0 24 24",
                        path {
                            stroke_linecap: "round",
                            stroke_linejoin: "round",
                            d: "M4.318 6.318a4.5 4.5 0 000 6.364L12 20.364l7.682-7.682a4.5 4.5 0 00-6.364-6.364L12 7.636l-1.318-1.318a4.5 4.5 0 00-6.364 0z",
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "rounded-full p-2 bg-white/90 hover:bg-white shadow-md backdrop-blur-sm text-gray-600 hover:text-amber-500 transition-colors",
                    onclick: move |e| {
                        e.stop_propagation();
                        e.prevent_default();
                        if let Some(handler) = &on_zap_request {
                            handler.call(board_for_zap.clone());
                        }
                    },
                    title: "Zap",
                    ZapOutlineIcon { class: "w-4 h-4".to_string() }
                }
            }
            // Bottom title & curator bar
            div { class: "absolute bottom-2.5 left-2.5 right-2.5 text-white z-[3] pointer-events-none",
                h4 { class: "text-sm font-bold text-white line-clamp-2 drop-shadow-xs",
                    "{title}"
                }
                div { class: "flex items-center gap-1.5 mt-1",
                    div { class: "w-4 h-4 rounded-full overflow-hidden bg-white/20 flex items-center justify-center shrink-0",
                        if let Some(ref pic_url) = profile_picture {
                            img {
                                src: "{pic_url}",
                                alt: "{display_name}",
                                class: "w-full h-full object-cover",
                                loading: "lazy",
                            }
                        } else {
                            span { class: "text-[9px] font-semibold text-white/90",
                                "{avatar_letter}"
                            }
                        }
                    }
                    span { class: "text-[11px] font-medium text-white/85 truncate",
                        "{display_name}"
                    }
                }
            }
        }
    }
}

/// Loading skeleton for PinBoardCardMosaic with varied heights
#[component]
pub fn PinBoardCardMosaicSkeleton(#[props(default)] height_variant: Option<String>) -> Element {
    let height_class = match height_variant.as_deref() {
        Some("small") => "h-32",
        Some("large") => "h-64",
        _ => "h-48",
    };
    rsx! {
        div { class: "bg-muted rounded-xl overflow-hidden animate-pulse break-inside-avoid mb-3 shadow-xs",
            div { class: "w-full {height_class} bg-gradient-to-br from-muted-foreground/10 to-muted-foreground/5" }
            if matches!(height_variant.as_deref(), Some("large")) {
                div { class: "p-3 space-y-2",
                    div { class: "h-4 w-3/4 bg-muted-foreground/10 rounded" }
                    div { class: "h-3 w-1/2 bg-muted-foreground/10 rounded" }
                }
            }
        }
    }
}

const SIZE_VARIANTS: [&str; 3] = ["small", "medium", "large"];

/// Masonry grid layout for pinboards
#[component]
pub fn PinBoardMosaicGrid(
    boards: Vec<Pinboard>,
    #[props(default)] on_board_click: Option<EventHandler<Pinboard>>,
    #[props(default)] on_zap_request: Option<EventHandler<Pinboard>>,
    #[props(default = false)] loading: bool,
    #[props(default = 8)] skeleton_count: usize,
    #[props(default)] on_load_more: Option<EventHandler<()>>,
    #[props(default = true)] has_more: bool,
    #[props(default = false)] loading_more: bool,
) -> Element {
    rsx! {
        div { class: "columns-1 sm:columns-2 md:columns-3 lg:columns-4 xl:columns-5 2xl:columns-6 gap-3",
            for (idx , board) in boards.iter().enumerate() {
                PinBoardCardMosaic {
                    key: "{board.a_tag}",
                    board: board.clone(),
                    on_click: on_board_click,
                    on_zap_request,
                    size_variant: if board.image.is_some() { None } else { Some(SIZE_VARIANTS[idx % 3].to_string()) },
                }
            }
            if loading {
                for i in 0..skeleton_count {
                    PinBoardCardMosaicSkeleton {
                        key: "mosaic-skeleton-{i}",
                        height_variant: Some(SIZE_VARIANTS[i % 3].to_string()),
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
                        "Load more boards"
                    }
                }
            }
        }
    }
}

/// Compact pinboard card for smaller displays or sidebars
#[component]
pub fn PinBoardCardCompact(board: Pinboard, #[props(default)] pin_count: Option<usize>) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(board.event.clone());
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }
    let title = board.display_title().to_string();
    let cover_image = board.image.clone();
    let naddr = board.naddr.clone();
    let pin_text = pin_count.map(|c| {
        if c == 1 {
            "1 pin".to_string()
        } else {
            format!("{c} pins")
        }
    });
    rsx! {
        Link {
            to: Route::PinBoardDetail {
                naddr: naddr.clone(),
            },
            class: "flex items-center gap-3 p-3 rounded-lg hover:bg-accent transition",
            div { class: "w-12 h-12 rounded-lg overflow-hidden bg-muted shrink-0",
                if let Some(ref img_url) = cover_image {
                    img {
                        src: "{img_url}",
                        alt: "{title}",
                        class: "w-full h-full object-cover",
                        loading: "lazy",
                    }
                } else {
                    div { class: "w-full h-full bg-gradient-to-br from-primary/30 to-purple-500/20 flex items-center justify-center",
                        PinIcon {
                            class: "w-5 h-5 text-foreground/30".to_string(),
                            filled: false,
                        }
                    }
                }
            }
            div { class: "flex-1 min-w-0",
                h4 { class: "font-medium truncate", "{title}" }
                if let Some(ref text) = pin_text {
                    p { class: "text-xs text-muted-foreground", "{text}" }
                }
            }
            ChevronRightAlt2Icon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
        }
    }
}

/// Loading skeleton for PinBoardCard
#[component]
pub fn PinBoardCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card rounded-xl border border-border overflow-hidden animate-pulse",
            div { class: "w-full h-40 bg-muted" }
            div { class: "p-3 space-y-3",
                div { class: "h-5 w-20 bg-muted rounded-full" }
                div { class: "h-4 bg-muted rounded w-full" }
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "flex items-center gap-2 pt-2 border-t border-border",
                    div { class: "w-6 h-6 rounded-full bg-muted" }
                    div { class: "h-4 w-24 bg-muted rounded" }
                }
            }
        }
    }
}

/// Loading skeleton for PinBoardCardCompact
#[component]
pub fn PinBoardCardCompactSkeleton() -> Element {
    rsx! {
        div { class: "flex items-center gap-3 p-3 animate-pulse",
            div { class: "w-12 h-12 rounded-lg bg-muted shrink-0" }
            div { class: "flex-1 space-y-2",
                div { class: "h-4 w-32 bg-muted rounded" }
                div { class: "h-3 w-16 bg-muted rounded" }
            }
        }
    }
}

/// Responsive grid for pinboards
#[component]
pub fn PinBoardGrid(
    boards: Vec<Pinboard>,
    #[props(default = false)] loading: bool,
    #[props(default = 4)] skeleton_count: usize,
) -> Element {
    rsx! {
        div { class: "grid gap-4 grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4",
            for board in boards {
                PinBoardCard { key: "{board.a_tag}", board }
            }
            if loading {
                for i in 0..skeleton_count {
                    PinBoardCardSkeleton { key: "skeleton-{i}" }
                }
            }
        }
    }
}
