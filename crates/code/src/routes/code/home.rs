//! Code Home Page
//!
//! Landing page for `/code` inside `CodeHubShell`:
//! - 52px frosted header + hub rail (zero redundant page-level `+` buttons per Design System §5)
//! - `WotTogglePill` + 1-tap `"Show all"` recovery + mute/block filtering across discovery tabs
//! - Pre-filter cursor pagination so WoT/mute filtering never stalls infinite scroll
//! - Live `NewItemsNotice` subscriptions
use crate::components::code::{CodeHubShell, CodeHubTab};
use crate::components::{icons, CodeRepoCard, CodeSnippetCard, NewItemsNotice, UserAvatar};
use crate::hooks::{
    use_infinite_scroll_with_generation, use_mute_block_cache, use_new_feed_items_for_list,
    use_stale_guard, LiveSubscriptionFilter,
};
use crate::services::git_hosting::activity::{
    fetch_platform_stats, fetch_recent_global_activity, fetch_top_developers,
    fetch_trending_repositories, Activity, PlatformStats, TopDeveloper,
};
use crate::services::git_hosting::{
    fetch_recent_repositories, fetch_recent_snippets, fetch_user_repositories,
};
use crate::stores::nostr_client;
use crate::stores::social::wot_store;
use crate::utils::format::{format_npub_short, format_relative_time_or};
use crate::utils::nip34::{DisplaySnippet, Repository};
use dioxus::prelude::*;
use nostr::key::PublicKey;
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq)]
enum CodeTab {
    Repositories,
    Snippets,
    MyRepos,
    Discover,
}

const PAGE_SIZE: usize = 20;

#[component]
pub fn CodeHome() -> Element {
    let mut active_tab = use_signal(|| CodeTab::Repositories);
    let mut wot_only = use_signal(|| false);
    let wot_active = *wot_only.read();

    rsx! {
        CodeHubShell {
            active_tab: CodeHubTab::Home,
            wot_only: Some(wot_active),
            on_toggle_wot: Some(EventHandler::new(move |_| {
                wot_only.with_mut(|v| *v = !*v);
            })),
            trailing: Some(rsx! {
                Link {
                    to: crate::route_paths::nips_home(),
                    class: "hidden sm:inline-flex items-center gap-1 px-2.5 py-1.5 text-xs font-medium border border-border rounded-full hover:bg-accent transition",
                    icons::BookOpenIcon { class: "w-3.5 h-3.5".to_string() }
                    "NIPs"
                }
            }),
            div { class: "space-y-5",
                // Inner feed switcher
                div { class: "flex border-b border-border/70 -mx-1",
                    TabButton {
                        label: "Repositories",
                        active: *active_tab.read() == CodeTab::Repositories,
                        onclick: move |_| active_tab.set(CodeTab::Repositories),
                    }
                    TabButton {
                        label: "Snippets",
                        active: *active_tab.read() == CodeTab::Snippets,
                        onclick: move |_| active_tab.set(CodeTab::Snippets),
                    }
                    TabButton {
                        label: "My Repos",
                        active: *active_tab.read() == CodeTab::MyRepos,
                        onclick: move |_| active_tab.set(CodeTab::MyRepos),
                    }
                    TabButton {
                        label: "Discover",
                        active: *active_tab.read() == CodeTab::Discover,
                        onclick: move |_| active_tab.set(CodeTab::Discover),
                    }
                }

                match *active_tab.read() {
                    CodeTab::Repositories => rsx! {
                        RepositoriesTab {
                            wot_only: wot_active,
                            on_show_all: move |_| wot_only.set(false),
                        }
                    },
                    CodeTab::Snippets => rsx! {
                        SnippetsTab {
                            wot_only: wot_active,
                            on_show_all: move |_| wot_only.set(false),
                        }
                    },
                    CodeTab::MyRepos => rsx! { MyReposTab {} },
                    CodeTab::Discover => rsx! {
                        DiscoverTab {
                            wot_only: wot_active,
                            on_show_all: move |_| wot_only.set(false),
                        }
                    },
                }
            }
        }
    }
}

#[component]
fn TabButton(label: &'static str, active: bool, onclick: EventHandler<MouseEvent>) -> Element {
    let class = if active {
        "flex-1 py-2.5 text-sm font-semibold text-primary border-b-2 border-primary -mb-px cursor-pointer transition"
    } else {
        "flex-1 py-2.5 text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent -mb-px cursor-pointer transition"
    };
    rsx! {
        button { r#type: "button", class: "{class}", onclick: move |e| onclick.call(e), "{label}" }
    }
}

#[component]
fn RepositoriesTab(wot_only: bool, on_show_all: EventHandler<()>) -> Element {
    let mut repos = use_signal(Vec::<Repository>::new);
    let mut loading = use_signal(|| true);
    let mut pagination_loading = use_signal(|| false);
    let mut has_more = use_signal(|| true);
    let mut oldest_timestamp = use_signal(|| None::<u64>);
    let mut seen_ids = use_signal(HashSet::<String>::new);
    let mut fetch_error = use_signal(|| None::<String>);
    let mut settled = use_signal(|| false);
    let mut refresh_trigger = use_signal(|| 0u32);
    let list_generation = use_stale_guard();
    let (_, cached_blocked_users, _) = use_mute_block_cache();

    use_effect(move || {
        let _refresh = *refresh_trigger.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let gen_id = list_generation.bump();
        fetch_error.set(None);
        spawn(async move {
            match fetch_recent_repositories(PAGE_SIZE, None).await {
                Ok(fetched) => {
                    if list_generation.current() != gen_id {
                        return;
                    }
                    let raw_count = fetched.len();
                    if let Some(oldest) = fetched.iter().min_by_key(|r| r.created_at) {
                        oldest_timestamp.set(Some(oldest.created_at));
                    }
                    has_more.set(raw_count >= PAGE_SIZE);
                    seen_ids.set(fetched.iter().map(|r| r.event_id.clone()).collect());
                    repos.set(fetched);
                }
                Err(e) => {
                    if list_generation.current() != gen_id {
                        return;
                    }
                    fetch_error.set(Some(format!("Failed to fetch repositories: {e}")));
                }
            }
            settled.set(true);
            loading.set(false);
        });
    });

    let refresh_cb = use_callback(move |_: ()| {
        refresh_trigger.with_mut(|n| *n = n.wrapping_add(1));
    });
    let new_items = use_new_feed_items_for_list(
        ReadSignal::from(repos),
        ReadSignal::from(settled),
        list_generation,
        refresh_cb,
        Some(LiveSubscriptionFilter::Global(
            nostr::filter::Filter::new().kind(nostr::event::Kind::GitRepoAnnouncement),
        )),
        (),
        |r: &Repository| r.event_id.clone(),
        |ev: &nostr::event::Event| ev.id.to_hex(),
        |ev: &nostr::event::Event| ev.kind == nostr::event::Kind::GitRepoAnnouncement,
    );

    let load_more = move || {
        if *pagination_loading.peek() || !*has_more.peek() {
            return;
        }
        let until = (*oldest_timestamp.peek()).map(|ts| ts.saturating_sub(1));
        pagination_loading.set(true);
        let gen_id = list_generation.current();
        spawn(async move {
            match fetch_recent_repositories(PAGE_SIZE, until).await {
                Ok(fetched) => {
                    if list_generation.current() != gen_id {
                        pagination_loading.set(false);
                        return;
                    }
                    if fetched.is_empty() {
                        has_more.set(false);
                    } else {
                        let raw_count = fetched.len();
                        if let Some(oldest) = fetched.iter().min_by_key(|r| r.created_at) {
                            oldest_timestamp.set(Some(oldest.created_at));
                        }
                        repos.with_mut(|current| {
                            seen_ids.with_mut(|existing| {
                                for repo in fetched {
                                    if existing.insert(repo.event_id.clone()) {
                                        current.push(repo);
                                    }
                                }
                            });
                        });
                        has_more.set(raw_count >= PAGE_SIZE);
                    }
                }
                Err(e) => log::error!("Failed to load more repos: {e}"),
            }
            pagination_loading.set(false);
        });
    };
    let sentinel_id =
        use_infinite_scroll_with_generation(load_more, has_more, pagination_loading, list_generation);

    let blocked = cached_blocked_users.read().clone();
    let all_repos = repos.read();
    let visible_repos: Vec<Repository> = all_repos
        .iter()
        .filter(|r| {
            if let Some(ref set) = blocked
                && set.contains(&r.pubkey)
            {
                return false;
            }
            !(wot_only
                && wot_store::is_wot_active()
                && !wot_store::is_known_or_trusted(&r.pubkey))
        })
        .cloned()
        .collect();
    let total_loaded = all_repos.len();
    drop(all_repos);

    rsx! {
        div { class: "space-y-5",
            div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 flex items-start gap-3",
                div { class: "w-10 h-10 rounded-xl bg-primary/10 text-primary flex items-center justify-center shrink-0",
                    icons::GitBranchIcon { class: "w-5 h-5".to_string() }
                }
                div { class: "flex-1 min-w-0",
                    h2 { class: "font-semibold text-base text-foreground", "Decentralized Git Hosting" }
                    p { class: "text-xs sm:text-sm text-muted-foreground mt-0.5",
                        "Browse NIP-34 repositories, patches, pull requests, issues, releases, and static pages across relays."
                    }
                }
            }

            if let Some(ref err) = *fetch_error.read() {
                div { class: "p-4 bg-destructive/10 border border-destructive/20 rounded-2xl flex items-center justify-between gap-3",
                    p { class: "text-sm text-destructive", "{err}" }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 text-xs font-semibold rounded-lg bg-destructive text-destructive-foreground hover:opacity-90 transition cursor-pointer shrink-0",
                        onclick: move |_| refresh_trigger.with_mut(|n| *n = n.wrapping_add(1)),
                        "Retry"
                    }
                }
            }

            div { class: "space-y-3",
                NewItemsNotice {
                    count: *new_items.count.read(),
                    singular: "repository",
                    plural: "repositories",
                    sticky_top_class: None,
                    on_show: move |_| new_items.show.call(()),
                }
                div { class: "flex items-center justify-between",
                    h3 { class: "font-semibold text-foreground", "Recent Repositories" }
                    Link {
                        to: crate::route_paths::code_explore(),
                        class: "text-xs font-medium text-primary hover:underline",
                        "Explore all"
                    }
                }
                if *loading.read() {
                    div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                        for i in 0..4 {
                            RepoCardSkeleton { key: "{i}" }
                        }
                    }
                } else if visible_repos.is_empty() && total_loaded > 0 && wot_only {
                    div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
                        icons::ShieldIcon { class: "w-7 h-7 text-emerald-500 mx-auto".to_string() }
                        p { class: "text-sm font-medium", "No repositories from your Web of Trust in this batch." }
                        button {
                            r#type: "button",
                            class: "px-4 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| on_show_all.call(()),
                            "Show all"
                        }
                    }
                } else if visible_repos.is_empty() {
                    EmptyState {
                        title: "No repositories yet",
                        description: "Import a repository from GitHub, GitLab, or Codeberg, or create a new one from the + menu.",
                    }
                } else {
                    div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                        for repo in visible_repos {
                            CodeRepoCard {
                                key: "{repo.event_id}",
                                repo,
                                show_wot_cue: true,
                            }
                        }
                    }
                    if *has_more.read() {
                        div { id: "{sentinel_id}", class: "h-4" }
                    }
                    if *pagination_loading.read() {
                        div { class: "grid grid-cols-1 md:grid-cols-2 gap-3 mt-3",
                            for i in 0..2 {
                                RepoCardSkeleton { key: "more-{i}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn SnippetsTab(wot_only: bool, on_show_all: EventHandler<()>) -> Element {
    let mut snippets = use_signal(|| None::<Result<Vec<DisplaySnippet>, String>>);
    let mut snippet_list_sig = use_signal(Vec::<DisplaySnippet>::new);
    let mut settled = use_signal(|| false);
    let mut refresh_trigger = use_signal(|| 0u32);
    let list_generation = use_stale_guard();
    let (_, cached_blocked_users, _) = use_mute_block_cache();

    use_effect(move || {
        let _refresh = *refresh_trigger.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let gen_id = list_generation.bump();
        spawn(async move {
            let result = fetch_recent_snippets(30).await;
            if list_generation.current() != gen_id {
                return;
            }
            if let Ok(ref list) = result {
                snippet_list_sig.set(list.clone());
            }
            snippets.set(Some(result));
            settled.set(true);
        });
    });

    let refresh_cb = use_callback(move |_: ()| {
        refresh_trigger.with_mut(|n| *n = n.wrapping_add(1));
    });
    let new_items = use_new_feed_items_for_list(
        ReadSignal::from(snippet_list_sig),
        ReadSignal::from(settled),
        list_generation,
        refresh_cb,
        Some(LiveSubscriptionFilter::Global(
            nostr::filter::Filter::new().kind(nostr::event::Kind::Custom(1337)),
        )),
        (),
        |s: &DisplaySnippet| s.event_id.clone(),
        |ev: &nostr::event::Event| ev.id.to_hex(),
        |ev: &nostr::event::Event| ev.kind == nostr::event::Kind::Custom(1337),
    );

    let blocked = cached_blocked_users.read().clone();

    rsx! {
        div { class: "space-y-5",
            NewItemsNotice {
                count: *new_items.count.read(),
                singular: "snippet",
                plural: "snippets",
                sticky_top_class: None,
                on_show: move |_| new_items.show.call(()),
            }
            div { class: "flex items-center justify-between",
                h3 { class: "font-semibold text-foreground", "Recent Snippets (NIP-C0)" }
                Link {
                    to: crate::route_paths::code_snippets(),
                    class: "text-xs font-medium text-primary hover:underline",
                    "Browse by language"
                }
            }
            match &*snippets.read() {
                Some(Ok(snippet_list)) => {
                    let visible: Vec<DisplaySnippet> = snippet_list
                        .iter()
                        .filter(|s| {
                            if let Some(ref set) = blocked
                                && set.contains(&s.pubkey)
                            {
                                return false;
                            }
                            !(wot_only
                                && wot_store::is_wot_active()
                                && !wot_store::is_known_or_trusted(&s.pubkey))
                        })
                        .take(12)
                        .cloned()
                        .collect();
                    if visible.is_empty() && !snippet_list.is_empty() && wot_only {
                        rsx! {
                            div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
                                icons::ShieldIcon { class: "w-7 h-7 text-emerald-500 mx-auto".to_string() }
                                p { class: "text-sm font-medium", "No snippets from your Web of Trust yet." }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                    onclick: move |_| on_show_all.call(()),
                                    "Show all"
                                }
                            }
                        }
                    } else if visible.is_empty() {
                        rsx! {
                            EmptyState {
                                title: "No snippets yet",
                                description: "Share reusable code snippets using the + menu.",
                            }
                        }
                    } else {
                        rsx! {
                            div { class: "space-y-4",
                                for snippet in visible {
                                    CodeSnippetCard {
                                        key: "{snippet.event_id}",
                                        snippet,
                                        show_wot_cue: true,
                                    }
                                }
                            }
                        }
                    }
                }
                Some(Err(e)) => rsx! {
                    div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-6 text-center space-y-3",
                        p { class: "text-sm text-destructive", "Failed to load snippets: {e}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| refresh_trigger.with_mut(|n| *n = n.wrapping_add(1)),
                            "Retry"
                        }
                    }
                },
                None => rsx! {
                    div { class: "space-y-4",
                        for i in 0..3 {
                            SnippetCardSkeleton { key: "{i}" }
                        }
                    }
                },
            }
        }
    }
}

#[component]
fn MyReposTab() -> Element {
    use crate::stores::auth_store;
    let mut my_repos = use_signal(|| None::<Result<Vec<Repository>, String>>);
    let mut loading = use_signal(|| true);
    let mut reload_tick = use_signal(|| 0u32);

    use_effect(move || {
        let _tick = *reload_tick.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let auth = auth_store::AUTH_STATE.read();
        let pubkey_hex = auth.pubkey.clone().unwrap_or_default();
        if pubkey_hex.is_empty() {
            my_repos.set(None);
            loading.set(false);
            return;
        }
        let pubkey = match PublicKey::parse(&pubkey_hex) {
            Ok(pk) => pk,
            Err(e) => {
                my_repos.set(Some(Err(format!("Failed to parse public key: {e}"))));
                loading.set(false);
                return;
            }
        };
        my_repos.set(None);
        loading.set(true);
        spawn(async move {
            match fetch_user_repositories(&pubkey, 50).await {
                Ok(repos) => {
                    if auth_store::get_pubkey().as_deref() != Some(pubkey_hex.as_str()) {
                        return;
                    }
                    my_repos.set(Some(Ok(repos)));
                }
                Err(e) => {
                    if auth_store::get_pubkey().as_deref() != Some(pubkey_hex.as_str()) {
                        return;
                    }
                    my_repos.set(Some(Err(e)));
                }
            }
            loading.set(false);
        });
    });

    let auth = auth_store::AUTH_STATE.read();
    if !auth.is_authenticated {
        return rsx! {
            div { class: "nb-orb-surface rounded-2xl border border-border/60 p-10 text-center space-y-3",
                div { class: "w-14 h-14 mx-auto rounded-full bg-muted flex items-center justify-center",
                    icons::UserRoundIcon { class: "w-7 h-7 text-muted-foreground".to_string() }
                }
                h3 { class: "font-semibold text-base", "Sign in to view your repositories" }
                p { class: "text-sm text-muted-foreground max-w-md mx-auto",
                    "Connect with your Nostr identity to manage your repositories, issues, and releases."
                }
            }
        };
    }

    rsx! {
        div { class: "space-y-4",
            div { class: "flex items-center justify-between",
                h3 { class: "font-semibold text-foreground", "Your Repositories" }
                Link {
                    to: crate::route_paths::code_import(),
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium border border-border rounded-full hover:bg-accent transition",
                    icons::DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                    "Import Repository"
                }
            }
            if *loading.read() {
                div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                    for i in 0..4 {
                        RepoCardSkeleton { key: "{i}" }
                    }
                }
            } else {
                match &*my_repos.read() {
                    Some(Ok(repos)) if !repos.is_empty() => rsx! {
                        div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                            for repo in repos.iter() {
                                CodeRepoCard { key: "{repo.event_id}", repo: repo.clone() }
                            }
                        }
                    },
                    Some(Err(e)) => rsx! {
                        div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-6 text-center space-y-3",
                            p { class: "text-sm text-destructive", "Failed to load repositories: {e}" }
                            button {
                                r#type: "button",
                                class: "px-4 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground cursor-pointer",
                                onclick: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                                "Retry"
                            }
                        }
                    },
                    _ => rsx! {
                        EmptyState {
                            title: "No repositories yet",
                            description: "Import a repository from GitHub, GitLab, or Codeberg, or create a new one from the + menu.",
                        }
                    },
                }
            }
        }
    }
}

#[component]
fn DiscoverTab(wot_only: bool, on_show_all: EventHandler<()>) -> Element {
    let mut trending_repos = use_signal(|| None::<Result<Vec<Repository>, String>>);
    let mut top_devs = use_signal(|| None::<Result<Vec<TopDeveloper>, String>>);
    let mut global_activity = use_signal(|| None::<Result<Vec<Activity>, String>>);
    let mut stats = use_signal(|| None::<Result<PlatformStats, String>>);
    let (_, cached_blocked_users, _) = use_mute_block_cache();

    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        spawn(async move {
            let (trending_res, devs_res, activity_res, stats_res) = futures::join!(
                fetch_trending_repositories(10),
                fetch_top_developers(5),
                fetch_recent_global_activity(20),
                fetch_platform_stats(),
            );
            trending_repos.set(Some(trending_res));
            top_devs.set(Some(devs_res));
            global_activity.set(Some(activity_res));
            stats.set(Some(stats_res));
        });
    });

    let blocked = cached_blocked_users.read().clone();
    let allow_author = |pk: &str| -> bool {
        if let Some(ref set) = blocked
            && set.contains(pk)
        {
            return false;
        }
        !(wot_only && wot_store::is_wot_active() && !wot_store::is_known_or_trusted(pk))
    };

    rsx! {
        div { class: "space-y-6",
            // Platform Stats
            div { class: "space-y-3",
                h3 { class: "font-semibold flex items-center gap-2 text-foreground",
                    icons::LayersIcon { class: "w-4.5 h-4.5 text-muted-foreground".to_string() }
                    "Network Activity"
                }
                match &*stats.read() {
                    Some(Ok(s)) => rsx! {
                        div { class: "grid grid-cols-2 sm:grid-cols-4 gap-3",
                            StatCard { label: "Repositories", value: s.total_repos, icon_type: StatIcon::Repo }
                            StatCard { label: "Issues", value: s.total_issues, icon_type: StatIcon::Issue }
                            StatCard { label: "Pull Requests", value: s.total_prs, icon_type: StatIcon::PullRequest }
                            StatCard { label: "Snippets", value: s.total_snippets, icon_type: StatIcon::Snippet }
                        }
                    },
                    Some(Err(e)) => rsx! {
                        p { class: "text-xs text-muted-foreground", "Failed to load stats: {e}" }
                    },
                    None => rsx! {
                        div { class: "grid grid-cols-2 sm:grid-cols-4 gap-3",
                            for i in 0..4 {
                                div { key: "{i}", class: "rounded-2xl bg-card p-3.5 border border-border/60 animate-pulse",
                                    div { class: "h-4 bg-muted rounded w-1/2 mb-2" }
                                    div { class: "h-6 bg-muted rounded w-1/3" }
                                }
                            }
                        }
                    },
                }
            }

            // Trending Repositories
            div { class: "space-y-3",
                h3 { class: "font-semibold flex items-center gap-2 text-foreground",
                    icons::TrendingUpIcon { class: "w-4.5 h-4.5 text-muted-foreground".to_string() }
                    "Trending Repositories"
                    span { class: "text-xs text-muted-foreground font-normal", "(7d)" }
                }
                match &*trending_repos.read() {
                    Some(Ok(repos)) => {
                        let visible: Vec<Repository> = repos
                            .iter()
                            .filter(|r| allow_author(&r.pubkey))
                            .cloned()
                            .collect();
                        if visible.is_empty() && !repos.is_empty() && wot_only {
                            rsx! {
                                div { class: "nb-orb-surface rounded-2xl border border-border/60 p-6 text-center space-y-2",
                                    p { class: "text-xs text-muted-foreground", "No trending repositories from your Web of Trust." }
                                    button {
                                        r#type: "button",
                                        class: "px-3.5 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground cursor-pointer",
                                        onclick: move |_| on_show_all.call(()),
                                        "Show all"
                                    }
                                }
                            }
                        } else if visible.is_empty() {
                            rsx! {
                                EmptyState {
                                    title: "No trending repos yet",
                                    description: "Repositories appear here as they gain stars.",
                                }
                            }
                        } else {
                            rsx! {
                                div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                                    for repo in visible {
                                        CodeRepoCard { key: "{repo.event_id}", repo, show_wot_cue: true }
                                    }
                                }
                            }
                        }
                    }
                    Some(Err(e)) => rsx! {
                        p { class: "text-xs text-muted-foreground", "Failed to load trending repos: {e}" }
                    },
                    None => rsx! {
                        div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                            for i in 0..2 {
                                RepoCardSkeleton { key: "{i}" }
                            }
                        }
                    },
                }
            }

            // Top Developers
            div { class: "space-y-3",
                h3 { class: "font-semibold flex items-center gap-2 text-foreground",
                    icons::UsersRoundIcon { class: "w-4.5 h-4.5 text-muted-foreground".to_string() }
                    "Top Developers"
                    span { class: "text-xs text-muted-foreground font-normal", "(30d)" }
                }
                match &*top_devs.read() {
                    Some(Ok(devs)) => {
                        let visible: Vec<TopDeveloper> = devs
                            .iter()
                            .filter(|d| allow_author(&d.pubkey))
                            .cloned()
                            .collect();
                        if visible.is_empty() {
                            rsx! {
                                EmptyState {
                                    title: "No developer activity yet",
                                    description: "Contributors appear here as they publish repos, issues, and patches.",
                                }
                            }
                        } else {
                            rsx! {
                                div { class: "space-y-2",
                                    for (i, dev) in visible.iter().enumerate() {
                                        DeveloperCard { key: "{dev.pubkey}", rank: i + 1, developer: dev.clone() }
                                    }
                                }
                            }
                        }
                    }
                    Some(Err(e)) => rsx! {
                        p { class: "text-xs text-muted-foreground", "Failed to load developers: {e}" }
                    },
                    None => rsx! {
                        div { class: "space-y-2",
                            for i in 0..3 {
                                div { key: "{i}", class: "rounded-2xl bg-card p-4 border border-border/60 animate-pulse flex items-center gap-3",
                                    div { class: "w-10 h-10 rounded-full bg-muted" }
                                    div { class: "flex-1 space-y-2",
                                        div { class: "h-4 bg-muted rounded w-1/3" }
                                        div { class: "h-3 bg-muted rounded w-1/4" }
                                    }
                                }
                            }
                        }
                    },
                }
            }

            // Recent Global Activity
            div { class: "space-y-3",
                h3 { class: "font-semibold flex items-center gap-2 text-foreground",
                    icons::ClockIcon { class: "w-4.5 h-4.5 text-muted-foreground".to_string() }
                    "Recent Activity"
                }
                match &*global_activity.read() {
                    Some(Ok(activities)) => {
                        let visible: Vec<Activity> = activities
                            .iter()
                            .filter(|a| allow_author(&a.author))
                            .cloned()
                            .collect();
                        if visible.is_empty() {
                            rsx! {
                                EmptyState {
                                    title: "No activity yet",
                                    description: "Code activity from across relays appears here.",
                                }
                            }
                        } else {
                            rsx! {
                                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs divide-y divide-border/50 overflow-hidden",
                                    for activity in visible {
                                        ActivityRow { key: "{activity.event_id}", activity }
                                    }
                                }
                            }
                        }
                    }
                    Some(Err(e)) => rsx! {
                        p { class: "text-xs text-muted-foreground", "Failed to load activity: {e}" }
                    },
                    None => rsx! {
                        div { class: "space-y-2",
                            for i in 0..4 {
                                div { key: "{i}", class: "p-3 animate-pulse flex items-center gap-3",
                                    div { class: "w-5 h-5 rounded bg-muted" }
                                    div { class: "flex-1 h-3 bg-muted rounded w-2/3" }
                                    div { class: "h-3 bg-muted rounded w-16" }
                                }
                            }
                        }
                    },
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum StatIcon {
    Repo,
    Issue,
    PullRequest,
    Snippet,
}

#[component]
fn StatCard(label: &'static str, value: usize, icon_type: StatIcon) -> Element {
    rsx! {
        div { class: "p-3.5 rounded-2xl border border-border/60 bg-card shadow-xs",
            div { class: "flex items-center gap-2 mb-1.5",
                match icon_type {
                    StatIcon::Repo => rsx! { icons::GitBranchIcon { class: "w-4 h-4 text-blue-500".to_string() } },
                    StatIcon::Issue => rsx! { icons::IssueIcon { class: "w-4 h-4 text-emerald-500".to_string() } },
                    StatIcon::PullRequest => rsx! { icons::PullRequestIcon { class: "w-4 h-4 text-purple-500".to_string() } },
                    StatIcon::Snippet => rsx! { icons::CodeBracketIcon { class: "w-4 h-4 text-amber-500".to_string() } },
                }
                span { class: "text-xs text-muted-foreground", "{label}" }
            }
            div { class: "text-2xl font-bold tabular-nums", "{value}" }
        }
    }
}

#[component]
fn DeveloperCard(rank: usize, developer: TopDeveloper) -> Element {
    let pubkey = developer.pubkey.clone();
    let pk_req = pubkey.clone();
    use_effect(use_reactive(&pk_req, move |pk| {
        crate::stores::profiles::queue_profile_request(pk);
    }));
    let profile = crate::stores::profiles::get_cached_profile_tracked(&pubkey);
    let display_name = profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| format_npub_short(&pubkey));
    let suffix = if developer.contribution_count == 1 { "" } else { "s" };

    rsx! {
        Link {
            to: crate::route_paths::code_user_profile(&(pubkey.clone())),
            class: "p-3.5 rounded-2xl bg-card border border-border/60 shadow-xs hover:border-primary/40 transition flex items-center gap-3",
            div { class: "text-sm font-bold text-muted-foreground w-6 text-center tabular-nums", "#{rank}" }
            UserAvatar {
                picture: profile.as_ref().and_then(|p| p.picture.clone()),
                name: display_name.clone(),
                class: "w-10 h-10 rounded-full shrink-0".to_string(),
                author_pubkey: Some(pubkey.clone()),
            }
            div { class: "flex-1 min-w-0",
                div { class: "font-semibold text-sm truncate", "{display_name}" }
                div { class: "text-xs text-muted-foreground",
                    "{developer.contribution_count} contribution{suffix}"
                }
            }
            crate::components::WotAuthorCue { author_pubkey: pubkey }
        }
    }
}

#[component]
fn ActivityRow(activity: Activity) -> Element {
    let pk_req = activity.author.clone();
    use_effect(use_reactive(&pk_req, move |pk| {
        crate::stores::profiles::queue_profile_request(pk);
    }));
    let time_str = format_relative_time_or(activity.created_at, "Unknown");
    let author_name = crate::stores::profiles::get_cached_profile_tracked(&activity.author)
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| format_npub_short(&activity.author));

    rsx! {
        div { class: "px-3.5 py-2.5 hover:bg-accent/30 transition flex items-center gap-3",
            div { class: "shrink-0",
                match activity.activity_type {
                    crate::services::git_hosting::activity::ActivityType::RepoCreated => rsx! {
                        icons::GitBranchIcon { class: "w-4 h-4 text-blue-500".to_string() }
                    },
                    crate::services::git_hosting::activity::ActivityType::IssueOpened => rsx! {
                        icons::IssueIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                    },
                    crate::services::git_hosting::activity::ActivityType::PullRequestOpened => rsx! {
                        icons::PullRequestIcon { class: "w-4 h-4 text-purple-500".to_string() }
                    },
                    crate::services::git_hosting::activity::ActivityType::SnippetCreated => rsx! {
                        icons::CodeBracketIcon { class: "w-4 h-4 text-amber-500".to_string() }
                    },
                    _ => rsx! {
                        icons::ClockIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                    },
                }
            }
            div { class: "flex-1 min-w-0",
                div { class: "text-xs sm:text-sm flex items-baseline gap-1 min-w-0",
                    span { class: "font-medium shrink-0", "{author_name}" }
                    span { class: "text-muted-foreground shrink-0", "{activity.activity_type}" }
                    span { class: "font-medium truncate min-w-0", "{activity.title}" }
                }
            }
            span { class: "text-xs text-muted-foreground whitespace-nowrap shrink-0", "{time_str}" }
        }
    }
}

#[component]
fn EmptyState(title: &'static str, description: &'static str) -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-2",
            div { class: "w-14 h-14 mx-auto rounded-full bg-muted flex items-center justify-center",
                icons::BookClosedIcon { class: "w-7 h-7 text-muted-foreground".to_string() }
            }
            h3 { class: "font-semibold text-base", "{title}" }
            p { class: "text-muted-foreground text-sm max-w-md mx-auto", "{description}" }
        }
    }
}

#[component]
fn RepoCardSkeleton() -> Element {
    rsx! {
        div { class: "rounded-2xl bg-card p-4 border border-border/60 animate-pulse space-y-3",
            div { class: "flex items-start gap-3",
                div { class: "w-10 h-10 rounded-xl bg-muted" }
                div { class: "flex-1 space-y-2",
                    div { class: "h-4 bg-muted rounded w-1/3" }
                    div { class: "h-3 bg-muted rounded w-1/4" }
                }
            }
            div { class: "h-3 bg-muted rounded w-2/3" }
            div { class: "flex gap-4",
                div { class: "h-3 bg-muted rounded w-12" }
                div { class: "h-3 bg-muted rounded w-12" }
            }
        }
    }
}

#[component]
fn SnippetCardSkeleton() -> Element {
    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 overflow-hidden animate-pulse",
            div { class: "px-4 py-2.5 bg-muted/50 border-b border-border/60 flex items-center justify-between",
                div { class: "h-4 bg-muted rounded w-24" }
                div { class: "h-4 bg-muted rounded-full w-12" }
            }
            div { class: "p-4 space-y-2",
                div { class: "h-3 bg-muted rounded w-full" }
                div { class: "h-3 bg-muted rounded w-5/6" }
                div { class: "h-3 bg-muted rounded w-4/6" }
            }
        }
    }
}
