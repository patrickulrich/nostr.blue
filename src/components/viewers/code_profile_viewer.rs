//! Code User Profile Page
//!
//! Displays a user's code-specific profile at /code/profile/:pubkey
//! showing their repositories, issues, pull requests, code snippets, and NIP-5A static pages.
use super::profile::trust_sheet::{ProfileTrustBadge, ProfileTrustSheet, ReportUserModal};
use super::ViewerHeader;
use crate::components::code::{CodeIssueCard, CodePullCard, ContributionGraph};
use crate::components::{
    icons, CodeRepoCard, CodeSnippetCard, Nip05Badge, PopoverBackdrop, UserAvatar,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::Route;
use crate::services::brainstorm::PubkeyStatsResponse;
use crate::services::git_hosting::{
    fetch_user_issues, fetch_user_prs, fetch_user_repositories, fetch_user_snippets,
};
use crate::services::pages;
use crate::stores::social::wot_store;
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::format::format_npub_short;
use crate::utils::nip34::{DisplaySnippet, Issue, PullRequest, Repository};
use crate::utils::nips::nip5a::{SiteManifest, DEFAULT_GATEWAY};
use dioxus::prelude::*;
use nostr::key::PublicKey;
use nostr::nips::nip19::ToBech32;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum CodeProfileTab {
    Repositories,
    Issues,
    PullRequests,
    Snippets,
    Pages,
}

#[derive(Clone, Debug, Default)]
struct TabData {
    count: usize,
}

fn default_tab_data_map() -> HashMap<CodeProfileTab, TabData> {
    let mut map = HashMap::new();
    map.insert(CodeProfileTab::Repositories, TabData::default());
    map.insert(CodeProfileTab::Issues, TabData::default());
    map.insert(CodeProfileTab::PullRequests, TabData::default());
    map.insert(CodeProfileTab::Snippets, TabData::default());
    map.insert(CodeProfileTab::Pages, TabData::default());
    map
}

#[component]
pub fn CodeProfileViewer(pubkey: String) -> Element {
    let mut profile_data = use_signal(|| None::<profiles::Profile>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut profile_meta_error = use_signal(|| None::<String>);
    let mut active_tab = use_signal(|| CodeProfileTab::Repositories);
    let mut tab_data = use_signal(default_tab_data_map);
    let mut reload_tick = use_signal(|| 0u32);

    // Follow & moderation state
    let mut is_following = use_signal(|| false);
    let mut follow_loading = use_signal(|| false);
    let mut follow_error = use_signal(|| None::<String>);
    let mut show_trust_sheet = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);
    let mut show_more_menu = use_signal(|| false);
    let mut block_feedback = use_signal(|| None::<String>);
    let ore_stats = use_signal(|| None::<PubkeyStatsResponse>);

    // Tab content
    let mut repos = use_signal(Vec::<Repository>::new);
    let mut issues = use_signal(Vec::<Issue>::new);
    let mut prs = use_signal(Vec::<PullRequest>::new);
    let mut snippets = use_signal(Vec::<DisplaySnippet>::new);
    let mut user_pages = use_signal(Vec::<SiteManifest>::new);

    // Request staleness guards
    let request_id = use_stale_guard();
    let follow_request_id = use_stale_guard();
    let mut npub_copied = use_signal(|| false);

    let parsed_pubkey = PublicKey::parse(&pubkey).ok();
    let pubkey_hex = parsed_pubkey
        .map(|pk| pk.to_hex())
        .unwrap_or_else(|| pubkey.clone());

    let auth = auth_store::AUTH_STATE.read();
    let is_own_profile = auth
        .pubkey
        .as_ref()
        .and_then(|pk| PublicKey::parse(pk).ok())
        .and_then(|user_pk| parsed_pubkey.map(|profile_pk| user_pk == profile_pk))
        .unwrap_or(false);

    let npub_display = parsed_pubkey
        .and_then(|pk| pk.to_bech32().ok())
        .unwrap_or_default();

    let pubkey_for_load = pubkey.clone();
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let tick = *reload_tick.read();
    use_effect(use_reactive(
        (&pubkey, &client_initialized, &tick),
        move |(pk, initialized, _t)| {
            if !initialized {
                return;
            }
            profile_data.set(None);
            loading.set(true);
            error.set(None);
            active_tab.set(CodeProfileTab::Repositories);
            tab_data.set(default_tab_data_map());
            repos.set(Vec::new());
            issues.set(Vec::new());
            prs.set(Vec::new());
            snippets.set(Vec::new());
            user_pages.set(Vec::new());
            is_following.set(false);
            follow_loading.set(false);
            follow_error.set(None);
            block_feedback.set(None);
            follow_request_id.bump();
            profile_meta_error.set(None);

            let current_id = request_id.bump();

            spawn(async move {
                if request_id.current() != current_id {
                    return;
                }

                let parsed = match PublicKey::parse(&pk) {
                    Ok(pk) => pk,
                    Err(e) => {
                        if request_id.current() != current_id {
                            return;
                        }
                        error.set(Some(format!("Invalid public key: {e}")));
                        loading.set(false);
                        return;
                    }
                };
                let hex = parsed.to_hex();

                match profiles::fetch_profile(hex.clone()).await {
                    Ok(profile) => {
                        if request_id.current() != current_id {
                            return;
                        }
                        profile_data.set(Some(profile));
                    }
                    Err(e) => {
                        if request_id.current() == current_id {
                            profile_meta_error
                                .set(Some(format!("Failed to load profile metadata: {e}")));
                        }
                        log::warn!("Failed to load profile: {e}");
                    }
                }

                if auth_store::is_authenticated()
                    && let Ok(following) = nostr_client::is_following(hex.clone()).await
                {
                    if request_id.current() != current_id {
                        return;
                    }
                    is_following.set(following);
                }

                let (repos_result, issues_result, prs_result, snippets_result, pages_result) = futures::join!(
                    fetch_user_repositories(&parsed, 50),
                    fetch_user_issues(&parsed, 50),
                    fetch_user_prs(&parsed, 50),
                    fetch_user_snippets(&parsed, 50),
                    pages::fetch_all_user_pages(&hex)
                );

                if request_id.current() != current_id {
                    return;
                }

                let repo_count = repos_result.as_ref().map(|r| r.len()).unwrap_or(0);
                let issue_count = issues_result.as_ref().map(|i| i.len()).unwrap_or(0);
                let pr_count = prs_result.as_ref().map(|p| p.len()).unwrap_or(0);
                let snippet_count = snippets_result.as_ref().map(|s| s.len()).unwrap_or(0);
                let page_count = pages_result.as_ref().map(|p| p.len()).unwrap_or(0);

                if let Ok(r) = repos_result {
                    repos.set(r);
                }
                if let Ok(i) = issues_result {
                    issues.set(i);
                }
                if let Ok(p) = prs_result {
                    prs.set(p);
                }
                if let Ok(s) = snippets_result {
                    snippets.set(s);
                }
                if let Ok(pg) = pages_result {
                    user_pages.set(pg);
                }

                let mut td = default_tab_data_map();
                td.insert(CodeProfileTab::Repositories, TabData { count: repo_count });
                td.insert(CodeProfileTab::Issues, TabData { count: issue_count });
                td.insert(CodeProfileTab::PullRequests, TabData { count: pr_count });
                td.insert(CodeProfileTab::Snippets, TabData { count: snippet_count });
                td.insert(CodeProfileTab::Pages, TabData { count: page_count });
                tab_data.set(td);

                loading.set(false);
            });
        },
    ));

    let pubkey_for_follow = pubkey.clone();
    let on_follow_click = move |_| {
        if *follow_loading.peek() {
            return;
        }
        let pk = pubkey_for_follow.clone();
        let captured = follow_request_id.bump();
        follow_loading.set(true);
        follow_error.set(None);
        spawn(async move {
            let hex = PublicKey::parse(&pk).map(|k| k.to_hex()).unwrap_or(pk);
            if is_following() {
                match nostr_client::unfollow_user(hex).await {
                    Ok(()) => {
                        if follow_request_id.current() == captured {
                            is_following.set(false);
                        }
                    }
                    Err(e) => {
                        if follow_request_id.current() == captured {
                            follow_error.set(Some(format!("Failed to unfollow: {e}")));
                        }
                    }
                }
            } else {
                match nostr_client::follow_user(hex).await {
                    Ok(()) => {
                        if follow_request_id.current() == captured {
                            is_following.set(true);
                        }
                    }
                    Err(e) => {
                        if follow_request_id.current() == captured {
                            follow_error.set(Some(format!("Failed to follow: {e}")));
                        }
                    }
                }
            }
            if follow_request_id.current() == captured {
                follow_loading.set(false);
            }
        });
    };

    let npub_for_copy = npub_display.clone();
    let on_copy_npub = move |_| {
        let npub = npub_for_copy.clone();
        spawn(async move {
            if copy_to_clipboard(&npub).await.is_ok() {
                npub_copied.set(true);
                crate::platform::timer::sleep_ms(2000).await;
                npub_copied.set(false);
            }
        });
    };

    let profile = profile_data.read();
    let display_name = profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| format_npub_short(&pubkey_hex));
    let picture = profile.as_ref().and_then(|p| p.picture.clone());
    let about = profile.as_ref().and_then(|p| p.about.clone());
    let nip05 = profile.as_ref().and_then(|p| p.nip05.clone());
    let website = profile.as_ref().and_then(|p| p.website.clone());
    let lud16 = profile.as_ref().and_then(|p| p.lud16.clone());
    let banner = profile.as_ref().and_then(|p| p.banner.clone());

    let (mutual_followers, mutual_total) = if !is_own_profile && wot_store::is_wot_active() {
        wot_store::mutual_followers_of(&pubkey_hex, 3)
    } else {
        (Vec::new(), 0)
    };

    let tab_counts = tab_data.read();
    let repo_count = tab_counts
        .get(&CodeProfileTab::Repositories)
        .map(|t| t.count)
        .unwrap_or(0);
    let issue_count = tab_counts
        .get(&CodeProfileTab::Issues)
        .map(|t| t.count)
        .unwrap_or(0);
    let pr_count = tab_counts
        .get(&CodeProfileTab::PullRequests)
        .map(|t| t.count)
        .unwrap_or(0);
    let snippet_count = tab_counts
        .get(&CodeProfileTab::Snippets)
        .map(|t| t.count)
        .unwrap_or(0);
    let page_count = tab_counts
        .get(&CodeProfileTab::Pages)
        .map(|t| t.count)
        .unwrap_or(0);

    let current_tab = *active_tab.read();
    let npub_short = format_npub_short(&pubkey_hex);

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            ViewerHeader {
                back_to: Some(Route::CodeHome {}),
                back_label: "Back to Code".to_string(),
            }

            if loading() {
                div { class: "max-w-5xl mx-auto p-4 space-y-4 animate-pulse",
                    div { class: "h-36 bg-muted rounded-2xl" }
                    div { class: "flex items-center gap-4",
                        div { class: "w-20 h-20 rounded-full bg-muted" }
                        div { class: "space-y-2 flex-1",
                            div { class: "h-6 w-48 bg-muted rounded" }
                            div { class: "h-4 w-32 bg-muted rounded" }
                        }
                    }
                }
            } else if let Some(err) = error() {
                div { class: "max-w-xl mx-auto p-8",
                    div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-8 text-center space-y-4",
                        div { class: "text-destructive font-semibold text-base", "Unable to load profile" }
                        p { class: "text-sm text-muted-foreground", "{err}" }
                        div { class: "flex items-center justify-center gap-2",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 text-sm font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                onclick: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                                "Retry"
                            }
                            Link {
                                to: Route::CodeHome {},
                                class: "px-4 py-2 text-sm rounded-lg border border-border hover:bg-accent transition",
                                "Back to Code"
                            }
                        }
                    }
                }
            } else {
                div { class: "max-w-5xl mx-auto",
                    // Banner
                    if let Some(ref banner_url) = banner.as_ref().filter(|u| crate::utils::validation::safe_external_href(u).is_some()) {
                        div { class: "h-32 md:h-48 bg-muted overflow-hidden sm:rounded-b-2xl",
                            img {
                                class: "w-full h-full object-cover",
                                src: "{banner_url}",
                                alt: "Profile banner",
                                referrerpolicy: "no-referrer",
                            }
                        }
                    } else {
                        div { class: "h-32 md:h-48 bg-gradient-to-r from-primary/20 via-primary/10 to-accent sm:rounded-b-2xl" }
                    }

                    // Profile header card
                    div { class: "px-3 sm:px-4 -mt-12 md:-mt-16 relative z-10",
                        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 md:p-6",
                            div { class: "flex flex-col md:flex-row gap-4",
                                div { class: "shrink-0",
                                    UserAvatar {
                                        picture,
                                        name: display_name.clone(),
                                        class: "w-20 h-20 md:w-24 md:h-24 rounded-full border-4 border-card bg-muted".to_string(),
                                        author_pubkey: Some(pubkey_hex.clone()),
                                    }
                                }

                                div { class: "flex-1 min-w-0",
                                    div { class: "flex items-start justify-between gap-3 flex-wrap",
                                        div { class: "min-w-0 space-y-1",
                                            h1 { class: "nb-font-editorial text-xl md:text-2xl font-bold text-foreground truncate",
                                                "{display_name}"
                                            }
                                            div { class: "flex flex-wrap items-center gap-2",
                                                if let Some(ref nip05_val) = nip05 {
                                                    Nip05Badge {
                                                        pubkey: pubkey_hex.clone(),
                                                        nip05: nip05_val.clone(),
                                                        show_address: true,
                                                    }
                                                }
                                                ProfileTrustBadge {
                                                    pubkey_hex: pubkey_hex.clone(),
                                                    is_own_profile,
                                                    on_open_sheet: move |_| show_trust_sheet.set(true),
                                                }
                                            }
                                        }

                                        // Action buttons
                                        div { class: "flex items-center gap-2 shrink-0",
                                            if !is_own_profile && auth_store::is_authenticated() {
                                                button {
                                                    r#type: "button",
                                                    class: if is_following() {
                                                        "px-4 py-1.5 text-sm font-medium rounded-full border border-border hover:bg-destructive/10 hover:text-destructive hover:border-destructive transition cursor-pointer"
                                                    } else {
                                                        "px-4 py-1.5 text-sm font-semibold rounded-full bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer"
                                                    },
                                                    disabled: follow_loading(),
                                                    onclick: on_follow_click,
                                                    if follow_loading() {
                                                        "..."
                                                    } else if is_following() {
                                                        "Following"
                                                    } else {
                                                        "Follow"
                                                    }
                                                }
                                                Link {
                                                    to: Route::DMs {},
                                                    class: "p-2 rounded-full border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                                    title: "Direct Messages",
                                                    aria_label: "Direct Messages",
                                                    icons::MessageCircleIcon { class: "w-4 h-4".to_string() }
                                                }
                                                // Overflow moderation menu
                                                div { class: "relative",
                                                    button {
                                                        r#type: "button",
                                                        class: "p-2 rounded-full border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                                        aria_label: "Profile actions",
                                                        onclick: move |_| show_more_menu.toggle(),
                                                        icons::MoreHorizontalIcon { class: "w-4 h-4".to_string() }
                                                    }
                                                    if *show_more_menu.read() {
                                                        PopoverBackdrop {
                                                            on_close: move |_| show_more_menu.set(false),
                                                        }
                                                        div { class: "absolute right-0 mt-1.5 w-44 rounded-xl bg-popover text-popover-foreground border border-border shadow-xl py-1 z-50",
                                                            button {
                                                                r#type: "button",
                                                                class: "w-full px-3 py-2 text-left text-xs hover:bg-accent transition flex items-center gap-2 cursor-pointer",
                                                                onclick: move |_| {
                                                                    show_more_menu.set(false);
                                                                    show_trust_sheet.set(true);
                                                                },
                                                                icons::ShieldIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                                                                "Web of Trust details"
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "w-full px-3 py-2 text-left text-xs hover:bg-accent transition flex items-center gap-2 text-destructive cursor-pointer",
                                                                onclick: move |_| {
                                                                    show_more_menu.set(false);
                                                                    show_report_modal.set(true);
                                                                },
                                                                icons::FlagIcon { class: "w-3.5 h-3.5".to_string() }
                                                                "Report user (NIP-56)"
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "w-full px-3 py-2 text-left text-xs hover:bg-accent transition flex items-center gap-2 text-destructive cursor-pointer",
                                                                onclick: {
                                                                    let pk_block = pubkey_hex.clone();
                                                                    move |_| {
                                                                        show_more_menu.set(false);
                                                                        let pk = pk_block.clone();
                                                                        spawn(async move {
                                                                            match nostr_client::block_user(pk).await {
                                                                                Ok(()) => block_feedback.set(Some("User muted / blocked.".to_string())),
                                                                                Err(e) => block_feedback.set(Some(format!("Failed to block user: {e}"))),
                                                                            }
                                                                        });
                                                                    }
                                                                },
                                                                icons::EyeOffIcon { class: "w-3.5 h-3.5".to_string() }
                                                                "Mute / Block user"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if let Some(ref err) = *follow_error.read() {
                                        p { class: "mt-1 text-xs text-destructive", "{err}" }
                                    }
                                    if let Some(ref fb) = *block_feedback.read() {
                                        p { class: "mt-1 text-xs text-muted-foreground", "{fb}" }
                                    }

                                    // Mutual followers WoT cue
                                    if mutual_total > 0 {
                                        div { class: "mt-2 flex items-center gap-1.5 text-xs text-muted-foreground",
                                            icons::ShieldIcon { class: "w-3.5 h-3.5 text-emerald-600 dark:text-emerald-400 shrink-0".to_string() }
                                            span {
                                                {
                                                    let first = mutual_followers
                                                        .first()
                                                        .map(|pk| {
                                                            profiles::get_cached_profile_tracked(pk)
                                                                .and_then(|p| p.resolved_name())
                                                                .unwrap_or_else(|| format_npub_short(pk))
                                                        })
                                                        .unwrap_or_default();
                                                    if mutual_total == 1 {
                                                        format!("Followed by {first} in your network")
                                                    } else {
                                                        format!(
                                                            "Followed by {first} and {} others you follow",
                                                            mutual_total - 1
                                                        )
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if let Some(ref about_text) = about {
                                        p { class: "mt-2.5 text-sm text-muted-foreground line-clamp-3", "{about_text}" }
                                    }

                                    // Metadata links row
                                    div { class: "mt-3 flex flex-wrap items-center gap-3 text-sm",
                                        if let Some(ref website_url) = website.as_ref().filter(|u| crate::utils::validation::safe_external_href(u).is_some()) {
                                            a {
                                                href: "{website_url}",
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                class: "inline-flex items-center gap-1 text-primary hover:underline",
                                                icons::GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                                                {
                                                    let display_url = website_url
                                                        .trim_start_matches("https://")
                                                        .trim_start_matches("http://")
                                                        .trim_end_matches('/');
                                                    rsx! { "{display_url}" }
                                                }
                                            }
                                        }

                                        if let Some(ref ln_addr) = lud16 {
                                            span { class: "inline-flex items-center gap-1 text-muted-foreground",
                                                icons::BoltIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                                span { "{ln_addr}" }
                                            }
                                        }

                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1 text-muted-foreground hover:text-foreground transition font-mono text-xs cursor-pointer",
                                            onclick: on_copy_npub,
                                            "{npub_short}"
                                            if npub_copied() {
                                                icons::CheckIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                                            } else {
                                                icons::CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    }

                                    div { class: "mt-3",
                                        Link {
                                            to: Route::Profile {
                                                pubkey: crate::utils::nips::nip19_urls::profile_route_id(&pubkey_for_load),
                                            },
                                            class: "inline-flex items-center gap-1 text-sm font-medium text-primary hover:underline",
                                            "View Social Profile"
                                            icons::ChevronRightIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if let Some(meta_err) = profile_meta_error() {
                        div { class: "px-3 sm:px-4 mt-3",
                            div { class: "rounded-xl bg-amber-500/10 border border-amber-500/25 text-amber-700 dark:text-amber-300 text-xs px-4 py-2.5 flex items-center justify-between gap-2",
                                span { "{meta_err}" }
                                button {
                                    r#type: "button",
                                    class: "font-semibold hover:underline cursor-pointer shrink-0",
                                    onclick: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                                    "Retry"
                                }
                            }
                        }
                    }

                    // Stats row
                    div { class: "px-3 sm:px-4 mt-4",
                        div { class: "flex flex-wrap gap-2",
                            StatChip { label: "Repositories", count: repo_count, icon: "repo" }
                            StatChip { label: "Issues", count: issue_count, icon: "issue" }
                            StatChip { label: "Pull Requests", count: pr_count, icon: "pr" }
                            StatChip { label: "Snippets", count: snippet_count, icon: "snippet" }
                            StatChip { label: "Pages", count: page_count, icon: "pages" }
                        }
                    }

                    // Contribution graph
                    div { class: "px-3 sm:px-4 mt-4",
                        ContributionGraph { pubkey: pubkey.clone() }
                    }

                    // Tab bar
                    div { class: "px-3 sm:px-4 mt-4 border-b border-border",
                        div { class: "flex gap-1 overflow-x-auto scrollbar-none",
                            TabButton { label: "Repositories", count: repo_count, tab: CodeProfileTab::Repositories, active: current_tab, on_click: move |_| active_tab.set(CodeProfileTab::Repositories) }
                            TabButton { label: "Issues", count: issue_count, tab: CodeProfileTab::Issues, active: current_tab, on_click: move |_| active_tab.set(CodeProfileTab::Issues) }
                            TabButton { label: "Pull Requests", count: pr_count, tab: CodeProfileTab::PullRequests, active: current_tab, on_click: move |_| active_tab.set(CodeProfileTab::PullRequests) }
                            TabButton { label: "Snippets", count: snippet_count, tab: CodeProfileTab::Snippets, active: current_tab, on_click: move |_| active_tab.set(CodeProfileTab::Snippets) }
                            TabButton { label: "Pages", count: page_count, tab: CodeProfileTab::Pages, active: current_tab, on_click: move |_| active_tab.set(CodeProfileTab::Pages) }
                        }
                    }

                    // Tab content
                    div { class: "p-3 sm:p-4",
                        match current_tab {
                            CodeProfileTab::Repositories => rsx! {
                                if repos.read().is_empty() {
                                    EmptyTabState { label: "repositories" }
                                } else {
                                    div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                                        for repo in repos.read().iter() {
                                            CodeRepoCard {
                                                key: "{repo.naddr}",
                                                repo: repo.clone(),
                                                show_wot_cue: true,
                                            }
                                        }
                                    }
                                }
                            },
                            CodeProfileTab::Issues => rsx! {
                                if issues.read().is_empty() {
                                    EmptyTabState { label: "issues" }
                                } else {
                                    div { class: "space-y-2.5",
                                        for issue in issues.read().iter() {
                                            CodeIssueCard {
                                                key: "{issue.event_id}",
                                                issue: issue.clone(),
                                                show_wot_cue: true,
                                            }
                                        }
                                    }
                                }
                            },
                            CodeProfileTab::PullRequests => rsx! {
                                if prs.read().is_empty() {
                                    EmptyTabState { label: "pull requests" }
                                } else {
                                    div { class: "space-y-2.5",
                                        for pr in prs.read().iter() {
                                            CodePullCard {
                                                key: "{pr.event_id}",
                                                pr: pr.clone(),
                                                show_wot_cue: true,
                                            }
                                        }
                                    }
                                }
                            },
                            CodeProfileTab::Snippets => rsx! {
                                if snippets.read().is_empty() {
                                    EmptyTabState { label: "snippets" }
                                } else {
                                    div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                                        for snippet in snippets.read().iter() {
                                            CodeSnippetCard {
                                                key: "{snippet.event_id}",
                                                snippet: snippet.clone(),
                                                show_wot_cue: true,
                                            }
                                        }
                                    }
                                }
                            },
                            CodeProfileTab::Pages => rsx! {
                                if user_pages.read().is_empty() {
                                    EmptyTabState { label: "static pages" }
                                } else {
                                    div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                                        for (idx, manifest) in user_pages.read().iter().enumerate() {
                                            {
                                                let page_key = manifest
                                                    .event_id
                                                    .map(|id| id.to_hex())
                                                    .unwrap_or_else(|| format!("page-{idx}"));
                                                rsx! {
                                                    ProfilePageCard {
                                                        key: "{page_key}",
                                                        manifest: manifest.clone(),
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            },
                        }
                    }
                }
            }

            ProfileTrustSheet {
                open: show_trust_sheet,
                pubkey_hex: pubkey_hex.clone(),
                display_name: display_name.clone(),
                ore_stats,
            }
            ReportUserModal {
                open: show_report_modal,
                pubkey_hex: pubkey_hex.clone(),
                display_name,
            }
        }
    }
}

#[component]
fn ProfilePageCard(manifest: SiteManifest) -> Element {
    let url = manifest.site_url(DEFAULT_GATEWAY);
    let title = manifest
        .title
        .clone()
        .unwrap_or_else(|| manifest.d_tag.clone().unwrap_or_else(|| "Static Site".to_string()));
    let path_count = manifest.path_count();
    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 space-y-2",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2 min-w-0",
                    icons::GlobeIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                    h3 { class: "font-semibold text-sm text-foreground truncate", "{title}" }
                }
                span { class: "text-xs text-muted-foreground px-2 py-0.5 rounded-full bg-muted shrink-0 tabular-nums",
                    "{path_count} file(s)"
                }
            }
            if let Some(ref desc) = manifest.description {
                if !desc.is_empty() {
                    p { class: "text-xs text-muted-foreground line-clamp-2", "{desc}" }
                }
            }
            if let Some(href) = crate::utils::validation::safe_external_href(&url) {
                a {
                    href: "{href}",
                    target: "_blank",
                    rel: "noopener noreferrer",
                    class: "inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline truncate max-w-full",
                    icons::ExternalLinkIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                    span { class: "truncate", "{url}" }
                }
            }
        }
    }
}

#[component]
fn StatChip(label: &'static str, count: usize, icon: &'static str) -> Element {
    rsx! {
        div { class: "flex items-center gap-1.5 px-3 py-1.5 bg-muted/80 rounded-full text-xs sm:text-sm",
            match icon {
                "repo" => rsx! {
                    icons::BookClosedIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                },
                "issue" => rsx! {
                    icons::InfoCircleIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                },
                "pr" => rsx! {
                    icons::PullRequestIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                },
                "pages" => rsx! {
                    icons::GlobeIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                },
                _ => rsx! {
                    icons::CodeBracketIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                },
            }
            span { class: "font-semibold tabular-nums", "{count}" }
            span { class: "text-muted-foreground", "{label}" }
        }
    }
}

#[component]
fn TabButton(
    label: &'static str,
    count: usize,
    tab: CodeProfileTab,
    active: CodeProfileTab,
    on_click: EventHandler<MouseEvent>,
) -> Element {
    let is_active = tab == active;
    rsx! {
        button {
            r#type: "button",
            class: if is_active {
                "px-3.5 py-2.5 text-sm font-semibold text-foreground border-b-2 border-primary transition whitespace-nowrap inline-flex items-center gap-1.5 cursor-pointer"
            } else {
                "px-3.5 py-2.5 text-sm text-muted-foreground hover:text-foreground transition whitespace-nowrap inline-flex items-center gap-1.5 cursor-pointer"
            },
            onclick: move |e| on_click.call(e),
            "{label}"
            if count > 0 {
                span { class: "px-1.5 py-0.5 text-[11px] rounded-full bg-muted text-muted-foreground tabular-nums",
                    "{count}"
                }
            }
        }
    }
}

#[component]
fn EmptyTabState(label: &'static str) -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-border/60 py-12 text-center space-y-2",
            icons::FileIcon { class: "w-10 h-10 mx-auto text-muted-foreground/50".to_string() }
            p { class: "text-sm text-muted-foreground", "No {label} found" }
        }
    }
}
