//! Lists Control Center (`/lists`) — Option A Hybrid (NIP-51 + `30029`/`10026` + NBIP-04 Stealth `30078`)
use crate::components::icons::{
    AlertTriangleIcon, BookmarkIcon, CheckIcon, EyeOffIcon, GlobeIcon, HashIcon, ListIcon,
    LockIcon, PlusIcon, RefreshIcon, SearchIcon, ShieldIcon, SparklesIcon, TrashBinIcon,
    UsersIcon, XIcon,
};
use crate::components::{ConfirmModal, CreateListModal, PublishQueueIndicator};
use crate::hooks::use_stale_guard;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::relay;
use crate::stores::social::lists_store::{
    delete_list_event, fetch_all_user_lists, fetch_discoverable_mute_sets,
    set_mute_set_subscription, snapshot_user_lists, DecryptState, ParsedList,
    SUBSCRIBED_MUTE_SETS, SUBSCRIBED_MUTE_SET_COORDS,
};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostrblue_protocol::hidden_words::{MuteSetRecord, MAX_TOTAL_SUBSCRIBED_WORDS};
use nostrblue_protocol::list_kinds::{list_kind_spec, ListCategory, KIND_MUTE_SET, NAMED_PEOPLE};
use std::time::Duration;

#[component]
pub fn Lists() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let is_authenticated = auth.is_authenticated;
    let toast = consume_toast();

    let mut active_tab = use_signal(|| ListCategory::People);
    let mut search_query = use_signal(String::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut refresh_trigger = use_signal(|| 0u32);
    let mut show_create_modal = use_signal(|| false);
    let mut list_to_delete = use_signal(|| None::<ParsedList>);
    let mut deleting = use_signal(|| false);

    // Safety tab: Subscribable Mute Sets (`30029` / `10026`)
    let mut mute_set_input = use_signal(String::new);
    let mut subscribing_mute_set = use_signal(|| false);
    let mut discover_mute_sets = use_signal(Vec::<MuteSetRecord>::new);
    let mut discover_mute_sets_loading = use_signal(|| false);
    let mut discover_loaded = use_signal(|| false);
    let fetch_guard = use_stale_guard();

    use_effect(move || {
        let _refresh = *refresh_trigger.read();
        let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *HAS_SIGNER.read();
        let relays_applied = *relay::USER_RELAYS_APPLIED.read();
        let auth_cur = auth_store::AUTH_STATE.read();
        if !auth_cur.is_authenticated || !client_ready {
            loading.set(false);
            return;
        }
        let requires_signer = auth_cur
            .login_method
            .as_ref()
            .is_some_and(auth_store::LoginMethod::requires_signer);
        if requires_signer && (!has_signer || !relays_applied) {
            return;
        }
        let stamp = fetch_guard.bump();
        loading.set(true);
        error.set(None);
        spawn(async move {
            match fetch_all_user_lists().await {
                Ok(_) => {
                    if !fetch_guard.is_stale(stamp) {
                        error.set(None);
                    }
                }
                Err(e) => {
                    if !fetch_guard.is_stale(stamp) {
                        error.set(Some(e));
                    }
                }
            }
            if !fetch_guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    });

    // Lazy-load discoverable public `kind 30029` Mute Sets when Safety tab opens
    use_effect(move || {
        if *active_tab.read() != ListCategory::Safety || *discover_loaded.peek() {
            return;
        }
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        discover_mute_sets_loading.set(true);
        spawn(async move {
            if let Ok(found) = fetch_discoverable_mute_sets(30).await {
                discover_mute_sets.set(found);
            }
            discover_loaded.set(true);
            discover_mute_sets_loading.set(false);
        });
    });

    let all_lists = snapshot_user_lists();
    let cur_tab = *active_tab.read();
    let q_lower = search_query.read().trim().to_lowercase();

    let filtered_lists: Vec<ParsedList> = all_lists
        .iter()
        .filter(|l| l.category() == cur_tab)
        .filter(|l| {
            if q_lower.len() < 2 {
                return true;
            }
            l.title.to_lowercase().contains(&q_lower)
                || l.description.to_lowercase().contains(&q_lower)
                || l.d_tag.to_lowercase().contains(&q_lower)
        })
        .cloned()
        .collect();

    let tab_counts: [(ListCategory, usize); 5] = [
        (
            ListCategory::People,
            all_lists
                .iter()
                .filter(|l| l.category() == ListCategory::People)
                .count(),
        ),
        (
            ListCategory::Interests,
            all_lists
                .iter()
                .filter(|l| l.category() == ListCategory::Interests)
                .count(),
        ),
        (
            ListCategory::Saved,
            all_lists
                .iter()
                .filter(|l| l.category() == ListCategory::Saved)
                .count(),
        ),
        (
            ListCategory::Safety,
            all_lists
                .iter()
                .filter(|l| l.category() == ListCategory::Safety)
                .count(),
        ),
        (
            ListCategory::RelaysAndEmoji,
            all_lists
                .iter()
                .filter(|l| l.category() == ListCategory::RelaysAndEmoji)
                .count(),
        ),
    ];

    let private_outbox_count = relay::nip65::OUTBOX_RELAYS.read().len();
    let subscribed_sets = SUBSCRIBED_MUTE_SETS.read().clone();
    let subscribed_coords = SUBSCRIBED_MUTE_SET_COORDS.read().clone();
    let total_subscribed_words: usize = subscribed_sets.iter().map(|s| s.words.len()).sum();

    let handle_delete_confirm = move |_| {
        let Some(target) = list_to_delete.read().clone() else {
            return;
        };
        deleting.set(true);
        let toast_api = toast;
        spawn(async move {
            match delete_list_event(&target.raw_event).await {
                Ok(_) => {
                    toast_api.success(
                        "List deleted".to_string(),
                        ToastOptions::new()
                            .description("NIP-09 deletion published")
                            .duration(Duration::from_secs(2))
                            .permanent(false),
                    );
                    list_to_delete.set(None);
                }
                Err(e) => {
                    toast_api.error(
                        "Delete failed".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(3))
                            .permanent(false),
                    );
                }
            }
            deleting.set(false);
        });
    };

    let handle_subscribe_mute_set = move |_| {
        let raw = mute_set_input.read().trim().to_string();
        if raw.is_empty() || *subscribing_mute_set.read() {
            return;
        }
        subscribing_mute_set.set(true);
        let toast_api = toast;
        spawn(async move {
            match set_mute_set_subscription(&raw, true).await {
                Ok(_) => {
                    mute_set_input.set(String::new());
                    toast_api.success(
                        "Subscribed to Mute Set".to_string(),
                        ToastOptions::new()
                            .description("Encrypted kind 10026 subscription updated")
                            .duration(Duration::from_secs(2))
                            .permanent(false),
                    );
                }
                Err(e) => {
                    toast_api.error(
                        "Subscription failed".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(3))
                            .permanent(false),
                    );
                }
            }
            subscribing_mute_set.set(false);
        });
    };

    rsx! {
        div { class: "min-h-screen",
            // Unified 2-row frosted sticky header
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-[1400px] mx-auto",
                    div { class: "h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2 min-w-0",
                            div { class: "lg:hidden shrink-0",
                                MobileMenuAvatarTrigger {}
                            }
                            h1 { class: "inline-flex items-center gap-2 text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                                ListIcon { class: "w-5 h-5 text-primary shrink-0".to_string() }
                                span { "Lists" }
                            }
                            if private_outbox_count > 0 {
                                span {
                                    class: "hidden md:inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-emerald-500/10 text-emerald-600 dark:text-emerald-400",
                                    title: "Private and Stealth lists route to your kind 10013 Private Outbox relays",
                                    LockIcon { class: "w-3 h-3".to_string() }
                                    "Private Outbox ({private_outbox_count})"
                                }
                            }
                        }

                        if is_authenticated {
                            div { class: "hidden sm:flex items-center relative flex-1 max-w-sm mx-2",
                                SearchIcon { class: "absolute left-3 w-4 h-4 text-muted-foreground pointer-events-none".to_string() }
                                input {
                                    class: "w-full pl-9 pr-8 py-1.5 text-sm rounded-full border border-border/80 bg-muted/40 focus:bg-background focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    r#type: "text",
                                    placeholder: "Filter lists...",
                                    value: "{search_query}",
                                    oninput: move |evt| search_query.set(evt.value()),
                                }
                                if !search_query.read().is_empty() {
                                    button {
                                        r#type: "button",
                                        class: "absolute right-2.5 p-0.5 text-muted-foreground",
                                        onclick: move |_| search_query.set(String::new()),
                                        XIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                            }
                        }

                        div { class: "flex items-center gap-1.5 shrink-0",
                            PublishQueueIndicator {}
                            if is_authenticated {
                                button {
                                    r#type: "button",
                                    class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                    title: "Refresh lists",
                                    onclick: move |_| refresh_trigger.with_mut(|v| *v = v.wrapping_add(1)),
                                    RefreshIcon { class: "w-4 h-4".to_string() }
                                }
                                if *HAS_SIGNER.read() {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                        onclick: move |_| show_create_modal.set(true),
                                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                        span { class: "hidden sm:inline", "New List" }
                                        span { class: "sm:hidden", "New" }
                                    }
                                }
                            }
                        }
                    }

                    // 5-tab Control Center bar
                    if is_authenticated {
                        nav { class: "px-3 sm:px-5 flex items-center gap-1 border-t border-border/40 overflow-x-auto scrollbar-none",
                            for (cat, count) in tab_counts {
                                {
                                    let active = cur_tab == cat;
                                    rsx! {
                                        button {
                                            key: "{cat.label()}",
                                            r#type: "button",
                                            class: if active {
                                                "px-3 py-2.5 text-xs sm:text-sm font-semibold text-foreground border-b-2 border-primary whitespace-nowrap inline-flex items-center gap-1.5 cursor-pointer"
                                            } else {
                                                "px-3 py-2.5 text-xs sm:text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent whitespace-nowrap inline-flex items-center gap-1.5 cursor-pointer"
                                            },
                                            onclick: move |_| active_tab.set(cat),
                                            "{cat.label()}"
                                            if count > 0 {
                                                span { class: "px-1.5 py-0.5 text-[10px] rounded-full bg-muted text-muted-foreground",
                                                    "{count}"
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

            // Main content
            div { class: "max-w-[1400px] mx-auto px-3 sm:px-5 py-5 space-y-6",
                if !is_authenticated {
                    div { class: "flex flex-col items-center justify-center py-20 text-center space-y-3",
                        ListIcon { class: "w-12 h-12 text-muted-foreground/30".to_string() }
                        h2 { class: "text-xl font-bold", "Your Sovereign Lists Control Center" }
                        p { class: "text-sm text-muted-foreground max-w-md",
                            "Sign in to manage People circles, Interest feeds, Saved curations, Subscribable Mute Sets, Private Outbox relays, and Stealth encrypted lists."
                        }
                    }
                } else if *loading.read() && all_lists.is_empty() {
                    div { class: "grid grid-cols-1 xl:grid-cols-2 gap-4",
                        for i in 0..6 {
                            div {
                                key: "list-skel-{i}",
                                class: "h-44 rounded-2xl border border-border bg-card p-5 animate-pulse space-y-3",
                                div { class: "h-5 w-1/2 bg-muted rounded" }
                                div { class: "h-4 w-3/4 bg-muted rounded" }
                                div { class: "h-9 w-full bg-muted rounded-lg mt-4" }
                            }
                        }
                    }
                } else if let Some(ref err) = *error.read() {
                    div { class: "rounded-xl border border-destructive/30 bg-destructive/5 p-6 text-center space-y-3",
                        AlertTriangleIcon { class: "w-8 h-8 text-destructive mx-auto".to_string() }
                        p { class: "text-sm font-medium text-destructive", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground cursor-pointer",
                            onclick: move |_| refresh_trigger.with_mut(|v| *v = v.wrapping_add(1)),
                            "Retry"
                        }
                    }
                } else {
                    // Contextual tab helper banners
                    if cur_tab == ListCategory::People {
                        div { class: "rounded-xl border border-border/80 bg-card/60 p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3",
                            div { class: "space-y-0.5",
                                h2 { class: "text-sm font-semibold text-foreground flex items-center gap-1.5",
                                    SparklesIcon { class: "w-4 h-4 text-primary".to_string() }
                                    "Follow List Hygiene — Quiet Follows"
                                }
                                p { class: "text-xs text-muted-foreground",
                                    "Find followed accounts that have been inactive or vanished, and move them to a private People List or unfollow."
                                }
                            }
                            Link {
                                to: Route::ListsQuietFollows {},
                                class: "px-3.5 py-2 rounded-full text-xs font-semibold border border-border bg-background hover:bg-accent transition shrink-0 text-center",
                                "Scan Quiet Follows"
                            }
                        }
                    }

                    // Safety tab: Subscribable Mute Sets (`30029` / `10026`) Console
                    if cur_tab == ListCategory::Safety {
                        div { class: "rounded-2xl border border-border bg-card p-4 sm:p-5 space-y-4",
                            div { class: "flex flex-wrap items-start justify-between gap-3",
                                div {
                                    h2 { class: "text-sm font-bold text-foreground flex items-center gap-2",
                                        ShieldIcon { class: "w-4 h-4 text-primary".to_string() }
                                        "Subscribed Hidden-Word Mute Sets (Kind 30029 / 10026)"
                                    }
                                    p { class: "text-xs text-muted-foreground mt-0.5",
                                        "Subscriptions are stored NIP-44 encrypted in your kind 10026 list. Personal kind 10000 words never count against the 5,000-word subscribed safety cap."
                                    }
                                }
                                span { class: "px-2.5 py-1 rounded-full text-xs font-semibold bg-muted text-foreground",
                                    "{total_subscribed_words} / {MAX_TOTAL_SUBSCRIBED_WORDS} words"
                                }
                            }

                            if *HAS_SIGNER.read() {
                                div { class: "flex gap-2",
                                    input {
                                        class: "flex-1 px-3 py-2 text-xs sm:text-sm rounded-lg border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary/50 font-mono",
                                        r#type: "text",
                                        placeholder: "Paste a Mute Set naddr1... or 30029:<pubkey>:<d>",
                                        value: "{mute_set_input}",
                                        oninput: move |e| mute_set_input.set(e.value()),
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *subscribing_mute_set.read() || mute_set_input.read().trim().is_empty(),
                                        class: "px-4 py-2 rounded-lg text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer shrink-0",
                                        onclick: handle_subscribe_mute_set,
                                        if *subscribing_mute_set.read() { "Subscribing..." } else { "Subscribe" }
                                    }
                                }
                            }

                            // Active subscriptions
                            if !subscribed_sets.is_empty() {
                                div { class: "space-y-2",
                                    h3 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                        "Active Subscriptions ({subscribed_sets.len()})"
                                    }
                                    div { class: "grid grid-cols-1 lg:grid-cols-2 gap-3",
                                        for set in subscribed_sets.iter() {
                                            {
                                                let coord = set.a_tag.clone();
                                                let toast_api = toast;
                                                rsx! {
                                                    div {
                                                        key: "{set.a_tag}",
                                                        class: "p-4 rounded-xl border border-border/80 bg-background flex items-start justify-between gap-3",
                                                        div { class: "min-w-0 space-y-1",
                                                            p { class: "text-sm font-semibold text-foreground break-words leading-snug", "{set.title}" }
                                                            p { class: "text-xs text-muted-foreground",
                                                                {format!("by {} · {} words", format_npub_short(&set.pubkey), set.words.len())}
                                                            }
                                                            if let Some(ref desc) = set.description {
                                                                p { class: "text-xs text-muted-foreground line-clamp-2 leading-relaxed", "{desc}" }
                                                            }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2.5 py-1 text-xs font-medium rounded-full border border-border text-muted-foreground hover:text-destructive hover:border-destructive/40 transition cursor-pointer shrink-0",
                                                            onclick: move |_| {
                                                                let c = coord.clone();
                                                                let t = toast_api;
                                                                spawn(async move {
                                                                    if let Err(e) = set_mute_set_subscription(&c, false).await {
                                                                        t.error("Error".to_string(), ToastOptions::new().description(e).duration(Duration::from_secs(2)).permanent(false));
                                                                    }
                                                                });
                                                            },
                                                            "Unsubscribe"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Discover public 30029 mute sets from relays
                            if !discover_mute_sets.read().is_empty() {
                                div { class: "space-y-2 pt-2 border-t border-border/60",
                                    h3 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                        "Community Mute Sets"
                                    }
                                    div { class: "grid grid-cols-1 lg:grid-cols-2 gap-3",
                                        for set in discover_mute_sets.read().iter().take(6) {
                                            {
                                                let coord = set.a_tag.clone();
                                                let is_subbed = subscribed_coords.contains(&coord);
                                                let toast_api = toast;
                                                rsx! {
                                                    div {
                                                        key: "disc-{set.a_tag}",
                                                        class: "p-4 rounded-xl border border-border/70 bg-muted/20 flex items-start justify-between gap-3",
                                                        div { class: "min-w-0 space-y-1",
                                                            p { class: "text-sm font-semibold text-foreground break-words leading-snug", "{set.title}" }
                                                            p { class: "text-xs text-muted-foreground",
                                                                {format!("{} · {} words", format_npub_short(&set.pubkey), set.words.len())}
                                                            }
                                                        }
                                                        if *HAS_SIGNER.read() {
                                                            button {
                                                                r#type: "button",
                                                                class: if is_subbed {
                                                                    "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-[11px] font-semibold bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 cursor-pointer shrink-0"
                                                                } else {
                                                                    "px-2.5 py-1 rounded-full text-[11px] font-semibold bg-primary/10 text-primary hover:bg-primary/20 cursor-pointer shrink-0"
                                                                },
                                                                onclick: move |_| {
                                                                    let c = coord.clone();
                                                                    let next = !is_subbed;
                                                                    let t = toast_api;
                                                                    spawn(async move {
                                                                        if let Err(e) = set_mute_set_subscription(&c, next).await {
                                                                            t.error("Error".to_string(), ToastOptions::new().description(e).duration(Duration::from_secs(2)).permanent(false));
                                                                        }
                                                                    });
                                                                },
                                                                if is_subbed {
                                                                    CheckIcon { class: "w-3 h-3".to_string() }
                                                                    "Subscribed"
                                                                } else {
                                                                    "Subscribe"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else if *discover_mute_sets_loading.read() {
                                p { class: "text-xs text-muted-foreground", "Scanning relays for community Mute Sets..." }
                            }
                        }
                    }

                    // Relays & Emoji helper link
                    if cur_tab == ListCategory::RelaysAndEmoji {
                        div { class: "rounded-xl border border-border/80 bg-card/60 p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3",
                            div { class: "space-y-0.5",
                                h2 { class: "text-sm font-semibold text-foreground flex items-center gap-1.5",
                                    GlobeIcon { class: "w-4 h-4 text-primary".to_string() }
                                    "Relay Pool & Private Outbox (Kind 10013)"
                                }
                                p { class: "text-xs text-muted-foreground",
                                    "Configure NIP-65 read/write relays, Private Outbox relays for encrypted lists, and Search/Blocked relay lists."
                                }
                            }
                            Link {
                                to: Route::SettingsRelays {},
                                class: "px-3.5 py-2 rounded-full text-xs font-semibold border border-border bg-background hover:bg-accent transition shrink-0 text-center",
                                "Open Relay Settings"
                            }
                        }
                    }

                    // List cards grid for current tab
                    if filtered_lists.is_empty() {
                        div { class: "text-center py-14 rounded-2xl border border-dashed border-border text-muted-foreground space-y-2",
                            ListIcon { class: "w-10 h-10 mx-auto opacity-30".to_string() }
                            p { class: "text-sm font-medium text-foreground",
                                "No {cur_tab.label().to_lowercase()} lists yet."
                            }
                            if *HAS_SIGNER.read() {
                                button {
                                    r#type: "button",
                                    class: "mt-2 inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer",
                                    onclick: move |_| show_create_modal.set(true),
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Create New List"
                                }
                            }
                        }
                    } else {
                        div { class: "grid grid-cols-1 xl:grid-cols-2 gap-4",
                            for list in filtered_lists.iter() {
                                ControlCenterListCard {
                                    key: "{list.key}",
                                    list: list.clone(),
                                    on_delete: move |l: ParsedList| list_to_delete.set(Some(l)),
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(ref target) = *list_to_delete.read() {
            ConfirmModal {
                title: "Delete List?".to_string(),
                message: format!(
                    "Delete \"{}\"? This publishes a NIP-09 deletion referencing the list's coordinate, event ID, and kind.",
                    target.title
                ),
                confirm_text: Some("Delete".to_string()),
                cancel_text: Some("Cancel".to_string()),
                busy: *deleting.read(),
                on_cancel: move |_| list_to_delete.set(None),
                on_confirm: handle_delete_confirm,
            }
        }

        if *show_create_modal.read() {
            CreateListModal {
                on_close: move |_| show_create_modal.set(false),
                on_created: move |_| {
                    show_create_modal.set(false);
                    refresh_trigger.with_mut(|v| *v = v.wrapping_add(1));
                },
            }
        }
    }
}

#[component]
fn ControlCenterListCard(list: ParsedList, on_delete: EventHandler<ParsedList>) -> Element {
    let navigator = use_navigator();
    let route_id = list.route_identifier();
    let item_count = list.total_item_count();
    let private_count = list.private_tags.len();
    let kind_label = list_kind_spec(list.logical_kind)
        .map(|s| s.short_name)
        .unwrap_or("List");
    let is_people_feed = list.logical_kind == NAMED_PEOPLE && !list.is_stealth;
    let d_tag_for_feed = list.d_tag.clone();
    let list_for_delete = list.clone();

    rsx! {
        div { class: "rounded-2xl border border-border/80 bg-card hover:border-primary/40 hover:shadow-md transition flex flex-col overflow-hidden",
            div { class: "p-5 flex-1 space-y-3",
                // Top row: spacious icon + full wrapping title (no single-line truncation)
                div { class: "flex items-start gap-3.5",
                    div { class: "w-10 h-10 rounded-xl bg-primary/10 text-primary flex items-center justify-center shrink-0 mt-0.5",
                        match list.category() {
                            ListCategory::People => rsx! { UsersIcon { class: "w-5 h-5".to_string() } },
                            ListCategory::Interests => rsx! { HashIcon { class: "w-5 h-5".to_string() } },
                            ListCategory::Saved => rsx! { BookmarkIcon { class: "w-5 h-5".to_string() } },
                            ListCategory::Safety => rsx! { ShieldIcon { class: "w-5 h-5".to_string() } },
                            ListCategory::RelaysAndEmoji => rsx! { GlobeIcon { class: "w-5 h-5".to_string() } },
                        }
                    }
                    div { class: "flex-1 min-w-0 space-y-1.5",
                        h3 { class: "text-base font-bold text-foreground leading-snug break-words",
                            "{list.title}"
                        }
                        // Wrapping metadata & privacy pill strip (never competes with title width)
                        div { class: "flex flex-wrap items-center gap-1.5",
                            span { class: "inline-flex items-center px-2.5 py-0.5 rounded-full text-xs font-medium bg-muted text-muted-foreground",
                                "{kind_label}"
                            }
                            span { class: "inline-flex items-center px-2.5 py-0.5 rounded-full text-xs font-medium bg-muted/70 text-foreground",
                                {
                                    let plural = if item_count == 1 { "item" } else { "items" };
                                    if private_count > 0 && !list.is_stealth {
                                        format!("{item_count} {plural} · {private_count} private")
                                    } else {
                                        format!("{item_count} {plural}")
                                    }
                                }
                            }
                            if list.is_stealth {
                                span {
                                    class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full text-xs font-semibold bg-purple-500/15 text-purple-600 dark:text-purple-400",
                                    title: "NBIP-04 Stealth Encrypted List (name and items hidden from relays)",
                                    EyeOffIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Stealth"
                                }
                            } else if list.has_private_items() {
                                span {
                                    class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full text-xs font-semibold bg-amber-500/15 text-amber-600 dark:text-amber-400",
                                    title: "Contains NIP-44 encrypted private items",
                                    LockIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Private"
                                }
                            } else if list.kind == KIND_MUTE_SET {
                                span { class: "inline-flex items-center px-2.5 py-0.5 rounded-full text-xs font-semibold bg-primary/10 text-primary",
                                    "Shareable"
                                }
                            }
                        }
                    }
                }

                if !list.description.is_empty() {
                    p { class: "text-sm text-muted-foreground leading-relaxed line-clamp-3 break-words",
                        "{list.description}"
                    }
                }

                if matches!(list.decrypt_state, DecryptState::Locked | DecryptState::Failed(_)) {
                    div { class: "rounded-xl bg-amber-500/10 border border-amber-500/20 px-3 py-2 text-xs text-amber-700 dark:text-amber-300 flex items-center gap-2",
                        LockIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        "Encrypted items locked (read-only until unlocked)"
                    }
                }
            }

            div { class: "px-5 py-3 border-t border-border/60 bg-muted/20 flex items-center gap-2.5",
                Link {
                    to: Route::ListDetail { identifier: route_id },
                    class: "flex-1 text-center px-4 py-2 text-xs sm:text-sm font-semibold rounded-xl border border-border bg-background hover:bg-accent transition",
                    "Manage List"
                }
                if is_people_feed {
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-xs sm:text-sm font-semibold rounded-xl bg-primary/10 text-primary hover:bg-primary/20 transition cursor-pointer",
                        onclick: move |_| {
                            navigator.push(format!("/?list={}", d_tag_for_feed));
                        },
                        "Open Feed"
                    }
                }
                if !list.is_singleton() && *HAS_SIGNER.read() {
                    button {
                        r#type: "button",
                        class: "p-2 rounded-xl text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                        title: "Delete list",
                        onclick: move |_| on_delete.call(list_for_delete.clone()),
                        TrashBinIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }
        }
    }
}
