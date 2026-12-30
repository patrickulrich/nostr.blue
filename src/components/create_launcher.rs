//! Global viewport-level double-arc `+` create launcher, frosted `More`
//! orb-grid sub-menu, and interactive onboarding fold-out demo.

use crate::components::icons::*;
use crate::routes::Route;
use crate::stores::back_navigation::{
    self, CreateLauncherAnchor, CreateLauncherPhase, CREATE_LAUNCHER_ANCHOR, CREATE_LAUNCHER_PHASE,
    CREATE_MENU_CUSTOMIZER_OPEN, PENDING_CREATE_MODAL,
};
use crate::stores::create_menu_store::{
    resolve_effective_menu, CreateAction, CREATE_MENU_PREFS, DEFAULT_PRIMARY_ACTIONS,
    KEYSTONE_SLOT_INDEX,
};
use dioxus::prelude::*;

/// Render the icon component for a [`CreateAction`].
pub fn render_create_action_icon(action: CreateAction, class: &str) -> Element {
    let cls = class.to_string();
    match action {
        CreateAction::Note => rsx! { MessageCircleIcon { class: cls } },
        CreateAction::Photo => rsx! { CameraIcon { class: cls } },
        CreateAction::Story => rsx! { SparklesIcon { class: cls } },
        CreateAction::Vert => rsx! { VertsIcon { class: cls } },
        CreateAction::Voice => rsx! { MicrophoneIcon { class: cls } },
        CreateAction::Poll => rsx! { PollIcon { class: cls } },
        CreateAction::Article => rsx! { BookOpenIcon { class: cls } },
        CreateAction::Video => rsx! { VideoIcon { class: cls } },
        CreateAction::Live => rsx! { LiveVideoIcon { class: cls } },
        CreateAction::Nest => rsx! { WavesIcon { class: cls } },
        CreateAction::Event => rsx! { CalendarIcon { class: cls } },
        CreateAction::Recipe => rsx! { ChefHatIcon { class: cls } },
        CreateAction::Wiki => rsx! { BookClosedIcon { class: cls } },
        CreateAction::Workout => rsx! { RunIcon { class: cls } },
        CreateAction::ZapGoal => rsx! { ZapIcon { class: cls } },
        CreateAction::Pin | CreateAction::PinBoard => rsx! { PinIcon { class: cls } },
        CreateAction::MusicTrack | CreateAction::MusicPlaylist => rsx! { MusicIcon { class: cls } },
        CreateAction::Topic => rsx! { HashIcon { class: cls } },
        CreateAction::CodeRepo | CreateAction::CodeSnippet => {
            rsx! { CodeBracketIcon { class: cls } }
        }
        CreateAction::Product => rsx! { ShoppingBagIcon { class: cls } },
        CreateAction::Radio => rsx! { RadioIcon { class: cls } },
        CreateAction::PodcastEpisode => rsx! { PodcastIcon { class: cls } },
        CreateAction::Publication => rsx! { LayersIcon { class: cls } },
        CreateAction::P2pOrder => rsx! { ArrowsExchangeIcon { class: cls } },
        CreateAction::GameListing => rsx! { GamepadIcon { class: cls } },
        CreateAction::ChessGame => rsx! { CrownIcon { class: cls } },
        CreateAction::Community => rsx! { UsersIcon { class: cls } },
        CreateAction::Channel => rsx! { MessageCircleIcon { class: cls } },
        CreateAction::Badge => rsx! { AwardIcon { class: cls } },
        CreateAction::Pack => rsx! { UsersRoundIcon { class: cls } },
        CreateAction::Nip => rsx! { FileTextIcon { class: cls } },
        CreateAction::List => rsx! { ListIcon { class: cls } },
        CreateAction::Attestation => rsx! { ShieldIcon { class: cls } },
        CreateAction::Place => rsx! { MapPinIcon { class: cls } },
        CreateAction::Highlight => rsx! { HighlighterIcon { class: cls } },
        CreateAction::Group => rsx! { UsersIcon { class: cls } },
        CreateAction::Site => rsx! { GlobeIcon { class: cls } },
        CreateAction::WebBookmark => rsx! { LinkIcon { class: cls } },
        CreateAction::DirectMessage => rsx! { MailIcon { class: cls } },
        CreateAction::MarmotGroup => rsx! { LockIcon { class: cls } },
    }
}

#[derive(Clone, Copy)]
struct OrbSlotCoords {
    outer: [(i32, i32); 4],
    inner: [(i32, i32); 3],
}

fn coords_for_anchor(anchor: CreateLauncherAnchor, is_rtl: bool) -> OrbSlotCoords {
    let base = match anchor {
        // Raised 4 + 3 double arc: inner-left & inner-right sit 18px clear above
        // the 56px bottom nav bar even with their text labels underneath.
        CreateLauncherAnchor::PhoneCenter => OrbSlotCoords {
            outer: [(-134, -150), (-48, -196), (48, -196), (134, -150)],
            inner: [(-76, -86), (0, -102), (76, -86)],
        },
        // Rightward-up 4 + 3 arc escaping the 72px compact tablet rail cleanly.
        CreateLauncherAnchor::TabletRail => OrbSlotCoords {
            outer: [(140, -198), (180, -122), (182, -40), (154, 34)],
            inner: [(66, -138), (96, -68), (82, 2)],
        },
        // Up-and-right 4 + 3 arc escaping the desktop sidebar cleanly.
        CreateLauncherAnchor::DesktopSidebar => OrbSlotCoords {
            outer: [(-66, -164), (18, -192), (102, -176), (170, -124)],
            inner: [(-34, -90), (42, -104), (118, -76)],
        },
    };
    if is_rtl {
        OrbSlotCoords {
            outer: base.outer.map(|(x, y)| (-x, y)),
            inner: base.inner.map(|(x, y)| (-x, y)),
        }
    } else {
        base
    }
}

/// Global viewport-level overlay mounted once in `Layout` for authenticated
/// users. Never clipped by sidebar scroll containers, works identically across
/// Phone (`MobileBottomBar` middle `+`), Tablet (`CompactNavRail` `+`), and
/// Desktop (`Sidebar` `+ Create`).
#[component]
pub fn CreateLauncherOverlay() -> Element {
    let navigator = navigator();
    let current_route = use_route::<Route>();
    let phase = *CREATE_LAUNCHER_PHASE.read();
    let anchor = *CREATE_LAUNCHER_ANCHOR.read();
    let prefs = CREATE_MENU_PREFS.read().clone();
    let effective = resolve_effective_menu(&prefs, &current_route);

    let is_open = phase.is_open();
    let is_arc = phase == CreateLauncherPhase::Arc;
    let is_more = phase == CreateLauncherPhase::More;
    let is_rtl = crate::stores::ui::i18n::ACTIVE_LOCALE.read().is_rtl();
    let coords = coords_for_anchor(anchor, is_rtl);

    let mut more_search = use_signal(String::new);
    let mut show_all_creators = use_signal(|| false);

    // Reset transient `More` search & disclosure state whenever the panel closes.
    use_effect(use_reactive(&is_more, move |open| {
        if !open {
            if !more_search.peek().is_empty() {
                more_search.set(String::new());
            }
            if *show_all_creators.peek() {
                show_all_creators.set(false);
            }
        }
    }));

    let all_available = CreateAction::available();
    let remaining_creators: Vec<CreateAction> = all_available
        .iter()
        .copied()
        .filter(|a| !effective.primary.contains(a) && !effective.more.contains(a))
        .collect();
    let search_q = more_search.read().trim().to_ascii_lowercase();
    let search_matches: Vec<CreateAction> = if search_q.is_empty() {
        Vec::new()
    } else {
        all_available
            .iter()
            .copied()
            .filter(|a| {
                a.label().to_ascii_lowercase().contains(&search_q)
                    || a.aria_label().to_ascii_lowercase().contains(&search_q)
                    || a.id().contains(&search_q)
            })
            .collect()
    };

    let root_classes = format!(
        "fixed top-0 start-0 w-0 h-0 z-[45] pointer-events-none {} {} {}",
        if is_open { "nb-launcher-active" } else { "" },
        if is_arc { "nb-arc-open" } else { "" },
        if is_more { "nb-more-open" } else { "" },
    );

    let anchor_style = match anchor {
        CreateLauncherAnchor::PhoneCenter => {
            "inset-inline-start: 50%; bottom: calc(38px + var(--mobile-nav-bottom-offset, 0px));"
        }
        CreateLauncherAnchor::TabletRail => {
            "inset-inline-start: calc(max(0px, (100vw - 1600px) / 2) + 36px); bottom: calc(112px + var(--persistent-player-offset, 0px));"
        }
        CreateLauncherAnchor::DesktopSidebar => {
            "inset-inline-start: calc(max(0px, (100vw - 1600px) / 2) + 130px); bottom: calc(92px + var(--persistent-player-offset, 0px));"
        }
    };

    let more_panel_style = match anchor {
        CreateLauncherAnchor::PhoneCenter => {
            "inset-inline-start: 50%; transform-origin: bottom center; bottom: calc(74px + var(--mobile-nav-bottom-offset, 0px));"
        }
        CreateLauncherAnchor::TabletRail => {
            "inset-inline-start: calc(max(0px, (100vw - 1600px) / 2) + 86px); bottom: calc(32px + var(--persistent-player-offset, 0px));"
        }
        CreateLauncherAnchor::DesktopSidebar => {
            "inset-inline-start: calc(max(0px, (100vw - 1600px) / 2) + 272px); bottom: calc(32px + var(--persistent-player-offset, 0px));"
        }
    };
    let more_panel_width = match anchor {
        CreateLauncherAnchor::PhoneCenter => "w-[min(340px,calc(100vw-1.5rem))] -ms-[min(170px,calc(50vw-0.75rem))]",
        CreateLauncherAnchor::TabletRail => "w-[310px]",
        CreateLauncherAnchor::DesktopSidebar => "w-[332px]",
    };

    let active_modal_hub: Option<back_navigation::CreateModalIntent> = [
        back_navigation::CreateModalIntent::List,
        back_navigation::CreateModalIntent::Place,
        back_navigation::CreateModalIntent::Attestation,
        back_navigation::CreateModalIntent::WebBookmark,
        back_navigation::CreateModalIntent::DirectMessage,
    ]
    .into_iter()
    .find(|intent| back_navigation::intent_matches_route(*intent, &current_route));

    let launch_action = move |action: CreateAction| {
        back_navigation::close_create_launcher();
        if let Some(intent) = action.modal_intent() {
            let has_signer = *crate::stores::nostr_client::HAS_SIGNER.peek();
            if has_signer {
                *PENDING_CREATE_MODAL.write() = Some(intent);
            }
            if active_modal_hub != Some(intent)
                && let Some(route) = action.target_route()
            {
                navigator.push(route);
            }
            return;
        }
        if let Some(route) = action.target_route() {
            navigator.push(route);
        }
    };

    // Build all 7 arc items: 3 inner (slot 4, keystone slot 5, More) + 4 outer (slots 0..4).
    let outer_orbs: [(CreateAction, (i32, i32), usize); 4] = [
        (effective.primary[0], coords.outer[0], 0),
        (effective.primary[1], coords.outer[1], 1),
        (effective.primary[2], coords.outer[2], 2),
        (effective.primary[3], coords.outer[3], 3),
    ];
    let inner_actions: [(CreateAction, (i32, i32), usize); 2] = [
        (effective.primary[4], coords.inner[0], 0),
        (effective.primary[KEYSTONE_SLOT_INDEX], coords.inner[1], 1),
    ];
    let more_coord = coords.inner[2];

    rsx! {
        div {
            class: "{root_classes}",
            role: "presentation",
            // Frosted dim scrim behind both Arc and More sub-menu
            crate::components::PopoverBackdrop {
                on_close: move |_| back_navigation::close_create_launcher(),
                z_class: "z-0".to_string(),
                class: Some("nb-launcher-scrim bg-background/70 backdrop-blur-[4px]".to_string()),
            }

            // ── Layer 1: Raised 4 + 3 Double-Arc Quick-Create Menu ──
            div {
                class: "fixed z-10 pointer-events-none",
                style: "{anchor_style}",
                role: "menu",
                aria_label: "Create new post",
                aria_hidden: !is_arc,

                // Inner slots 5 & 6 (Keystone)
                for (action, (tx, ty), idx) in inner_actions {
                    {
                        let is_ctx = effective.context_highlight == Some(action);
                        let delay_in = idx * 24;
                        let delay_out = 28 + (2 - idx) * 18;
                        let orb_ring = if is_ctx { "nb-orb-context" } else { "" };
                        let label_style = if is_ctx {
                            "bg-blue-500 text-white border border-blue-400/50 shadow-md shadow-blue-500/25"
                        } else {
                            "bg-card/95 text-foreground border border-border shadow-sm"
                        };
                        rsx! {
                            div {
                                key: "arc-inner-{action.id()}",
                                class: "nb-arc-orb-wrap left-0 top-0 select-none",
                                style: "--tx: {tx}px; --ty: {ty}px; --delay-in: {delay_in}ms; --delay-out: {delay_out}ms;",
                                button {
                                    r#type: "button",
                                    role: "menuitem",
                                    tabindex: if is_arc { "0" } else { "-1" },
                                    aria_label: "{action.aria_label()}",
                                    title: "{action.aria_label()}",
                                    class: "nb-arc-orb-btn relative w-12 h-12 rounded-full nb-orb-surface {orb_ring} {action.accent_class()} flex items-center justify-center cursor-pointer focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                                    onclick: move |e| {
                                        e.stop_propagation();
                                        launch_action(action);
                                    },
                                    {render_create_action_icon(action, "w-5 h-5")}
                                    if is_ctx {
                                        span {
                                            class: "absolute -top-1 -end-1 w-3.5 h-3.5 rounded-full bg-blue-500 ring-2 ring-background",
                                            title: "Current section shortcut",
                                        }
                                    }
                                }
                                span {
                                    class: "nb-orb-label text-xs font-medium px-2 py-0.5 rounded-full {label_style} whitespace-nowrap pointer-events-none",
                                    "{action.label()}"
                                }
                            }
                        }
                    }
                }

                // Inner slot 7: More sub-menu trigger (always pinned inner-end)
                div {
                    class: "nb-arc-orb-wrap left-0 top-0 select-none",
                    style: "--tx: {more_coord.0}px; --ty: {more_coord.1}px; --delay-in: 48ms; --delay-out: 28ms;",
                    button {
                        r#type: "button",
                        role: "menuitem",
                        tabindex: if is_arc { "0" } else { "-1" },
                        aria_label: "More post kinds",
                        title: "More post kinds",
                        class: "nb-arc-orb-btn relative w-12 h-12 rounded-full nb-orb-surface text-foreground flex items-center justify-center cursor-pointer focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                        onclick: move |e| {
                            e.stop_propagation();
                            *CREATE_LAUNCHER_PHASE.write() = CreateLauncherPhase::More;
                        },
                        GridIcon { class: "w-5 h-5".to_string() }
                    }
                    span {
                        class: "nb-orb-label text-xs font-medium px-2 py-0.5 rounded-full bg-card/95 text-foreground border border-border shadow-sm whitespace-nowrap pointer-events-none",
                        "More"
                    }
                }

                // Outer 4 slots
                for (action, (tx, ty), idx) in outer_orbs {
                    {
                        let is_ctx = effective.context_highlight == Some(action);
                        let delay_in = 45 + idx * 28;
                        let delay_out = (3 - idx) * 18;
                        let orb_ring = if is_ctx { "nb-orb-context" } else { "" };
                        let label_style = if is_ctx {
                            "bg-blue-500 text-white border border-blue-400/50 shadow-md shadow-blue-500/25"
                        } else {
                            "bg-card/95 text-foreground border border-border shadow-sm"
                        };
                        rsx! {
                            div {
                                key: "arc-outer-{action.id()}",
                                class: "nb-arc-orb-wrap left-0 top-0 select-none",
                                style: "--tx: {tx}px; --ty: {ty}px; --delay-in: {delay_in}ms; --delay-out: {delay_out}ms;",
                                button {
                                    r#type: "button",
                                    role: "menuitem",
                                    tabindex: if is_arc { "0" } else { "-1" },
                                    aria_label: "{action.aria_label()}",
                                    title: "{action.aria_label()}",
                                    class: "nb-arc-orb-btn relative w-12 h-12 rounded-full nb-orb-surface {orb_ring} {action.accent_class()} flex items-center justify-center cursor-pointer focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                                    onclick: move |e| {
                                        e.stop_propagation();
                                        launch_action(action);
                                    },
                                    {render_create_action_icon(action, "w-5 h-5")}
                                    if is_ctx {
                                        span {
                                            class: "absolute -top-1 -end-1 w-3.5 h-3.5 rounded-full bg-blue-500 ring-2 ring-background",
                                            title: "Current section shortcut",
                                        }
                                    }
                                }
                                span {
                                    class: "nb-orb-label text-xs font-medium px-2 py-0.5 rounded-full {label_style} whitespace-nowrap pointer-events-none",
                                    "{action.label()}"
                                }
                            }
                        }
                    }
                }
            }

            // ── Layer 2: Frosted Orb-Grid `More` Sub-Menu ──
            div {
                class: "nb-float-submenu fixed z-10 {more_panel_width} rounded-3xl bg-card/95 backdrop-blur-xl border border-border shadow-2xl overflow-hidden",
                style: "{more_panel_style}",
                role: "dialog",
                aria_label: "More post kinds",
                aria_hidden: !is_more,
                onclick: move |e| e.stop_propagation(),

                div { class: "flex items-center justify-between px-4 py-3 border-b border-border",
                    button {
                        r#type: "button",
                        tabindex: if is_more { "0" } else { "-1" },
                        class: "inline-flex items-center gap-1 text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                        onclick: move |_| {
                            *CREATE_LAUNCHER_PHASE.write() = CreateLauncherPhase::Arc;
                        },
                        ChevronLeftAltIcon { class: "w-4 h-4 rtl:rotate-180".to_string() }
                        span { "Back" }
                    }
                    span { class: "text-xs font-bold tracking-tight text-foreground",
                        "More to Create"
                    }
                    button {
                        r#type: "button",
                        tabindex: if is_more { "0" } else { "-1" },
                        class: "inline-flex items-center gap-1 text-xs font-semibold text-blue-500 hover:text-blue-400 transition cursor-pointer",
                        onclick: move |_| {
                            back_navigation::close_create_launcher();
                            *CREATE_MENU_CUSTOMIZER_OPEN.write() = true;
                        },
                        SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "Edit" }
                    }
                }

                // Compact frosted creator filter
                div { class: "px-3.5 py-2.5 border-b border-border/60",
                    div { class: "relative flex items-center",
                        SearchIcon { class: "w-3.5 h-3.5 text-muted-foreground absolute start-3 pointer-events-none".to_string() }
                        input {
                            r#type: "text",
                            tabindex: if is_more { "0" } else { "-1" },
                            aria_label: "Search creators",
                            placeholder: "Search creators…",
                            value: "{more_search}",
                            class: "w-full ps-8 pe-7 py-1.5 rounded-full bg-muted/60 border border-border/70 text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            oninput: move |e| more_search.set(e.value()),
                        }
                        if !more_search.read().is_empty() {
                            button {
                                r#type: "button",
                                tabindex: if is_more { "0" } else { "-1" },
                                aria_label: "Clear creator search",
                                class: "absolute end-2 p-0.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| more_search.set(String::new()),
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                }

                div { class: "max-h-[340px] overflow-y-auto scrollbar-styled",
                    if !search_q.is_empty() {
                        if search_matches.is_empty() {
                            div { class: "p-6 text-center space-y-1.5",
                                p { class: "text-xs font-medium text-foreground",
                                    "No matching creators"
                                }
                                p { class: "text-[11px] text-muted-foreground",
                                    "Try another term like note, recipe, list, or message."
                                }
                            }
                        } else {
                            div { class: "p-4 grid grid-cols-3 gap-x-3 gap-y-4",
                                for action in search_matches.iter().copied() {
                                    button {
                                        key: "more-search-{action.id()}",
                                        r#type: "button",
                                        tabindex: if is_more { "0" } else { "-1" },
                                        aria_label: "{action.aria_label()}",
                                        title: "{action.aria_label()}",
                                        class: "group flex flex-col items-center gap-1.5 cursor-pointer focus:outline-hidden",
                                        onclick: move |_| launch_action(action),
                                        span {
                                            class: "w-12 h-12 rounded-full nb-orb-surface {action.accent_class()} flex items-center justify-center group-hover:scale-110 group-hover:border-blue-500/60 group-focus-visible:ring-2 group-focus-visible:ring-blue-500 transition-transform",
                                            {render_create_action_icon(action, "w-5 h-5")}
                                        }
                                        span {
                                            class: "text-xs font-medium text-foreground truncate max-w-full",
                                            "{action.label()}"
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        if effective.more.is_empty() {
                            div { class: "px-5 py-4 text-center space-y-1.5",
                                p { class: "text-xs text-muted-foreground",
                                    "No secondary post kinds pinned."
                                }
                                button {
                                    r#type: "button",
                                    tabindex: if is_more { "0" } else { "-1" },
                                    class: "text-xs font-semibold text-blue-500 hover:underline cursor-pointer",
                                    onclick: move |_| {
                                        back_navigation::close_create_launcher();
                                        *CREATE_MENU_CUSTOMIZER_OPEN.write() = true;
                                    },
                                    "Customize your menu →"
                                }
                            }
                        } else {
                            div { class: "p-4 grid grid-cols-3 gap-x-3 gap-y-4",
                                for action in effective.more.iter().copied() {
                                    button {
                                        key: "more-{action.id()}",
                                        r#type: "button",
                                        tabindex: if is_more { "0" } else { "-1" },
                                        aria_label: "{action.aria_label()}",
                                        title: "{action.aria_label()}",
                                        class: "group flex flex-col items-center gap-1.5 cursor-pointer focus:outline-hidden",
                                        onclick: move |_| launch_action(action),
                                        span {
                                            class: "w-12 h-12 rounded-full nb-orb-surface {action.accent_class()} flex items-center justify-center group-hover:scale-110 group-hover:border-blue-500/60 group-focus-visible:ring-2 group-focus-visible:ring-blue-500 transition-transform",
                                            {render_create_action_icon(action, "w-5 h-5")}
                                        }
                                        span {
                                            class: "text-xs font-medium text-foreground truncate max-w-full",
                                            "{action.label()}"
                                        }
                                    }
                                }
                            }
                        }

                        if !remaining_creators.is_empty() {
                            div { class: "border-t border-border/60",
                                button {
                                    r#type: "button",
                                    tabindex: if is_more { "0" } else { "-1" },
                                    aria_expanded: "{*show_all_creators.read()}",
                                    class: "w-full px-4 py-2.5 flex items-center justify-between text-xs font-semibold text-muted-foreground hover:text-foreground hover:bg-accent/50 transition cursor-pointer",
                                    onclick: move |_| {
                                        let next = !*show_all_creators.peek();
                                        show_all_creators.set(next);
                                    },
                                    span { "All Creators ({remaining_creators.len()})" }
                                    if *show_all_creators.read() {
                                        ChevronUpIcon { class: "w-4 h-4".to_string() }
                                    } else {
                                        ChevronDownIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                                if *show_all_creators.read() {
                                    div { class: "px-4 pb-4 pt-1 grid grid-cols-3 gap-x-3 gap-y-4",
                                        for action in remaining_creators.iter().copied() {
                                            button {
                                                key: "more-all-{action.id()}",
                                                r#type: "button",
                                                tabindex: if is_more { "0" } else { "-1" },
                                                aria_label: "{action.aria_label()}",
                                                title: "{action.aria_label()}",
                                                class: "group flex flex-col items-center gap-1.5 cursor-pointer focus:outline-hidden",
                                                onclick: move |_| launch_action(action),
                                                span {
                                                    class: "w-12 h-12 rounded-full nb-orb-surface {action.accent_class()} flex items-center justify-center group-hover:scale-110 group-hover:border-blue-500/60 group-focus-visible:ring-2 group-focus-visible:ring-blue-500 transition-transform",
                                                    {render_create_action_icon(action, "w-5 h-5")}
                                                }
                                                span {
                                                    class: "text-xs font-medium text-foreground truncate max-w-full",
                                                    "{action.label()}"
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
}

/// Interactive fold-out `+` button demo rendered on the final step of `/welcome`
/// so new users immediately see how the double arc and context-aware keystone
/// work before entering Home.
#[component]
pub fn WelcomeCreateFoldoutDemo() -> Element {
    let mut folded_out = use_signal(|| false);
    let mut preview_section = use_signal(|| "home");

    // Auto fold-out briefly after mount so the spring animation plays on arrival.
    use_effect(move || {
        spawn(async move {
            crate::platform::timer::sleep_ms(320).await;
            folded_out.set(true);
        });
    });

    let sec = *preview_section.read();
    let ctx_action = match sec {
        "recipes" => Some(CreateAction::Recipe),
        "nests" if CreateAction::Nest.is_available() => Some(CreateAction::Nest),
        "articles" => Some(CreateAction::Article),
        _ => None,
    };

    let mut primary = DEFAULT_PRIMARY_ACTIONS;
    if let Some(a) = ctx_action {
        primary[KEYSTONE_SLOT_INDEX] = a;
    }

    let is_rtl = crate::stores::ui::i18n::ACTIVE_LOCALE.read().is_rtl();
    let coords = coords_for_anchor(CreateLauncherAnchor::PhoneCenter, is_rtl);
    let outer_orbs = [
        (primary[0], coords.outer[0], 0usize),
        (primary[1], coords.outer[1], 1),
        (primary[2], coords.outer[2], 2),
        (primary[3], coords.outer[3], 3),
    ];
    let inner_actions = [
        (primary[4], coords.inner[0], 0usize),
        (primary[KEYSTONE_SLOT_INDEX], coords.inner[1], 1),
    ];
    let more_coord = coords.inner[2];
    let is_open = *folded_out.read();

    let demo_sections: &[(&str, &str)] = if CreateAction::Nest.is_available() {
        &[("home", "Home"), ("recipes", "Recipes"), ("nests", "Nests")]
    } else {
        &[
            ("home", "Home"),
            ("recipes", "Recipes"),
            ("articles", "Articles"),
        ]
    };

    rsx! {
        div {
            class: format!(
                "relative rounded-2xl border border-border bg-muted/30 overflow-hidden pt-3.5 pb-3 px-4 flex flex-col items-center {}",
                if is_open { "nb-arc-open nb-create-trigger-open" } else { "" }
            ),
            // Preview section pills
            div { class: "flex flex-wrap items-center justify-center gap-1.5 z-20 mb-2",
                span { class: "text-xs text-muted-foreground me-1", "Preview on:" }
                for (id, label) in demo_sections.iter().copied() {
                    button {
                        key: "demo-sec-{id}",
                        r#type: "button",
                        class: if sec == id {
                            "text-xs px-2.5 py-1 rounded-full border border-blue-500 bg-blue-500/15 text-blue-500 font-semibold transition cursor-pointer"
                        } else {
                            "text-xs px-2.5 py-1 rounded-full border border-border bg-background text-muted-foreground hover:text-foreground transition cursor-pointer"
                        },
                        onclick: move |_| {
                            preview_section.set(id);
                            folded_out.set(true);
                        },
                        "{label}"
                    }
                }
            }

            // Mini bottom bar + live raised 4 + 3 arc preview
            div { class: "relative w-full max-w-[340px] h-[272px]",
                div {
                    class: "absolute start-1/2 bottom-[32px] pointer-events-none",
                    for (action, (tx, ty), idx) in inner_actions {
                        {
                            let is_ctx = ctx_action == Some(action);
                            let delay_in = idx * 24;
                            let delay_out = 24 + (2 - idx) * 16;
                            let orb_ring = if is_ctx { "nb-orb-context" } else { "" };
                            let label_style = if is_ctx {
                                "bg-blue-500 text-white border border-blue-400/50 shadow-md shadow-blue-500/25"
                            } else {
                                "bg-card/95 text-foreground border border-border shadow-sm"
                            };
                            rsx! {
                                div {
                                    key: "demo-inner-{action.id()}",
                                    class: "nb-arc-orb-wrap left-0 top-0 select-none",
                                    style: "--tx: {tx}px; --ty: {ty}px; --delay-in: {delay_in}ms; --delay-out: {delay_out}ms;",
                                    div {
                                        class: "nb-arc-orb-btn relative w-12 h-12 rounded-full nb-orb-surface {orb_ring} {action.accent_class()} flex items-center justify-center",
                                        {render_create_action_icon(action, "w-5 h-5")}
                                        if is_ctx {
                                            span { class: "absolute -top-1 -end-1 w-3.5 h-3.5 rounded-full bg-blue-500 ring-2 ring-background" }
                                        }
                                    }
                                    span {
                                        class: "nb-orb-label text-xs font-medium px-2 py-0.5 rounded-full {label_style} whitespace-nowrap",
                                        "{action.label()}"
                                    }
                                }
                            }
                        }
                    }
                    div {
                        class: "nb-arc-orb-wrap left-0 top-0 select-none",
                        style: "--tx: {more_coord.0}px; --ty: {more_coord.1}px; --delay-in: 48ms; --delay-out: 24ms;",
                        div {
                            class: "nb-arc-orb-btn relative w-12 h-12 rounded-full nb-orb-surface text-foreground flex items-center justify-center",
                            GridIcon { class: "w-5 h-5".to_string() }
                        }
                        span {
                            class: "nb-orb-label text-xs font-medium px-2 py-0.5 rounded-full bg-card/95 text-foreground border border-border shadow-sm whitespace-nowrap",
                            "More"
                        }
                    }
                    for (action, (tx, ty), idx) in outer_orbs {
                        {
                            let delay_in = 45 + idx * 28;
                            let delay_out = (3 - idx) * 16;
                            rsx! {
                                div {
                                    key: "demo-outer-{action.id()}",
                                    class: "nb-arc-orb-wrap left-0 top-0 select-none",
                                    style: "--tx: {tx}px; --ty: {ty}px; --delay-in: {delay_in}ms; --delay-out: {delay_out}ms;",
                                    div {
                                        class: "nb-arc-orb-btn relative w-12 h-12 rounded-full nb-orb-surface {action.accent_class()} flex items-center justify-center",
                                        {render_create_action_icon(action, "w-5 h-5")}
                                    }
                                    span {
                                        class: "nb-orb-label text-xs font-medium px-2 py-0.5 rounded-full bg-card/95 text-foreground border border-border shadow-sm whitespace-nowrap",
                                        "{action.label()}"
                                    }
                                }
                            }
                        }
                    }
                }

                // Mini phone bar floor with interactive blue + trigger
                div { class: "absolute bottom-0 inset-x-0 h-11 rounded-xl bg-background/95 border border-border grid grid-cols-5 items-center px-2",
                    span { class: "flex justify-center text-muted-foreground", HomeIcon { class: "w-4 h-4".to_string() } }
                    span { class: "flex justify-center text-muted-foreground", SearchIcon { class: "w-4 h-4".to_string() } }
                    div { class: "flex justify-center",
                        button {
                            r#type: "button",
                            aria_label: "Toggle create menu preview",
                            class: "-mt-4 w-12 h-12 rounded-full bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white shadow-lg shadow-blue-500/40 ring-4 ring-card flex items-center justify-center cursor-pointer active:scale-95 transition-transform",
                            onclick: move |_| {
                                let next = !*folded_out.peek();
                                folded_out.set(next);
                            },
                            span { class: "nb-create-plus-icon flex items-center justify-center",
                                PlusIcon { class: "w-6 h-6".to_string() }
                            }
                        }
                    }
                    span { class: "flex justify-center text-muted-foreground", BellIcon { class: "w-4 h-4".to_string() } }
                    span { class: "flex justify-center text-muted-foreground", MailIcon { class: "w-4 h-4".to_string() } }
                }
            }
        }
    }
}
