use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{ShieldIcon, XMarkAlt3Icon};
use crate::components::modal::ModalSize;
use crate::components::Modal;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::platform::timestamp::now_secs;
use crate::services::social_graph::{self, ProfileMetadata};
use crate::stores::social::wot_store::{self, TrustVerdict};
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowersTab {
    Following,
    Followers,
}

#[derive(Props, Clone, PartialEq)]
pub struct FollowersModalProps {
    pub pubkey: String,
    pub initial_tab: FollowersTab,
    #[props(default = false)]
    pub initial_wot_only: bool,
    pub open: Signal<bool>,
}

#[derive(Debug, Clone)]
struct UserEntry {
    pubkey: String,
    display_name: String,
    picture: Option<String>,
    npub: String,
}

fn get_display_name_from_metadata(meta: &ProfileMetadata) -> String {
    if let Some(name) = &meta.display_name
        && !name.trim().is_empty()
    {
        return name.clone();
    }
    if let Some(name) = &meta.name
        && !name.trim().is_empty()
    {
        return name.clone();
    }
    format_npub_short(&meta.pubkey)
}

fn get_display_name_from_profile(profile: &profiles::Profile) -> String {
    profile
        .resolved_name()
        .unwrap_or_else(|| format_npub_short(&profile.pubkey))
}

fn get_picture_from_metadata(meta: &ProfileMetadata) -> Option<String> {
    meta.picture
        .as_ref()
        .filter(|p| !p.trim().is_empty())
        .cloned()
}

fn trust_rank_priority(pubkey: &str) -> u8 {
    match wot_store::get_trust_snapshot(pubkey).verdict(wot_store::configured_min_score()) {
        TrustVerdict::SelfUser => 0,
        TrustVerdict::DirectFollow { .. } => 1,
        TrustVerdict::SecondHop { .. } => 2,
        TrustVerdict::Nip85Trusted { .. } => 3,
        TrustVerdict::BelowThreshold { .. } => 4,
        TrustVerdict::OutsideNetwork | TrustVerdict::Inactive => 5,
    }
}

#[component]
pub fn FollowersModal(props: FollowersModalProps) -> Element {
    let modal_shown = use_signal(|| true);
    let mut open = props.open;

    let mut active_tab = use_signal(|| props.initial_tab);
    let mut wot_only = use_signal(|| props.initial_wot_only);
    let mut following_entries = use_signal(Vec::<UserEntry>::new);
    let mut followers_entries = use_signal(Vec::<UserEntry>::new);
    let mut mutual_entries = use_signal(Vec::<UserEntry>::new);
    let mut following_total = use_signal(|| 0i64);
    let mut followers_total = use_signal(|| 0i64);
    let mut following_loaded = use_signal(|| 0i64);
    let mut followers_loaded = use_signal(|| 0i64);
    let mut loading = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let guard = use_stale_guard();

    let hex_pubkey = crate::utils::nips::nip19::parse_pubkey(&props.pubkey)
        .map(|pk| pk.to_hex())
        .unwrap_or_else(|| props.pubkey.clone());

    let hex_for_following_tab = hex_pubkey.clone();
    let hex_for_followers_tab = hex_pubkey.clone();
    let hex_for_load_more = hex_pubkey.clone();
    let hex_for_retry = hex_pubkey.clone();

    let is_open_for_effect = *open.read();
    let pubkey_for_effect = props.pubkey.clone();
    let initial_tab_for_effect = props.initial_tab;
    let initial_wot_for_effect = props.initial_wot_only;

    use_effect(use_reactive!(|(
        is_open_for_effect,
        pubkey_for_effect,
        initial_tab_for_effect,
        initial_wot_for_effect,
    )| {
        if !is_open_for_effect {
            return;
        }
        let stamp = guard.bump();
        active_tab.set(initial_tab_for_effect);
        wot_only.set(initial_wot_for_effect && wot_store::is_wot_active());
        following_entries.set(Vec::new());
        followers_entries.set(Vec::new());
        mutual_entries.set(Vec::new());
        following_total.set(0);
        followers_total.set(0);
        following_loaded.set(0);
        followers_loaded.set(0);
        error.set(None);

        let hex = crate::utils::nips::nip19::parse_pubkey(&pubkey_for_effect)
            .map(|pk| pk.to_hex())
            .unwrap_or_else(|| pubkey_for_effect.clone());
        let tab = initial_tab_for_effect;

        // Immediately hydrate local WoT mutual followers (0 network latency).
        if wot_store::is_wot_active() {
            let (mutual_pks, _) = wot_store::mutual_followers_of(&hex, 64);
            if !mutual_pks.is_empty() {
                spawn(async move {
                    let resolved = resolve_pubkeys(mutual_pks).await;
                    if !guard.is_stale(stamp) {
                        mutual_entries.set(resolved);
                    }
                });
            }
        }

        spawn(async move {
            loading.set(true);
            let fetch_follows = matches!(tab, FollowersTab::Following);
            let fetch_followers = matches!(tab, FollowersTab::Followers);

            match social_graph::fetch_social_graph(
                &hex,
                if fetch_follows { 100 } else { 0 },
                0,
                if fetch_followers { 100 } else { 0 },
                0,
            )
            .await
            {
                Ok(response) => {
                    if guard.is_stale(stamp) {
                        return;
                    }
                    if fetch_follows {
                        following_total.set(response.follows.count);
                        following_loaded.set(response.follows.pubkeys.len() as i64);
                        let entries = resolve_pubkeys(response.follows.pubkeys).await;
                        if !guard.is_stale(stamp) {
                            following_entries.set(entries);
                        }
                    }
                    if fetch_followers {
                        followers_total.set(response.followers.count);
                        followers_loaded.set(response.followers.pubkeys.len() as i64);
                        let entries = resolve_pubkeys(response.followers.pubkeys).await;
                        if !guard.is_stale(stamp) {
                            followers_entries.set(entries);
                        }
                    }
                }
                Err(e) => {
                    if guard.is_stale(stamp) {
                        return;
                    }
                    log::error!("Failed to fetch social graph: {}", e);
                    error.set(Some("Failed to load data. Please try again.".to_string()));
                }
            }

            if !guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    }));

    if !*open.read() {
        return rsx! {};
    }

    let wot_active = wot_store::is_wot_active();
    let filter_wot = *wot_only.read() && wot_active;
    let current_tab = *active_tab.read();

    let mut current_entries: Vec<UserEntry> = match current_tab {
        FollowersTab::Following => following_entries.read().clone(),
        FollowersTab::Followers => {
            let mut list = followers_entries.read().clone();
            if filter_wot {
                let mut seen: HashSet<String> = list.iter().map(|e| e.pubkey.clone()).collect();
                for m in mutual_entries.read().iter() {
                    if seen.insert(m.pubkey.clone()) {
                        list.push(m.clone());
                    }
                }
            }
            list
        }
    };

    if wot_active {
        if filter_wot {
            current_entries.retain(|entry| {
                let verdict = wot_store::get_trust_snapshot(&entry.pubkey)
                    .verdict(wot_store::configured_min_score());
                verdict.is_known() == Some(true)
            });
        }
        // Surface direct follows and 2nd-hop trusted accounts first.
        current_entries.sort_compact_by_key(|entry| trust_rank_priority(&entry.pubkey));
    }

    let (current_total, current_loaded) = match current_tab {
        FollowersTab::Following => (*following_total.read(), *following_loaded.read()),
        FollowersTab::Followers => (*followers_total.read(), *followers_loaded.read()),
    };
    let has_more = !filter_wot && current_loaded > 0 && current_total > current_loaded;

    let following_count_str = if *following_total.read() > 0 {
        format!(" ({})", *following_total.read())
    } else {
        String::new()
    };
    let followers_count_str = if *followers_total.read() > 0 {
        format!(" ({})", *followers_total.read())
    } else {
        String::new()
    };

    rsx! {
        Modal {
            open: modal_shown,
            size: ModalSize::Lg,
            label: "Following and followers".to_string(),
            class: "max-h-[85vh] flex flex-col".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                open.set(false);
            })),
            // Header with tabs
            div { class: "flex items-center justify-between border-b border-border px-4 pt-4",
                div { class: "flex gap-1",
                    button {
                        r#type: "button",
                        class: if matches!(current_tab, FollowersTab::Following) {
                            "px-4 py-2 text-sm font-semibold border-b-2 border-primary text-foreground cursor-pointer"
                        } else {
                            "px-4 py-2 text-sm font-semibold border-b-2 border-transparent text-muted-foreground hover:text-foreground transition cursor-pointer"
                        },
                        onclick: move |_| {
                            active_tab.set(FollowersTab::Following);
                            if *following_total.read() == 0 && following_entries.read().is_empty() {
                                let stamp = guard.bump();
                                error.set(None);
                                let hex = hex_for_following_tab.clone();
                                loading.set(true);
                                spawn(async move {
                                    match social_graph::fetch_social_graph(&hex, 100, 0, 0, 0).await {
                                        Ok(response) => {
                                            if guard.is_stale(stamp) {
                                                return;
                                            }
                                            following_total.set(response.follows.count);
                                            following_loaded.set(response.follows.pubkeys.len() as i64);
                                            let entries = resolve_pubkeys(response.follows.pubkeys).await;
                                            if !guard.is_stale(stamp) {
                                                following_entries.set(entries);
                                            }
                                        }
                                        Err(e) => {
                                            if !guard.is_stale(stamp) {
                                                log::error!("Failed to fetch following: {}", e);
                                                error.set(Some("Failed to load following list.".to_string()));
                                            }
                                        }
                                    }
                                    if !guard.is_stale(stamp) {
                                        loading.set(false);
                                    }
                                });
                            }
                        },
                        "Following{following_count_str}"
                    }
                    button {
                        r#type: "button",
                        class: if matches!(current_tab, FollowersTab::Followers) {
                            "px-4 py-2 text-sm font-semibold border-b-2 border-primary text-foreground cursor-pointer"
                        } else {
                            "px-4 py-2 text-sm font-semibold border-b-2 border-transparent text-muted-foreground hover:text-foreground transition cursor-pointer"
                        },
                        onclick: move |_| {
                            active_tab.set(FollowersTab::Followers);
                            if *followers_total.read() == 0 && followers_entries.read().is_empty() {
                                let stamp = guard.bump();
                                error.set(None);
                                let hex = hex_for_followers_tab.clone();
                                loading.set(true);
                                spawn(async move {
                                    match social_graph::fetch_social_graph(&hex, 0, 0, 100, 0).await {
                                        Ok(response) => {
                                            if guard.is_stale(stamp) {
                                                return;
                                            }
                                            followers_total.set(response.followers.count);
                                            followers_loaded.set(response.followers.pubkeys.len() as i64);
                                            let entries = resolve_pubkeys(response.followers.pubkeys).await;
                                            if !guard.is_stale(stamp) {
                                                followers_entries.set(entries);
                                            }
                                        }
                                        Err(e) => {
                                            if !guard.is_stale(stamp) {
                                                log::error!("Failed to fetch followers: {}", e);
                                                error.set(Some("Failed to load followers list.".to_string()));
                                            }
                                        }
                                    }
                                    if !guard.is_stale(stamp) {
                                        loading.set(false);
                                    }
                                });
                            }
                        },
                        "Followers{followers_count_str}"
                    }
                }
                button {
                    r#type: "button",
                    class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                    aria_label: "Close",
                    onclick: move |_| open.set(false),
                    XMarkAlt3Icon { class: "w-5 h-5".to_string() }
                }
            }

            // WoT Filter Bar ("All" | "Known by you")
            if wot_active {
                div { class: "flex items-center gap-2 px-4 py-2.5 border-b border-border/70 bg-muted/20",
                    button {
                        r#type: "button",
                        class: if !filter_wot {
                            "px-3 py-1 rounded-full text-xs font-semibold bg-primary/15 text-primary transition cursor-pointer"
                        } else {
                            "px-3 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                        },
                        onclick: move |_| wot_only.set(false),
                        "All"
                    }
                    button {
                        r#type: "button",
                        class: if filter_wot {
                            "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-semibold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border border-emerald-500/30 transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent border border-transparent transition cursor-pointer"
                        },
                        onclick: move |_| wot_only.set(true),
                        ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                        "Known by you"
                    }
                }
            }

            // User list
            div { class: "flex-1 overflow-y-auto scrollbar-styled",
                if let Some(err) = error.read().as_ref() && current_entries.is_empty() {
                    div { class: "flex flex-col items-center justify-center py-12 gap-3",
                        p { class: "text-destructive text-sm text-center px-4", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-sm border border-border rounded-lg hover:bg-accent transition cursor-pointer",
                            onclick: move |_| {
                                let stamp = guard.bump();
                                error.set(None);
                                let hex = hex_for_retry.clone();
                                let tab = *active_tab.read();
                                loading.set(true);
                                spawn(async move {
                                    let fetch_follows = matches!(tab, FollowersTab::Following);
                                    let fetch_followers = matches!(tab, FollowersTab::Followers);
                                    match social_graph::fetch_social_graph(
                                        &hex,
                                        if fetch_follows { 100 } else { 0 },
                                        0,
                                        if fetch_followers { 100 } else { 0 },
                                        0,
                                    )
                                    .await
                                    {
                                        Ok(response) => {
                                            if guard.is_stale(stamp) {
                                                return;
                                            }
                                            if fetch_follows {
                                                following_total.set(response.follows.count);
                                                following_loaded.set(response.follows.pubkeys.len() as i64);
                                                let entries = resolve_pubkeys(response.follows.pubkeys).await;
                                                if !guard.is_stale(stamp) {
                                                    following_entries.set(entries);
                                                }
                                            }
                                            if fetch_followers {
                                                followers_total.set(response.followers.count);
                                                followers_loaded.set(response.followers.pubkeys.len() as i64);
                                                let entries = resolve_pubkeys(response.followers.pubkeys).await;
                                                if !guard.is_stale(stamp) {
                                                    followers_entries.set(entries);
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            if !guard.is_stale(stamp) {
                                                log::error!("Retry failed: {}", e);
                                                error.set(Some("Failed to load data. Please try again.".to_string()));
                                            }
                                        }
                                    }
                                    if !guard.is_stale(stamp) {
                                        loading.set(false);
                                    }
                                });
                            },
                            "Retry"
                        }
                    }
                } else if *loading.read() && current_entries.is_empty() {
                    div { class: "flex items-center justify-center py-12",
                        div { class: "animate-spin w-7 h-7 border-2 border-primary border-t-transparent rounded-full" }
                    }
                } else if current_entries.is_empty() && !*loading.read() {
                    div { class: "text-center py-12 px-4",
                        p { class: "text-sm text-muted-foreground",
                            if filter_wot {
                                "No accounts in your Web of Trust here yet"
                            } else {
                                match current_tab {
                                    FollowersTab::Following => "Not following anyone yet",
                                    FollowersTab::Followers => "No followers yet",
                                }
                            }
                        }
                    }
                } else {
                    {current_entries.into_iter().map(|entry| {
                        let pk_for_nav = entry.npub.clone();
                        let pk_for_follow = entry.pubkey.clone();
                        let display_name = entry.display_name.clone();
                        let picture = entry.picture.clone();
                        let initial = display_name.chars().next().unwrap_or('?').to_uppercase().to_string();

                        rsx! {
                            UserRow {
                                key: "{pk_for_follow}",
                                pubkey: pk_for_follow,
                                display_name,
                                picture,
                                initial,
                                npub: pk_for_nav,
                                hex_for_follow: entry.pubkey.clone(),
                                on_navigate: move |_| open.set(false),
                            }
                        }
                    })}
                    if has_more {
                        div { class: "p-4 flex justify-center",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 text-sm border border-border rounded-lg hover:bg-accent transition disabled:opacity-50 cursor-pointer",
                                disabled: *loading.read(),
                                onclick: move |_| {
                                    let stamp = guard.bump();
                                    error.set(None);
                                    let tab = *active_tab.read();
                                    let hex = hex_for_load_more.clone();
                                    loading.set(true);
                                    spawn(async move {
                                        match tab {
                                            FollowersTab::Following => {
                                                let offset = *following_loaded.read();
                                                match social_graph::fetch_social_graph(&hex, 100, offset, 0, 0).await {
                                                    Ok(response) => {
                                                        if guard.is_stale(stamp) {
                                                            return;
                                                        }
                                                        let new_entries = resolve_pubkeys(response.follows.pubkeys).await;
                                                        if guard.is_stale(stamp) {
                                                            return;
                                                        }
                                                        following_loaded.set(offset + new_entries.len() as i64);
                                                        let mut current = following_entries.read().clone();
                                                        current.extend(new_entries);
                                                        following_entries.set(current);
                                                    }
                                                    Err(e) => {
                                                        if !guard.is_stale(stamp) {
                                                            log::error!("Failed to load more: {}", e);
                                                            error.set(Some("Failed to load more.".to_string()));
                                                        }
                                                    }
                                                }
                                            }
                                            FollowersTab::Followers => {
                                                let offset = *followers_loaded.read();
                                                match social_graph::fetch_social_graph(&hex, 0, 0, 100, offset).await {
                                                    Ok(response) => {
                                                        if guard.is_stale(stamp) {
                                                            return;
                                                        }
                                                        let new_entries = resolve_pubkeys(response.followers.pubkeys).await;
                                                        if guard.is_stale(stamp) {
                                                            return;
                                                        }
                                                        followers_loaded.set(offset + new_entries.len() as i64);
                                                        let mut current = followers_entries.read().clone();
                                                        current.extend(new_entries);
                                                        followers_entries.set(current);
                                                    }
                                                    Err(e) => {
                                                        if !guard.is_stale(stamp) {
                                                            log::error!("Failed to load more: {}", e);
                                                            error.set(Some("Failed to load more.".to_string()));
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        if !guard.is_stale(stamp) {
                                            loading.set(false);
                                        }
                                    });
                                },
                                if *loading.read() { "Loading..." } else { "Load more" }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[derive(Props, Clone, PartialEq)]
struct UserRowProps {
    pubkey: String,
    display_name: String,
    picture: Option<String>,
    initial: String,
    npub: String,
    hex_for_follow: String,
    on_navigate: EventHandler<()>,
}

#[component]
fn UserRow(props: UserRowProps) -> Element {
    let mut is_following = use_signal(|| false);
    let mut follow_loading = use_signal(|| false);
    let mut follow_checked = use_signal(|| false);

    let hex_for_check = props.hex_for_follow.clone();
    let hex_for_toggle = props.hex_for_follow.clone();
    let npub_for_nav = props.npub.clone();
    let on_navigate = props.on_navigate;

    let is_authenticated = auth_store::is_authenticated();

    use_effect(move || {
        if *follow_checked.read() {
            return;
        }
        if !is_authenticated {
            follow_checked.set(true);
            return;
        }
        let hex = hex_for_check.clone();
        spawn(async move {
            if let Ok(following) = nostr_client::is_following(hex).await {
                is_following.set(following);
            }
            follow_checked.set(true);
        });
    });

    let npub_short = format_npub_short(&props.pubkey);
    let trust_cue: Option<&'static str> = match wot_store::explain_trust_tracked(&props.pubkey) {
        TrustVerdict::DirectFollow { .. } => Some("You follow"),
        TrustVerdict::SecondHop { .. } => Some("In network"),
        TrustVerdict::Nip85Trusted { .. } => Some("Trusted"),
        _ => None,
    };

    rsx! {
        div { class: "flex items-center gap-3 px-4 py-3 hover:bg-accent/50 transition cursor-pointer",
            onclick: move |_| {
                on_navigate.call(());
                let nav = navigator();
                nav.push(crate::routes::Route::AddressViewer {
                    address: npub_for_nav.clone(),
                });
            },
            div { class: "w-10 h-10 rounded-full bg-muted shrink-0 overflow-hidden",
                if let Some(url) = &props.picture {
                    img { src: "{url}", class: "w-full h-full object-cover", alt: "Profile picture" }
                } else {
                    div { class: "w-full h-full flex items-center justify-center text-muted-foreground font-bold text-sm",
                        "{props.initial}"
                    }
                }
            }
            div { class: "flex-1 min-w-0",
                div { class: "flex items-center gap-1.5 min-w-0",
                    p { class: "font-medium text-sm truncate", "{props.display_name}" }
                    if let Some(cue) = trust_cue {
                        span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-medium bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 shrink-0",
                            "{cue}"
                        }
                    }
                }
                p { class: "text-xs text-muted-foreground truncate", "{npub_short}" }
            }
            if is_authenticated {
                button {
                    r#type: "button",
                    class: if *is_following.read() {
                        "px-3 py-1.5 text-xs border border-border rounded-full font-semibold hover:bg-accent transition shrink-0 cursor-pointer"
                    } else {
                        "px-3 py-1.5 text-xs bg-foreground text-background rounded-full font-semibold hover:opacity-90 transition shrink-0 cursor-pointer"
                    },
                    disabled: *follow_loading.read(),
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        let hex = hex_for_toggle.clone();
                        let current = *is_following.read();
                        follow_loading.set(true);
                        spawn(async move {
                            let result = if current {
                                nostr_client::unfollow_user(hex).await
                            } else {
                                nostr_client::follow_user(hex).await
                            };
                            match result {
                                Ok(_) => {
                                    is_following.set(!current);
                                }
                                Err(e) => {
                                    log::error!("Failed to follow/unfollow: {}", e);
                                }
                            }
                            follow_loading.set(false);
                        });
                    },
                    if *follow_loading.read() {
                        "..."
                    } else if *is_following.read() {
                        "Following"
                    } else {
                        "Follow"
                    }
                }
            }
        }
    }
}

async fn resolve_pubkeys(pubkeys: Vec<String>) -> Vec<UserEntry> {
    if pubkeys.is_empty() {
        return Vec::new();
    }

    let mut entries = Vec::new();
    let mut uncached = Vec::new();

    for pk in &pubkeys {
        if let Some(profile) = profiles::get_cached_profile(pk) {
            let npub = PublicKey::parse(pk)
                .ok()
                .and_then(|p| p.to_bech32().ok())
                .unwrap_or_else(|| pk.clone());
            entries.push(UserEntry {
                pubkey: pk.clone(),
                display_name: get_display_name_from_profile(&profile),
                picture: profile.picture.clone(),
                npub,
            });
        } else {
            uncached.push(pk.clone());
        }
    }

    if !uncached.is_empty() {
        let fetched_at =
            chrono::DateTime::from_timestamp(now_secs() as i64, 0).unwrap_or_default();
        let batch_size = 500;
        for chunk in uncached.chunks(batch_size) {
            let chunk_vec = chunk.to_vec();
            match social_graph::fetch_profiles_metadata(chunk_vec).await {
                Ok(metadata_list) => {
                    for meta in metadata_list {
                        let npub = PublicKey::parse(&meta.pubkey)
                            .ok()
                            .and_then(|p| p.to_bech32().ok())
                            .unwrap_or_else(|| meta.pubkey.clone());
                        let picture = get_picture_from_metadata(&meta);
                        let display_name = get_display_name_from_metadata(&meta);

                        {
                            let profile = profiles::Profile {
                                pubkey: meta.pubkey.clone(),
                                name: meta.name.clone(),
                                display_name: meta.display_name.clone(),
                                about: meta.about.clone(),
                                picture: picture.clone(),
                                banner: None,
                                nip05: meta.nip05.clone(),
                                lud16: None,
                                lud06: None,
                                bch_address: None,
                                clink_offer: None,
                                website: None,
                                bot: None,
                                birthday: None,
                                event_created_at: None,
                                fetched_at,
                                last_revalidated_at: None,
                                raw_metadata_json: None,
                            };
                            profiles::PROFILE_CACHE
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .put(meta.pubkey.clone(), profile);
                        }

                        entries.push(UserEntry {
                            pubkey: meta.pubkey.clone(),
                            display_name,
                            picture,
                            npub,
                        });
                    }
                }
                Err(e) => {
                    log::error!("Failed to fetch profile metadata batch: {}", e);
                    for pk in chunk {
                        let npub = PublicKey::parse(pk)
                            .ok()
                            .and_then(|p| p.to_bech32().ok())
                            .unwrap_or_else(|| pk.clone());
                        entries.push(UserEntry {
                            pubkey: pk.clone(),
                            display_name: format_npub_short(pk),
                            picture: None,
                            npub,
                        });
                    }
                }
            }
        }
    }

    let mut pubkey_order: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for (i, pk) in pubkeys.iter().enumerate() {
        pubkey_order.insert(pk.clone(), i);
    }
    entries.sort_compact_by_key(|e| pubkey_order.get(&e.pubkey).copied().unwrap_or(usize::MAX));

    entries
}
