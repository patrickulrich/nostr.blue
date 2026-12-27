//! Unified Code Vertical Shells & Shared Author Row
//!
//! Compliant with `docs/ui-design-system.md`:
//! - `CodeHubShell`: 52px frosted top row (`bg-background/85 backdrop-blur-md`) with
//!   `MobileMenuAvatarTrigger`, Code wordmark, desktop inline search, optional
//!   `WotTogglePill`, `PublishQueueIndicator`, overflow menu, and scrollable Row 2 hub nav rail
//!   linking every code hub destination (Home, Explore, Repositories, Snippets, Issues, PRs,
//!   Stars, Bounties, Pages, Notifications, Settings).
//! - `CodeRepoShell`: 52px frosted repository sub-page header with Back trigger, repo/page title,
//!   optional trailing actions, optional `sub_bar` (e.g. BranchSelector + FilePathBreadcrumb),
//!   and `RepoTabNav`.
//! - `CodeAuthorRow`: shared author row using `UserAvatar` + reactive `PROFILE_REGISTRY` +
//!   `format_npub_short` + optional `WotAuthorCue`.

use crate::components::code::{CodeMarkdownBody, RepoTabNav};
use crate::components::icons::{
    ArrowLeftIcon, BellIcon, BookClosedIcon, CheckCircleIcon, CloseIcon, CodeBracketIcon,
    CompassIcon, DownloadIcon, EyeOffIcon, FlagIcon, GlobeIcon, HomeIcon, IssueIcon,
    MoreHorizontalIcon, PullRequestIcon, SearchIcon, SettingsIcon, ShieldIcon, StarIcon, ZapIcon,
};
use crate::components::modal::{DialogDescription, DialogTitle, Modal, ModalSize};
use crate::components::{
    EventReactionButton, NoteFollowReportBanner, PopoverBackdrop, PublishQueueIndicator,
    UserAvatar, WotAuthorCue, WotTogglePill,
};
use crate::hooks::use_mute_block_cache;
use crate::routes::MobileMenuAvatarTrigger;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::social::wot_store::{self, TrustGroupedSegment};
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::format::format_npub_short;
use crate::utils::format_relative_time_or;
use crate::utils::nip34::{GitComment, Repository};
use crate::utils::nips::nip19_urls::profile_route_id;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::Kind;
use std::collections::HashSet;
use std::time::Duration;

/// Active section in the `/code` hub navigation rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeHubTab {
    Home,
    Explore,
    Repositories,
    Snippets,
    Issues,
    Pulls,
    Stars,
    Bounties,
    Pages,
    Notifications,
    Settings,
    Search,
}

/// Unified 52px two-row frosted header + body container for `/code` hub pages.
#[component]
pub fn CodeHubShell(
    active_tab: CodeHubTab,
    #[props(default)] wot_only: Option<bool>,
    #[props(default)] on_toggle_wot: Option<EventHandler<()>>,
    #[props(default)] initial_search: String,
    #[props(default)] on_search_change: Option<EventHandler<String>>,
    #[props(default)] trailing: Option<Element>,
    #[props(default = "max-w-6xl".to_string())] max_width: String,
    children: Element,
) -> Element {
    let navigator = use_navigator();
    let mut search_input = use_signal(move || initial_search);
    let mut overflow_open = use_signal(|| false);

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                // Row 1: 52px primary frosted bar
                div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2.5",
                    // Left: mobile drawer avatar + Code wordmark
                    div { class: "flex items-center gap-2 min-w-0 shrink-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        Link {
                            to: crate::route_paths::code_home(),
                            class: "inline-flex items-center gap-2 text-foreground hover:text-primary transition",
                            CodeBracketIcon { class: "w-5 h-5 text-primary shrink-0".to_string() }
                            span { class: "text-base font-bold tracking-tight", "Code" }
                        }
                    }

                    // Center: desktop inline search bar
                    form {
                        class: "hidden md:flex flex-1 max-w-md items-center relative",
                        onsubmit: move |evt| {
                            evt.prevent_default();
                            let q = search_input.read().trim().to_string();
                            if let Some(cb) = on_search_change {
                                cb.call(q);
                            } else {
                                navigator.push(crate::route_paths::code_search(&(q)));
                            }
                        },
                        SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 pointer-events-none".to_string() }
                        input {
                            r#type: "search",
                            class: "w-full pl-9 pr-3 py-1.5 rounded-full bg-muted/60 border border-border/70 focus:border-primary/60 focus:bg-background text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden transition",
                            placeholder: "Search repos, snippets, issues, PRs...",
                            value: "{search_input}",
                            oninput: move |evt| {
                                let val = evt.value();
                                search_input.set(val.clone());
                                if let Some(cb) = on_search_change {
                                    cb.call(val);
                                }
                            },
                        }
                    }

                    // Right cluster: optional WoT pill, trailing action, mobile search, publish queue, overflow
                    div { class: "flex items-center gap-1.5 shrink-0",
                        if let (Some(wot_active), Some(on_wot)) = (wot_only, on_toggle_wot) {
                            WotTogglePill {
                                active: wot_active,
                                compact: true,
                                on_toggle: on_wot,
                            }
                        }
                        if let Some(extra) = trailing {
                            {extra}
                        }
                        Link {
                            to: crate::route_paths::code_search(""),
                            class: "md:hidden p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition",
                            aria_label: "Search code",
                            SearchIcon { class: "w-4 h-4".to_string() }
                        }
                        div { class: "lg:hidden",
                            PublishQueueIndicator {}
                        }
                        div { class: "relative",
                            button {
                                r#type: "button",
                                class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                aria_label: "More code tools",
                                onclick: move |_| overflow_open.with_mut(|o| *o = !*o),
                                MoreHorizontalIcon { class: "w-4 h-4".to_string() }
                            }
                            if *overflow_open.read() {
                                PopoverBackdrop {
                                    on_close: move |_| overflow_open.set(false),
                                }
                                div { class: "absolute right-0 mt-2 w-56 rounded-2xl border border-border bg-popover text-popover-foreground shadow-xl py-1.5 z-50 text-sm",
                                    Link {
                                        to: crate::route_paths::code_import(),
                                        onclick: move |_| overflow_open.set(false),
                                        class: "flex items-center gap-2.5 px-3.5 py-2 hover:bg-accent transition",
                                        DownloadIcon { class: "w-4 h-4 text-primary".to_string() }
                                        span { "Import Repository" }
                                    }
                                    Link {
                                        to: crate::route_paths::code_bounties(),
                                        onclick: move |_| overflow_open.set(false),
                                        class: "flex items-center gap-2.5 px-3.5 py-2 hover:bg-accent transition",
                                        ZapIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                        span { "Bounties" }
                                    }
                                    Link {
                                        to: crate::route_paths::code_pages(),
                                        onclick: move |_| overflow_open.set(false),
                                        class: "flex items-center gap-2.5 px-3.5 py-2 hover:bg-accent transition",
                                        GlobeIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                        span { "Static Pages (NIP-5A)" }
                                    }
                                    Link {
                                        to: crate::route_paths::code_notifications(),
                                        onclick: move |_| overflow_open.set(false),
                                        class: "flex items-center gap-2.5 px-3.5 py-2 hover:bg-accent transition",
                                        BellIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                        span { "Code Notifications" }
                                    }
                                    div { class: "my-1 border-t border-border/70" }
                                    Link {
                                        to: crate::route_paths::code_settings(),
                                        onclick: move |_| overflow_open.set(false),
                                        class: "flex items-center gap-2.5 px-3.5 py-2 hover:bg-accent transition",
                                        SettingsIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                        span { "Code & GRASP Settings" }
                                    }
                                }
                            }
                        }
                    }
                }

                // Row 2: Horizontal scrollable primary navigation strip
                nav {
                    aria_label: "Code sections",
                    class: "px-3 sm:px-4 pb-2 flex items-center gap-1.5 overflow-x-auto scrollbar-hide",
                    CodeHubPill {
                        to: crate::route_paths::code_home(),
                        active: active_tab == CodeHubTab::Home,
                        label: "Home",
                        icon: rsx! { HomeIcon { class: "w-3.5 h-3.5".to_string() } },
                    }
                    CodeHubPill {
                        to: crate::route_paths::code_explore(),
                        active: active_tab == CodeHubTab::Explore,
                        label: "Explore",
                        icon: rsx! { CompassIcon { class: "w-3.5 h-3.5".to_string() } },
                    }
                    CodeHubPill {
                        to: crate::route_paths::code_repositories(),
                        active: active_tab == CodeHubTab::Repositories,
                        label: "Repositories",
                        icon: rsx! { BookClosedIcon { class: "w-3.5 h-3.5".to_string() } },
                    }
                    CodeHubPill {
                        to: crate::route_paths::code_snippets(),
                        active: active_tab == CodeHubTab::Snippets,
                        label: "Snippets",
                        icon: rsx! { CodeBracketIcon { class: "w-3.5 h-3.5".to_string() } },
                    }
                    CodeHubPill {
                        to: crate::route_paths::code_global_issues(),
                        active: active_tab == CodeHubTab::Issues,
                        label: "Issues",
                        icon: rsx! { IssueIcon { class: "w-3.5 h-3.5".to_string() } },
                    }
                    CodeHubPill {
                        to: crate::route_paths::code_global_pulls(),
                        active: active_tab == CodeHubTab::Pulls,
                        label: "Pull Requests",
                        icon: rsx! { PullRequestIcon { class: "w-3.5 h-3.5".to_string() } },
                    }
                    CodeHubPill {
                        to: crate::route_paths::code_stars(),
                        active: active_tab == CodeHubTab::Stars,
                        label: "Stars",
                        icon: rsx! { StarIcon { class: "w-3.5 h-3.5".to_string() } },
                    }
                    CodeHubPill {
                        to: crate::route_paths::code_bounties(),
                        active: active_tab == CodeHubTab::Bounties,
                        label: "Bounties",
                        icon: rsx! { ZapIcon { class: "w-3.5 h-3.5".to_string() } },
                    }
                    CodeHubPill {
                        to: crate::route_paths::code_pages(),
                        active: active_tab == CodeHubTab::Pages,
                        label: "Pages",
                        icon: rsx! { GlobeIcon { class: "w-3.5 h-3.5".to_string() } },
                    }
                    CodeHubPill {
                        to: crate::route_paths::code_notifications(),
                        active: active_tab == CodeHubTab::Notifications,
                        label: "Notifications",
                        icon: rsx! { BellIcon { class: "w-3.5 h-3.5".to_string() } },
                    }
                    CodeHubPill {
                        to: crate::route_paths::code_settings(),
                        active: active_tab == CodeHubTab::Settings,
                        label: "Settings",
                        icon: rsx! { SettingsIcon { class: "w-3.5 h-3.5".to_string() } },
                    }
                }
            }

            div { class: "{max_width} mx-auto px-3 sm:px-4 py-4",
                {children}
            }
            super::CodeKeyboardShortcuts {}
        }
    }
}

#[component]
fn CodeHubPill(
    to: crate::route_paths::RoutePath,
    active: bool,
    label: &'static str,
    icon: Element,
) -> Element {
    let cls = if active {
        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 transition"
    } else {
        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent shrink-0 transition"
    };
    rsx! {
        Link { to, class: "{cls}",
            {icon}
            span { "{label}" }
        }
    }
}

/// Unified 52px frosted header + tab navigation shell for repository sub-pages.
#[component]
pub fn CodeRepoShell(
    naddr: String,
    title: String,
    #[props(default)] subtitle: Option<String>,
    #[props(default)] title_icon: Option<Element>,
    #[props(default)] back_to: Option<crate::route_paths::RoutePath>,
    #[props(default = "Back to repository".to_string())] back_label: String,
    #[props(default)] active_tab: Option<String>,
    #[props(default = false)] is_owner: bool,
    #[props(default)] issue_count: Option<u32>,
    #[props(default)] pr_count: Option<u32>,
    #[props(default)] trailing: Option<Element>,
    #[props(default)] sub_bar: Option<Element>,
    #[props(default = "max-w-6xl".to_string())] max_width: String,
    children: Element,
) -> Element {
    let back_route = back_to.unwrap_or_else(|| crate::route_paths::address(&(naddr.clone())));
    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2.5",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        Link {
                            to: back_route,
                            class: "p-1.5 -ml-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0",
                            aria_label: "{back_label}",
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        div { class: "min-w-0",
                            div { class: "flex items-center gap-2 min-w-0",
                                if let Some(icon) = title_icon {
                                    span { class: "text-primary shrink-0", {icon} }
                                }
                                h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                                    "{title}"
                                }
                            }
                            if let Some(ref sub) = subtitle {
                                if !sub.is_empty() {
                                    p { class: "text-xs text-muted-foreground truncate leading-tight",
                                        "{sub}"
                                    }
                                }
                            }
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        if let Some(extra) = trailing {
                            {extra}
                        }
                        div { class: "lg:hidden",
                            PublishQueueIndicator {}
                        }
                    }
                }
                if let Some(bar) = sub_bar {
                    div { class: "px-3 sm:px-4 py-2 border-t border-border/50",
                        {bar}
                    }
                }
            }
            if let Some(ref tab) = active_tab {
                RepoTabNav {
                    naddr: naddr.clone(),
                    active_tab: tab.clone(),
                    issue_count,
                    pr_count,
                    is_owner,
                }
            }
            div { class: "{max_width} mx-auto px-3 sm:px-4 py-4",
                {children}
            }
            super::CodeKeyboardShortcuts {}
        }
    }
}

/// Shared author row for `/code` cards and viewers using `UserAvatar`,
/// reactive `PROFILE_REGISTRY`, `format_npub_short`, and optional `WotAuthorCue`.
#[component]
pub fn CodeAuthorRow(
    pubkey: String,
    #[props(default)] timestamp: Option<u64>,
    #[props(default = false)] show_wot_cue: bool,
    #[props(default = "w-5 h-5".to_string())] avatar_class: String,
    #[props(default)] prefix: Option<String>,
    #[props(default = true)] link_to_profile: bool,
) -> Element {
    let pk_req = pubkey.clone();
    use_effect(use_reactive(&pk_req, move |pk| {
        if !pk.is_empty() {
            profiles::queue_profile_request(pk);
        }
    }));
    let author_profile = profiles::get_cached_profile_tracked(&pubkey);
    let author_name = author_profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| format_npub_short(&pubkey));
    let route_id = profile_route_id(&pubkey);
    let pic = author_profile.as_ref().and_then(|p| p.picture.clone());
    rsx! {
        div { class: "inline-flex items-center gap-1.5 min-w-0 text-xs text-muted-foreground",
            if let Some(ref pfx) = prefix {
                span { class: "shrink-0", "{pfx}" }
            }
            if link_to_profile {
                Link {
                    to: crate::route_paths::profile(&(route_id)),
                    class: "inline-flex items-center gap-1.5 min-w-0 hover:text-foreground hover:underline transition",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    UserAvatar {
                        picture: pic,
                        name: author_name.clone(),
                        class: format!("{avatar_class} rounded-full shrink-0"),
                        author_pubkey: Some(pubkey.clone()),
                    }
                    span { class: "font-medium text-foreground/90 truncate", "{author_name}" }
                }
            } else {
                span { class: "inline-flex items-center gap-1.5 min-w-0",
                    UserAvatar {
                        picture: pic,
                        name: author_name.clone(),
                        class: format!("{avatar_class} rounded-full shrink-0"),
                        author_pubkey: Some(pubkey.clone()),
                    }
                    span { class: "font-medium text-foreground/90 truncate", "{author_name}" }
                }
            }
            if show_wot_cue {
                WotAuthorCue { author_pubkey: pubkey.clone() }
            }
            if let Some(ts) = timestamp {
                span { class: "shrink-0 text-muted-foreground/80", "·" }
                span { class: "shrink-0", {format_relative_time_or(ts, "Unknown")} }
            }
        }
    }
}

/// Compact overflow menu providing NIP-56 Report Event and Mute/Block Author
/// actions for issues, PRs, discussions, and comments.
#[component]
pub fn CodeModerationMenu(
    event_id: String,
    author_pubkey: String,
    #[props(default = false)] is_own: bool,
) -> Element {
    let has_signer = *HAS_SIGNER.read();
    let mut show_menu = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);
    let mut report_type = use_signal(|| "spam".to_string());
    let mut report_details = use_signal(String::new);
    let mut also_block = use_signal(|| false);
    let mut submitting = use_signal(|| false);
    let mut report_err = use_signal(|| None::<String>);
    let mut report_done = use_signal(|| false);
    let toast = consume_toast();

    if is_own || !has_signer || event_id.is_empty() || author_pubkey.is_empty() {
        return rsx! {};
    }

    let report_types = [
        ("spam", "Spam"),
        ("malware", "Malware / Scam"),
        ("profanity", "Abuse / Hateful Speech"),
        ("impersonation", "Impersonation"),
        ("illegal", "Illegal Content"),
        ("other", "Other"),
    ];

    let pk_block = author_pubkey.clone();
    let eid_report = event_id.clone();
    let pk_report = author_pubkey.clone();

    rsx! {
        div { class: "relative inline-flex",
            button {
                r#type: "button",
                class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                aria_label: "More actions",
                title: "Report or mute",
                onclick: move |e: MouseEvent| {
                    e.stop_propagation();
                    show_menu.toggle();
                },
                MoreHorizontalIcon { class: "w-4 h-4".to_string() }
            }
            if *show_menu.read() {
                PopoverBackdrop {
                    on_close: move |_| show_menu.set(false),
                }
                div { class: "absolute right-0 top-full mt-1 w-44 rounded-xl bg-popover text-popover-foreground border border-border shadow-xl py-1 z-50",
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left text-xs hover:bg-accent transition flex items-center gap-2 text-destructive cursor-pointer",
                        onclick: move |_| {
                            show_menu.set(false);
                            report_err.set(None);
                            report_done.set(false);
                            show_report_modal.set(true);
                        },
                        FlagIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        "Report (NIP-56)"
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left text-xs hover:bg-accent transition flex items-center gap-2 text-destructive cursor-pointer",
                        onclick: move |_| {
                            show_menu.set(false);
                            let pk = pk_block.clone();
                            let toast = toast;
                            spawn(async move {
                                match nostr_client::block_user(pk).await {
                                    Ok(()) => {
                                        toast.success(
                                            "Author muted / blocked".to_string(),
                                            ToastOptions::new().duration(Duration::from_secs(3)),
                                        );
                                    }
                                    Err(e) => {
                                        toast.error(
                                            format!("Failed to block author: {e}"),
                                            ToastOptions::new().duration(Duration::from_secs(4)),
                                        );
                                    }
                                }
                            });
                        },
                        EyeOffIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        "Mute / Block author"
                    }
                }
            }

            Modal {
                open: show_report_modal,
                size: ModalSize::Md,
                dismissible: !*submitting.read(),
                label: "Report content".to_string(),
                class: "p-6".to_string(),
                on_close: Some(EventHandler::new(move |_| {
                    show_report_modal.set(false);
                    report_err.set(None);
                    report_done.set(false);
                })),
                div { class: "flex items-center justify-between gap-2 mb-4",
                    div { class: "flex items-center gap-2",
                        FlagIcon { class: "w-5 h-5 text-destructive shrink-0".to_string() }
                        DialogTitle { class: "text-base font-bold", "Report Content (NIP-56)" }
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                        aria_label: "Close",
                        onclick: move |_| show_report_modal.set(false),
                        CloseIcon { class: "w-4 h-4".to_string() }
                    }
                }
                if *report_done.read() {
                    div { class: "p-3.5 rounded-xl bg-emerald-500/10 border border-emerald-500/25 text-emerald-700 dark:text-emerald-300 text-sm flex items-center gap-2",
                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        "NIP-56 report submitted."
                    }
                } else {
                    div { class: "space-y-4",
                        DialogDescription { class: "text-xs text-muted-foreground",
                            "Publishes a signed kind 1984 report event to relays so your Web of Trust can surface it."
                        }
                        div {
                            label { class: "block text-xs font-medium mb-1.5", "Reason" }
                            select {
                                class: "w-full px-3 py-2 bg-background border border-border rounded-lg text-sm",
                                value: "{report_type}",
                                onchange: move |e| report_type.set(e.value()),
                                for (val, lbl) in report_types {
                                    option { value: "{val}", "{lbl}" }
                                }
                            }
                        }
                        div {
                            label { class: "block text-xs font-medium mb-1.5", "Details (optional)" }
                            textarea {
                                class: "w-full px-3 py-2 bg-background border border-border rounded-lg text-sm resize-none",
                                rows: 3,
                                placeholder: "Describe the issue…",
                                value: "{report_details}",
                                oninput: move |e| report_details.set(e.value()),
                            }
                        }
                        label { class: "flex items-center gap-2 text-xs text-muted-foreground cursor-pointer",
                            input {
                                r#type: "checkbox",
                                class: "rounded border-border accent-primary",
                                checked: *also_block.read(),
                                onchange: move |e| also_block.set(e.checked()),
                            }
                            "Also mute / block this author"
                        }
                        if let Some(ref err) = *report_err.read() {
                            p { class: "text-xs text-destructive", "{err}" }
                        }
                        div { class: "flex justify-end gap-2 pt-1",
                            button {
                                r#type: "button",
                                class: "px-3.5 py-1.5 text-xs rounded-lg border border-border hover:bg-accent transition cursor-pointer",
                                disabled: *submitting.read(),
                                onclick: move |_| show_report_modal.set(false),
                                "Cancel"
                            }
                            button {
                                r#type: "button",
                                class: "px-3.5 py-1.5 text-xs font-semibold rounded-lg bg-destructive text-destructive-foreground hover:bg-destructive/90 transition disabled:opacity-50 cursor-pointer",
                                disabled: *submitting.read(),
                                onclick: move |_| {
                                    let eid = eid_report.clone();
                                    let pk = pk_report.clone();
                                    let rtype = report_type.read().clone();
                                    let detail_txt = report_details.read().trim().to_string();
                                    let do_block = *also_block.read();
                                    submitting.set(true);
                                    report_err.set(None);
                                    spawn(async move {
                                        let opt_details = (!detail_txt.is_empty()).then_some(detail_txt);
                                        match nostr_client::report_post(eid, pk.clone(), rtype, opt_details, Vec::new()).await {
                                            Ok(_) => {
                                                if do_block {
                                                    let _ = nostr_client::block_user(pk).await;
                                                }
                                                report_done.set(true);
                                                submitting.set(false);
                                                crate::platform::timer::sleep_ms(1200).await;
                                                show_report_modal.set(false);
                                                report_done.set(false);
                                            }
                                            Err(e) => {
                                                report_err.set(Some(format!("Report failed: {e}")));
                                                submitting.set(false);
                                            }
                                        }
                                    });
                                },
                                if *submitting.read() { "Submitting…" } else { "Submit Report" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Shared Web-of-Trust-aware comment thread for issues, pull requests, and discussions.
#[component]
pub fn CodeCommentThread(
    comments: Vec<GitComment>,
    root_author_pubkey: String,
    #[props(default = None)] repo: Option<Repository>,
    #[props(default = false)] show_reactions: bool,
) -> Element {
    let mut revealed_ids = use_signal(HashSet::<String>::new);
    let (cached_muted_posts, cached_blocked_users, _) = use_mute_block_cache();
    let muted_posts = cached_muted_posts.read().clone();
    let blocked_users = cached_blocked_users.read().clone();
    let my_pk = auth_store::get_pubkey();

    let visible_comments: Vec<GitComment> = comments
        .into_iter()
        .filter(|c| {
            if let Some(ref muted) = muted_posts
                && muted.contains(&c.event_id)
            {
                return false;
            }
            if let Some(ref blocked) = blocked_users
                && blocked.contains(&c.pubkey)
            {
                return false;
            }
            true
        })
        .collect();

    if visible_comments.is_empty() {
        return rsx! {
            p { class: "text-sm text-muted-foreground text-center py-6",
                "No comments yet. Be the first to comment!"
            }
        };
    }

    let mut vouched = HashSet::<String>::new();
    vouched.insert(root_author_pubkey.to_ascii_lowercase());
    if let Some(ref me) = my_pk {
        vouched.insert(me.to_ascii_lowercase());
    }
    if let Some(ref r) = repo {
        vouched.insert(r.pubkey.to_ascii_lowercase());
        for m in &r.maintainers {
            vouched.insert(m.to_ascii_lowercase());
        }
    }

    let wot_active = wot_store::is_wot_active();
    let revealed = revealed_ids.read().clone();
    let segments = wot_store::group_outside_network_runs(
        visible_comments,
        wot_active,
        &revealed,
        &vouched,
        |c| c.event_id.clone(),
        |c| c.pubkey.clone(),
        |_| Kind::Comment,
        |author| !wot_store::is_known_or_trusted(author),
    );

    rsx! {
        div { class: "space-y-3",
            for (seg_idx, segment) in segments.into_iter().enumerate() {
                match segment {
                    TrustGroupedSegment::Visible(comment) => rsx! {
                        CodeCommentCard {
                            key: "{comment.event_id}",
                            comment,
                            repo: repo.clone(),
                            show_reactions,
                            my_pubkey: my_pk.clone(),
                        }
                    },
                    TrustGroupedSegment::CollapsedOutside(hidden) => {
                        let count = hidden.len();
                        let ids_to_reveal: Vec<String> = hidden.iter().map(|c| c.event_id.clone()).collect();
                        let plural = if count == 1 { "" } else { "s" };
                        rsx! {
                            div { key: "collapsed-{seg_idx}", class: "flex justify-center py-1",
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted/80 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/60 transition cursor-pointer",
                                    onclick: move |_| {
                                        let mut set = revealed_ids.write();
                                        for id in &ids_to_reveal {
                                            set.insert(id.clone());
                                        }
                                    },
                                    ShieldIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                    "Show {count} outside-network comment{plural}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn CodeCommentCard(
    comment: GitComment,
    #[props(default = None)] repo: Option<Repository>,
    #[props(default = false)] show_reactions: bool,
    #[props(default = None)] my_pubkey: Option<String>,
) -> Element {
    let has_signer = *HAS_SIGNER.read();
    let pk_for_req = comment.pubkey.clone();
    use_effect(use_reactive(&pk_for_req, move |pk| {
        profiles::queue_profile_request(pk);
    }));
    let author_profile = profiles::get_cached_profile_tracked(&comment.pubkey);
    let author_name = author_profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| format_npub_short(&comment.pubkey));
    let is_own = my_pubkey
        .as_deref()
        .is_some_and(|me| me.eq_ignore_ascii_case(&comment.pubkey));

    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden",
            NoteFollowReportBanner { event_id: comment.event_id.clone() }
            div { class: "p-4 space-y-2.5",
                div { class: "flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 flex-wrap min-w-0",
                        Link {
                            to: crate::route_paths::profile(&(profile_route_id(&comment.pubkey))),
                            class: "inline-flex items-center gap-2 hover:underline min-w-0",
                            UserAvatar {
                                picture: author_profile.as_ref().and_then(|p| p.picture.clone()),
                                name: author_name.clone(),
                                class: "w-5 h-5 rounded-full shrink-0".to_string(),
                                author_pubkey: Some(comment.pubkey.clone()),
                            }
                            span { class: "text-sm font-medium truncate", "{author_name}" }
                        }
                        WotAuthorCue { author_pubkey: comment.pubkey.clone() }
                        if let Some(ref r) = repo {
                            if let Some(role) = crate::utils::permissions::user_role_label(&comment.pubkey, r) {
                                span {
                                    class: if role == "Owner" {
                                        "px-1.5 py-0.5 text-[11px] rounded-full bg-purple-500/10 text-purple-600 dark:text-purple-400 border border-purple-500/20"
                                    } else {
                                        "px-1.5 py-0.5 text-[11px] rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400 border border-blue-500/20"
                                    },
                                    "{role}"
                                }
                            }
                        }
                        span { class: "text-xs text-muted-foreground",
                            {format_relative_time_or(comment.created_at, "Unknown")}
                        }
                    }
                    CodeModerationMenu {
                        event_id: comment.event_id.clone(),
                        author_pubkey: comment.pubkey.clone(),
                        is_own,
                    }
                }
                CodeMarkdownBody { content: comment.content.clone() }
                if show_reactions {
                    div { class: "pt-1",
                        EventReactionButton {
                            event_id: comment.event_id.clone(),
                            author_pubkey: comment.pubkey.clone(),
                            has_signer,
                        }
                    }
                }
            }
        }
    }
}
