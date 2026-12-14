//! Unified 5-Step Welcome & Onboarding Flow (`/welcome`)
//!
//! 1. **Welcome / Sign In or Sign Up**:
//!    - Signer-first ordering (Android NIP-55, Web NIP-07, NIP-46 bunker URI,
//!      Create New Account, `nsec` login, read-only `npub`)
//!    - Unified App-Wide Terms checkbox + expandable policy summary (covering
//!      decentralized relay/UGC moderation and self-custodial Cashu/Mostro risks)
//!    - Pre-connect Tor/SOCKS5 proxy toggle on native builds (`desktop` / `mobile`)
//!    - Prominent **"Browse as Guest"** escape hatch straight to `/`
//! 2. **Silent Returning-User Hydration**:
//!    - Checks `UserPrefsBlob`, `kind 17375`, `kind 3`, `kind 10002`, `kind 10050`, `kind 10063`
//!    - Never overwrites remote state; returning users with follows + funds/wallet skip
//!      directly to a one-tap "Welcome back" summary
//! 3. **Unified 12-Word BIP-39 Funds Recovery Phrase**:
//!    - Generate 12 words (numbered grid + copy + backup confirmation), Import 12/24 words,
//!      or Skip for now (can configure later on demand)
//! 4. **Find People via NIP-51 Follow Packs (`kind 39089`)**:
//!    - Category pills + curated batch fetch + live discovery + keyword search + `naddr1...` paste
//!    - Expandable member preview (hydrates avatars/names) + whole-pack or selective picking
//!    - Single atomic `follow_users_batch_with_hints` publish + profile/outbox warmup
//! 5. **Feature Hubs & Network Defaults**:
//!    - Toggle sidebar feature hubs (`SIDEBAR_ITEMS`)
//!    - Optionally publish initial `kind 10002` / `kind 10050` / `kind 10063` defaults if missing
//!    - Sync encrypted `UserPrefsBlob` and navigate to Home

use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use nostr::prelude::ToBech32;

use crate::routes::Route;
use crate::stores::onboarding::{
    self, OnboardingDiscovery, CURATED_PACK_CATEGORIES, CURATED_STARTER_PACK_NADDRS,
    FUNDS_SCHEMA_V2,
};
use crate::stores::social::packs_store::{self, StarterPack};
use crate::stores::ui::sidebar_store::{self, SidebarItem};
use crate::stores::{auth_store, blossom_store, nostr_client, profiles, relay};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WelcomeStep {
    Auth,
    Discovering,
    WelcomeBack,
    FundsKey,
    FollowPacks,
    FeatureHubs,
}

/// Curated sidebar hub presets presented on Step 5.
struct FeatureHubPreset {
    id: &'static str,
    title: &'static str,
    description: &'static str,
    default_on: bool,
    items: &'static [SidebarItem],
}

const FEATURE_HUB_PRESETS: &[FeatureHubPreset] = &[
    FeatureHubPreset {
        id: "social",
        title: "Social & Articles",
        description: "Home feed, Explore, Photos, Long-form Articles, Notifications",
        default_on: true,
        items: &[
            SidebarItem::Home,
            SidebarItem::Explore,
            SidebarItem::Notifications,
            SidebarItem::Photos,
            SidebarItem::Articles,
        ],
    },
    FeatureHubPreset {
        id: "messaging",
        title: "Encrypted DMs & Groups",
        description: "NIP-17 private messages, MLS Marmot groups, NIP-29 groups",
        default_on: true,
        items: &[SidebarItem::Messages, SidebarItem::Groups, SidebarItem::Chats],
    },
    FeatureHubPreset {
        id: "cashu",
        title: "Cashu Ecash Wallet",
        description: "Self-custodial ecash mints, Lightning zaps, and NIP-61 nutzaps",
        default_on: true,
        items: &[SidebarItem::Wallet],
    },
    FeatureHubPreset {
        id: "mostro",
        title: "Mostro P2P Exchange",
        description: "Peer-to-peer Bitcoin trading over Nostr with hold-invoice escrow",
        default_on: false,
        items: &[SidebarItem::Mostro],
    },
    FeatureHubPreset {
        id: "media",
        title: "Music, Podcasts & Live",
        description: "Videos, Livestreams, Nests live audio rooms, Music, Podcasts",
        default_on: true,
        items: &[
            SidebarItem::Videos,
            SidebarItem::Live,
            SidebarItem::Nests,
            SidebarItem::Music,
            SidebarItem::Podcasts,
        ],
    },
    FeatureHubPreset {
        id: "code",
        title: "Code & Communities",
        description: "NIP-34 Git repositories, Wiki, Topics, and Communities",
        default_on: false,
        items: &[
            SidebarItem::Code,
            SidebarItem::Communities,
            SidebarItem::Topics,
            SidebarItem::Wiki,
        ],
    },
    FeatureHubPreset {
        id: "marketplace",
        title: "Marketplace & Pinboards",
        description: "NIP-99 Shop listings, Events/Calendar, Recipes, and Pinboards",
        default_on: false,
        items: &[
            SidebarItem::Shop,
            SidebarItem::Events,
            SidebarItem::PinBoards,
            SidebarItem::Recipes,
        ],
    },
];

#[component]
pub fn Welcome() -> Element {
    let navigator = use_navigator();
    let mut step = use_signal(|| WelcomeStep::Auth);

    // Step 1 state
    let mut terms_checked = use_signal(onboarding::has_accepted_app_terms);
    let mut show_terms_detail = use_signal(|| false);
    let mut auth_tab = use_signal(|| "signin"); // "signin" | "signup" | "advanced"
    let mut bunker_input = use_signal(String::new);
    let mut nsec_input = use_signal(String::new);
    let mut nsec_pass = use_signal(String::new);
    let mut nsec_pass_confirm = use_signal(String::new);
    let mut npub_input = use_signal(String::new);
    let mut signup_pass = use_signal(String::new);
    let mut signup_pass_confirm = use_signal(String::new);
    let mut created_nsec_backup = use_signal(|| Option::<String>::None);
    let mut auth_busy = use_signal(|| false);
    let mut auth_error = use_signal(|| Option::<String>::None);
    let mut was_new_signup = use_signal(|| false);

    // Pre-connect native proxy toggle
    #[cfg(feature = "native")]
    let mut tor_enabled = use_signal(|| {
        crate::stores::ui::settings_store::SETTINGS
            .peek()
            .proxy_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty())
    });
    #[cfg(feature = "native")]
    let mut proxy_addr = use_signal(|| {
        crate::stores::ui::settings_store::SETTINGS
            .peek()
            .proxy_url
            .clone()
            .unwrap_or_else(|| "socks5h://127.0.0.1:9050".to_string())
    });
    #[cfg(feature = "native")]
    let mut proxy_notice = use_signal(|| Option::<String>::None);

    // Step 2 discovery state
    let mut discovery = use_signal(OnboardingDiscovery::default);

    // Step 3 funds key state
    let mut funds_mode = use_signal(|| "generate"); // "generate" | "import"
    let mut generated_funds_phrase = use_signal(|| {
        onboarding::generate_funds_mnemonic()
            .map(|m| m.0.clone())
            .unwrap_or_default()
    });
    let mut import_funds_input = use_signal(String::new);
    let mut funds_backup_checked = use_signal(|| false);
    let mut funds_copied = use_signal(|| false);
    let mut funds_busy = use_signal(|| false);
    let mut funds_error = use_signal(|| Option::<String>::None);

    // Step 4 follow packs state
    let mut packs = use_signal(Vec::<StarterPack>::new);
    let mut packs_loading = use_signal(|| false);
    let mut packs_loaded = use_signal(|| false);
    let mut active_category = use_signal(|| "all".to_string());
    let mut pack_search = use_signal(String::new);
    let mut naddr_input = use_signal(String::new);
    let mut naddr_error = use_signal(|| Option::<String>::None);
    let mut expanded_pack = use_signal(|| Option::<String>::None);
    // pubkey_hex -> optional relay_hint
    let mut selected_follows = use_signal(HashMap::<String, Option<String>>::new);
    let mut follow_busy = use_signal(|| false);
    let mut follow_error = use_signal(|| Option::<String>::None);

    // Step 5 feature hubs & network defaults state
    let mut enabled_hubs = use_signal(|| {
        FEATURE_HUB_PRESETS
            .iter()
            .filter(|h| h.default_on)
            .map(|h| h.id.to_string())
            .collect::<HashSet<String>>()
    });
    let mut publish_missing_defaults = use_signal(|| true);
    let mut finish_busy = use_signal(|| false);
    let mut finish_error = use_signal(|| Option::<String>::None);

    // Run Step 2 discovery whenever we enter `WelcomeStep::Discovering`
    use_effect(move || {
        if *step.read() != WelcomeStep::Discovering {
            return;
        }
        let is_signup = *was_new_signup.peek();
        spawn(async move {
            if is_signup {
                // Brand-new keypair cannot have prior remote backups or follows;
                // sync terms in the background and proceed straight to Funds Key.
                spawn(async move {
                    let _ = onboarding::accept_app_terms_and_sync().await;
                });
                discovery.set(OnboardingDiscovery::default());
                step.set(WelcomeStep::FundsKey);
                return;
            }
            let _ = onboarding::accept_app_terms_and_sync().await;
            let info = onboarding::discover_returning_user_state().await;
            discovery.set(info.clone());
            if info.is_fully_set_up() {
                step.set(WelcomeStep::WelcomeBack);
            } else if !info.has_funds_key && !info.has_cashu_wallet_event && !info.has_legacy_mostro_mnemonic {
                step.set(WelcomeStep::FundsKey);
            } else if info.follow_count == 0 {
                step.set(WelcomeStep::FollowPacks);
            } else {
                step.set(WelcomeStep::FeatureHubs);
            }
        });
    });

    // Hydrate starter packs once when entering Step 4
    use_effect(move || {
        if *step.read() != WelcomeStep::FollowPacks || *packs_loaded.peek() {
            return;
        }
        packs_loaded.set(true);
        packs_loading.set(true);
        spawn(async move {
            let mut combined: Vec<StarterPack> = Vec::new();
            let mut seen_naddrs: HashSet<String> = HashSet::new();
            if !CURATED_STARTER_PACK_NADDRS.is_empty() {
                if let Ok(curated) = packs_store::fetch_packs_by_naddrs(CURATED_STARTER_PACK_NADDRS).await {
                    for p in curated {
                        if seen_naddrs.insert(p.naddr.clone()) {
                            combined.push(p);
                        }
                    }
                }
            }
            if let Ok(live) = packs_store::fetch_starter_packs(36).await {
                for p in live {
                    if seen_naddrs.insert(p.naddr.clone()) {
                        combined.push(p);
                    }
                }
            }
            packs.set(combined);
            packs_loading.set(false);
        });
    });

    let require_terms = move || -> bool {
        if !*terms_checked.read() {
            let mut err_sig = auth_error;
            err_sig.set(Some(
                "Please accept the Terms of Use before signing in or creating an account."
                    .to_string(),
            ));
            false
        } else {
            onboarding::accept_app_terms_local(None);
            true
        }
    };

    let step_num = match *step.read() {
        WelcomeStep::Auth => 1,
        WelcomeStep::Discovering | WelcomeStep::WelcomeBack => 2,
        WelcomeStep::FundsKey => 3,
        WelcomeStep::FollowPacks => 4,
        WelcomeStep::FeatureHubs => 5,
    };

    rsx! {
        div { class: "min-h-screen bg-background text-foreground py-8 px-4 flex justify-center",
            div { class: "w-full max-w-2xl space-y-6",
                // Header + Step indicator
                div { class: "flex items-center justify-between gap-4",
                    div { class: "flex items-center gap-3",
                        div { class: "w-10 h-10 rounded-xl bg-gradient-to-br from-blue-500 to-indigo-600 flex items-center justify-center text-white font-bold text-xl shadow-sm",
                            "N"
                        }
                        div {
                            h1 { class: "text-xl font-bold tracking-tight", "Welcome to nostr.blue" }
                            p { class: "text-xs text-muted-foreground", "Step {step_num} of 5" }
                        }
                    }
                    Link {
                        to: Route::Home { list: String::new() },
                        class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent text-muted-foreground hover:text-foreground transition",
                        "Browse as Guest"
                    }
                }

                // Step progress bar
                div { class: "grid grid-cols-5 gap-1.5",
                    for idx in 1..=5 {
                        div {
                            key: "{idx}",
                            class: if idx <= step_num {
                                "h-1.5 rounded-full bg-primary transition-all"
                            } else {
                                "h-1.5 rounded-full bg-muted transition-all"
                            },
                        }
                    }
                }

                match *step.read() {
                    // ── STEP 1: Welcome / Auth + Unified Terms + Pre-Connect Proxy ──
                    WelcomeStep::Auth => rsx! {
                        div { class: "rounded-2xl border border-border bg-card p-6 shadow-sm space-y-5",
                            div { class: "space-y-1",
                                h2 { class: "text-lg font-bold", "Sign in or create your Nostr identity" }
                                p { class: "text-sm text-muted-foreground",
                                    "Own your social graph, encrypted DMs, and self-custodial Cashu / P2P keys across Web, Desktop, and Android."
                                }
                            }

                            // Pre-connect Tor / SOCKS5 proxy toggle (native only)
                            {
                                #[cfg(feature = "native")]
                                {
                                    rsx! {
                                        div { class: "rounded-xl border border-border bg-accent/30 p-3.5 space-y-2.5",
                                            div { class: "flex items-center justify-between gap-2",
                                                div {
                                                    p { class: "text-xs font-semibold text-foreground", "Connect via Tor / SOCKS5 Proxy" }
                                                    p { class: "text-[11px] text-muted-foreground",
                                                        "Enable before signing in so all relay & HTTP traffic routes through your proxy."
                                                    }
                                                }
                                                input {
                                                    r#type: "checkbox",
                                                    class: "h-4 w-4 rounded border-border",
                                                    checked: *tor_enabled.read(),
                                                    onchange: move |evt| {
                                                        let on = evt.checked();
                                                        tor_enabled.set(on);
                                                        let target = if on {
                                                            let v = proxy_addr.read().trim().to_string();
                                                            if v.is_empty() {
                                                                Some("socks5h://127.0.0.1:9050".to_string())
                                                            } else {
                                                                Some(v)
                                                            }
                                                        } else {
                                                            None
                                                        };
                                                        spawn(async move {
                                                            match crate::stores::ui::settings_store::update_proxy_url(target).await {
                                                                Ok(()) => proxy_notice.set(Some(if on {
                                                                    "Proxy active for relay and HTTP connections.".to_string()
                                                                } else {
                                                                    "Direct connection restored.".to_string()
                                                                })),
                                                                Err(e) => proxy_notice.set(Some(format!("Proxy error: {e}"))),
                                                            }
                                                        });
                                                    },
                                                }
                                            }
                                            if *tor_enabled.read() {
                                                div { class: "flex gap-2",
                                                    input {
                                                        class: "flex-1 px-2.5 py-1.5 text-xs font-mono rounded-lg border border-border bg-background",
                                                        placeholder: "socks5h://127.0.0.1:9050",
                                                        value: "{proxy_addr}",
                                                        oninput: move |evt| proxy_addr.set(evt.value()),
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent",
                                                        onclick: move |_| {
                                                            let v = proxy_addr.read().trim().to_string();
                                                            spawn(async move {
                                                                match crate::stores::ui::settings_store::update_proxy_url(Some(v)).await {
                                                                    Ok(()) => proxy_notice.set(Some("Proxy updated.".to_string())),
                                                                    Err(e) => proxy_notice.set(Some(format!("Proxy error: {e}"))),
                                                                }
                                                            });
                                                        },
                                                        "Apply"
                                                    }
                                                }
                                            }
                                            if let Some(msg) = proxy_notice.read().as_ref() {
                                                p { class: "text-[11px] text-muted-foreground", "{msg}" }
                                            }
                                        }
                                    }
                                }
                                #[cfg(not(feature = "native"))]
                                {
                                    rsx! {}
                                }
                            }

                            // Unified App-Wide Terms acceptance checkbox + expandable summary
                            div { class: "rounded-xl border border-border bg-accent/25 p-4 space-y-2",
                                label { class: "flex items-start gap-2.5 text-xs text-foreground cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        "data-testid": "welcome-terms-checkbox",
                                        class: "mt-0.5 h-4 w-4 rounded border-border",
                                        checked: *terms_checked.read(),
                                        onchange: move |evt| {
                                            terms_checked.set(evt.checked());
                                            if evt.checked() {
                                                auth_error.set(None);
                                            }
                                        },
                                    }
                                    span {
                                        "I agree to the "
                                        strong { "nostr.blue Terms of Use" }
                                        ", decentralized relay moderation policy, and self-custodial disclaimers for Cashu ecash, Lightning zaps, and Mostro P2P."
                                    }
                                }
                                div { class: "flex items-center gap-3 pl-6 text-[11px]",
                                    button {
                                        r#type: "button",
                                        class: "text-primary hover:underline",
                                        onclick: move |_| {
                                            let cur = *show_terms_detail.read();
                                            show_terms_detail.set(!cur);
                                        },
                                        if *show_terms_detail.read() { "Hide summary" } else { "Read summary" }
                                    }
                                    Link {
                                        to: Route::Terms {},
                                        class: "text-muted-foreground hover:underline",
                                        "Full Terms"
                                    }
                                    Link {
                                        to: Route::Privacy {},
                                        class: "text-muted-foreground hover:underline",
                                        "Privacy Policy"
                                    }
                                }
                                if *show_terms_detail.read() {
                                    div { class: "mt-2 pl-6 space-y-1.5 text-[11px] text-muted-foreground border-t border-border/60 pt-2",
                                        p { "• Decentralized network: nostr.blue connects directly to independent Nostr relays. You control mute lists, blocks, and content reporting at all times." }
                                        p { "• Self-custodial financial tools: Cashu ecash wallets, Lightning zaps, and Mostro P2P trades run directly between you and your chosen mints/nodes. nostr.blue never holds funds or keys." }
                                        p { "• Back up your keys: losing your Nostr key or 12-word Funds Recovery Phrase permanently loses access to associated funds." }
                                    }
                                }
                            }

                            // Auth mode tabs
                            div { class: "flex gap-1.5 p-1 rounded-lg bg-muted",
                                button {
                                    r#type: "button",
                                    class: if *auth_tab.read() == "signin" {
                                        "flex-1 py-2 text-xs font-semibold rounded-md bg-background text-foreground shadow-sm"
                                    } else {
                                        "flex-1 py-2 text-xs font-medium rounded-md text-muted-foreground hover:text-foreground"
                                    },
                                    onclick: move |_| {
                                        auth_tab.set("signin");
                                        auth_error.set(None);
                                    },
                                    "Sign In (Signer)"
                                }
                                button {
                                    r#type: "button",
                                    class: if *auth_tab.read() == "signup" {
                                        "flex-1 py-2 text-xs font-semibold rounded-md bg-background text-foreground shadow-sm"
                                    } else {
                                        "flex-1 py-2 text-xs font-medium rounded-md text-muted-foreground hover:text-foreground"
                                    },
                                    onclick: move |_| {
                                        auth_tab.set("signup");
                                        auth_error.set(None);
                                    },
                                    "Create Account"
                                }
                                button {
                                    r#type: "button",
                                    class: if *auth_tab.read() == "advanced" {
                                        "flex-1 py-2 text-xs font-semibold rounded-md bg-background text-foreground shadow-sm"
                                    } else {
                                        "flex-1 py-2 text-xs font-medium rounded-md text-muted-foreground hover:text-foreground"
                                    },
                                    onclick: move |_| {
                                        auth_tab.set("advanced");
                                        auth_error.set(None);
                                    },
                                    "Key / Read-Only"
                                }
                            }

                            if *auth_tab.read() == "signin" {
                                div { class: "space-y-3",
                                    // Platform-native signer first: Android NIP-55
                                    {
                                        #[cfg(feature = "mobile_platform")]
                                        {
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "w-full py-3 px-4 rounded-xl bg-primary text-primary-foreground font-semibold text-sm hover:bg-primary/90 disabled:opacity-50 transition",
                                                    disabled: *auth_busy.read(),
                                                    onclick: move |_| {
                                                        if !require_terms() {
                                                            return;
                                                        }
                                                        auth_busy.set(true);
                                                        auth_error.set(None);
                                                        was_new_signup.set(false);
                                                        spawn(async move {
                                                            match auth_store::login_with_android_signer_auto().await {
                                                                Ok(auth_store::AndroidSignerAutoResult::LoggedIn(_)) => {
                                                                    auth_busy.set(false);
                                                                    step.set(WelcomeStep::Discovering);
                                                                }
                                                                Ok(auth_store::AndroidSignerAutoResult::Error(e)) => {
                                                                    auth_error.set(Some(e));
                                                                    auth_busy.set(false);
                                                                }
                                                                Err(e) => {
                                                                    auth_error.set(Some(e));
                                                                    auth_busy.set(false);
                                                                }
                                                            }
                                                        });
                                                    },
                                                    "Connect Android Signer (NIP-55 / Amber)"
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "mobile_platform"))]
                                        {
                                            rsx! {}
                                        }
                                    }

                                    // Platform-native signer first: Web NIP-07 extension
                                    {
                                        #[cfg(feature = "web")]
                                        {
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "w-full py-3 px-4 rounded-xl bg-primary text-primary-foreground font-semibold text-sm hover:bg-primary/90 disabled:opacity-50 transition",
                                                    disabled: *auth_busy.read(),
                                                    onclick: move |_| {
                                                        if !require_terms() {
                                                            return;
                                                        }
                                                        auth_busy.set(true);
                                                        auth_error.set(None);
                                                        was_new_signup.set(false);
                                                        spawn(async move {
                                                            match auth_store::login_with_browser_extension().await {
                                                                Ok(()) => {
                                                                    auth_busy.set(false);
                                                                    step.set(WelcomeStep::Discovering);
                                                                }
                                                                Err(e) => {
                                                                    auth_error.set(Some(e));
                                                                    auth_busy.set(false);
                                                                }
                                                            }
                                                        });
                                                    },
                                                    "Sign In with Browser Extension (NIP-07)"
                                                }
                                            }
                                        }
                                        #[cfg(not(feature = "web"))]
                                        {
                                            rsx! {}
                                        }
                                    }

                                    // Cross-platform NIP-46 Remote Signer (bunker://)
                                    div { class: "space-y-2 pt-1",
                                        label { class: "block text-xs font-medium text-muted-foreground",
                                            "Or connect a Remote Signer (NIP-46 bunker://)"
                                        }
                                        div { class: "flex gap-2",
                                            input {
                                                class: "flex-1 px-3 py-2 text-sm rounded-lg border border-border bg-background",
                                                placeholder: "bunker://...",
                                                value: "{bunker_input}",
                                                oninput: move |evt| bunker_input.set(evt.value()),
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-4 py-2 text-sm font-medium rounded-lg border border-border hover:bg-accent disabled:opacity-50 transition",
                                                disabled: *auth_busy.read() || bunker_input.read().trim().is_empty(),
                                                onclick: move |_| {
                                                    if !require_terms() {
                                                        return;
                                                    }
                                                    let uri = bunker_input.read().trim().to_string();
                                                    auth_busy.set(true);
                                                    auth_error.set(None);
                                                    was_new_signup.set(false);
                                                    spawn(async move {
                                                        match auth_store::login_with_nostr_connect(&uri).await {
                                                            Ok(()) => {
                                                                auth_busy.set(false);
                                                                step.set(WelcomeStep::Discovering);
                                                            }
                                                            Err(e) => {
                                                                auth_error.set(Some(e));
                                                                auth_busy.set(false);
                                                            }
                                                        }
                                                    });
                                                },
                                                "Connect"
                                            }
                                        }
                                    }
                                }
                            } else if *auth_tab.read() == "signup" {
                                div { class: "space-y-3",
                                    p { class: "text-xs text-muted-foreground",
                                        "Generate a brand-new Nostr identity protected with an on-device encryption password. You'll also set up a 12-word Funds Recovery Phrase next."
                                    }
                                    if let Some(nsec_str) = created_nsec_backup.read().as_ref() {
                                        div { class: "p-3.5 rounded-lg bg-amber-500/10 border border-amber-500/30 space-y-2",
                                            p { class: "text-xs font-semibold text-amber-700 dark:text-amber-300",
                                                "Save your new Nostr private key (nsec) before continuing:"
                                            }
                                            p { class: "text-xs font-mono break-all bg-background p-2 rounded border border-border",
                                                "{nsec_str}"
                                            }
                                            div { class: "flex justify-end gap-2",
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1.5 text-xs rounded-lg border border-border hover:bg-accent",
                                                    onclick: move |_| {
                                                        let k = created_nsec_backup.read().clone().unwrap_or_default();
                                                        spawn(async move {
                                                            let _ = crate::platform::clipboard::copy_to_clipboard(&k).await;
                                                        });
                                                    },
                                                    "Copy nsec"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-4 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground",
                                                    onclick: move |_| step.set(WelcomeStep::Discovering),
                                                    "Continue Setup →"
                                                }
                                            }
                                        }
                                    } else {
                                        input {
                                            r#type: "password",
                                            class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                                            placeholder: "Create encryption password (8+ characters)",
                                            value: "{signup_pass}",
                                            oninput: move |evt| signup_pass.set(evt.value()),
                                        }
                                        input {
                                            r#type: "password",
                                            class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                                            placeholder: "Confirm encryption password",
                                            value: "{signup_pass_confirm}",
                                            oninput: move |evt| signup_pass_confirm.set(evt.value()),
                                        }
                                        button {
                                            r#type: "button",
                                            "data-testid": "welcome-create-account-btn",
                                            class: "w-full py-3 px-4 rounded-xl bg-primary text-primary-foreground font-semibold text-sm hover:bg-primary/90 disabled:opacity-50 transition",
                                            disabled: *auth_busy.read(),
                                            onclick: move |_| {
                                                if !require_terms() {
                                                    return;
                                                }
                                                let p1 = signup_pass.read().clone();
                                                let p2 = signup_pass_confirm.read().clone();
                                                if p1.len() < 8 {
                                                    auth_error.set(Some("Password must be at least 8 characters.".to_string()));
                                                    return;
                                                }
                                                if p1 != p2 {
                                                    auth_error.set(Some("Passwords do not match.".to_string()));
                                                    return;
                                                }
                                                auth_busy.set(true);
                                                auth_error.set(None);
                                                was_new_signup.set(true);
                                                let keys = auth_store::generate_keys();
                                                let nsec = match keys.secret_key().to_bech32() {
                                                    Ok(s) => s,
                                                    Err(e) => {
                                                        auth_error.set(Some(format!("Key generation failed: {e}")));
                                                        auth_busy.set(false);
                                                        return;
                                                    }
                                                };
                                                spawn(async move {
                                                    match auth_store::login_with_nsec(&nsec, &p1).await {
                                                        Ok(()) => {
                                                            created_nsec_backup.set(Some(nsec));
                                                            auth_busy.set(false);
                                                        }
                                                        Err(e) => {
                                                            auth_error.set(Some(e));
                                                            auth_busy.set(false);
                                                        }
                                                    }
                                                });
                                            },
                                            if *auth_busy.read() { "Creating Account..." } else { "Generate New Account" }
                                        }
                                    }
                                }
                            } else {
                                // Advanced: nsec login + read-only npub
                                div { class: "space-y-4",
                                    div { class: "space-y-2",
                                        label { class: "block text-xs font-semibold text-foreground",
                                            "Private Key (nsec)"
                                        }
                                        input {
                                            r#type: "password",
                                            class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                                            placeholder: "nsec1...",
                                            value: "{nsec_input}",
                                            oninput: move |evt| nsec_input.set(evt.value()),
                                        }
                                        input {
                                            r#type: "password",
                                            class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                                            placeholder: "Encryption password",
                                            value: "{nsec_pass}",
                                            oninput: move |evt| nsec_pass.set(evt.value()),
                                        }
                                        input {
                                            r#type: "password",
                                            class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                                            placeholder: "Confirm encryption password",
                                            value: "{nsec_pass_confirm}",
                                            oninput: move |evt| nsec_pass_confirm.set(evt.value()),
                                        }
                                        button {
                                            r#type: "button",
                                            class: "w-full py-2.5 px-4 rounded-xl bg-primary text-primary-foreground font-semibold text-sm hover:bg-primary/90 disabled:opacity-50 transition",
                                            disabled: *auth_busy.read(),
                                            onclick: move |_| {
                                                if !require_terms() {
                                                    return;
                                                }
                                                let k = nsec_input.read().trim().to_string();
                                                let p1 = nsec_pass.read().clone();
                                                let p2 = nsec_pass_confirm.read().clone();
                                                if k.is_empty() || p1.len() < 8 || p1 != p2 {
                                                    auth_error.set(Some("Enter your nsec and matching 8+ char password.".to_string()));
                                                    return;
                                                }
                                                auth_busy.set(true);
                                                auth_error.set(None);
                                                was_new_signup.set(false);
                                                spawn(async move {
                                                    match auth_store::login_with_nsec(&k, &p1).await {
                                                        Ok(()) => {
                                                            auth_busy.set(false);
                                                            step.set(WelcomeStep::Discovering);
                                                        }
                                                        Err(e) => {
                                                            auth_error.set(Some(e));
                                                            auth_busy.set(false);
                                                        }
                                                    }
                                                });
                                            },
                                            if *auth_busy.read() { "Signing In..." } else { "Sign In with nsec" }
                                        }
                                    }

                                    div { class: "border-t border-border pt-3 space-y-2",
                                        label { class: "block text-xs font-semibold text-foreground",
                                            "Read-Only Public Key (npub)"
                                        }
                                        div { class: "flex gap-2",
                                            input {
                                                class: "flex-1 px-3 py-2 text-sm rounded-lg border border-border bg-background",
                                                placeholder: "npub1...",
                                                value: "{npub_input}",
                                                oninput: move |evt| npub_input.set(evt.value()),
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-4 py-2 text-sm font-medium rounded-lg border border-border hover:bg-accent disabled:opacity-50",
                                                disabled: *auth_busy.read() || npub_input.read().trim().is_empty(),
                                                onclick: move |_| {
                                                    if !require_terms() {
                                                        return;
                                                    }
                                                    let pk = npub_input.read().trim().to_string();
                                                    auth_busy.set(true);
                                                    auth_error.set(None);
                                                    spawn(async move {
                                                        match auth_store::login_with_npub(&pk).await {
                                                            Ok(()) => {
                                                                auth_busy.set(false);
                                                                navigator.push(Route::Home { list: String::new() });
                                                            }
                                                            Err(e) => {
                                                                auth_error.set(Some(e));
                                                                auth_busy.set(false);
                                                            }
                                                        }
                                                    });
                                                },
                                                "Enter Read-Only"
                                            }
                                        }
                                    }
                                }
                            }

                            if let Some(err) = auth_error.read().as_ref() {
                                div { class: "p-3 rounded-lg bg-destructive/10 border border-destructive/30 text-destructive text-xs",
                                    "{err}"
                                }
                            }
                        }
                    },

                    // ── STEP 2: Silent Returning-User Hydration ──
                    WelcomeStep::Discovering => rsx! {
                        div { class: "rounded-2xl border border-border bg-card p-8 text-center space-y-3",
                            div { class: "text-4xl animate-pulse", "🔄" }
                            h2 { class: "text-lg font-bold", "Checking your Nostr relays & encrypted backups..." }
                            p { class: "text-sm text-muted-foreground",
                                "We're checking for existing relays, contacts, and wallet backups so we never overwrite anything."
                            }
                        }
                    },

                    WelcomeStep::WelcomeBack => {
                        let d = discovery.read().clone();
                        rsx! {
                            div { class: "rounded-2xl border border-border bg-card p-6 space-y-4",
                                div { class: "flex items-center gap-3",
                                    span { class: "text-3xl", "👋" }
                                    div {
                                        h2 { class: "text-lg font-bold", "Welcome back!" }
                                        p { class: "text-xs text-muted-foreground", "We synced your existing Nostr setup." }
                                    }
                                }
                                div { class: "grid grid-cols-2 gap-2 text-xs",
                                    div { class: "p-3 rounded-lg bg-accent/40 border border-border",
                                        p { class: "text-muted-foreground", "Following" }
                                        p { class: "text-base font-bold", "{d.follow_count} accounts" }
                                    }
                                    div { class: "p-3 rounded-lg bg-accent/40 border border-border",
                                        p { class: "text-muted-foreground", "Wallet & Keys" }
                                        p { class: "text-base font-bold",
                                            if d.has_funds_key {
                                                "Unified Phrase Ready"
                                            } else if d.has_cashu_wallet_event || d.has_legacy_mostro_mnemonic {
                                                "Existing Wallet Found"
                                            } else {
                                                "Not configured"
                                            }
                                        }
                                    }
                                }
                                div { class: "flex justify-between items-center pt-2",
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-2 text-xs rounded-lg border border-border hover:bg-accent",
                                        onclick: move |_| step.set(WelcomeStep::FollowPacks),
                                        "Explore Follow Packs"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-5 py-2.5 text-sm font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90",
                                        onclick: move |_| {
                                            navigator.push(Route::Home { list: String::new() });
                                        },
                                        "Enter App →"
                                    }
                                }
                            }
                        }
                    }

                    // ── STEP 3: Unified 12-Word BIP-39 Funds Recovery Phrase ──
                    WelcomeStep::FundsKey => {
                        let words: Vec<String> = generated_funds_phrase
                            .read()
                            .split_whitespace()
                            .map(str::to_string)
                            .collect();
                        let skip_to_next = move || {
                            let mut s = step;
                            if discovery.peek().follow_count == 0 {
                                s.set(WelcomeStep::FollowPacks);
                            } else {
                                s.set(WelcomeStep::FeatureHubs);
                            }
                        };
                        rsx! {
                            div { class: "rounded-2xl border border-border bg-card p-6 space-y-4",
                                div { class: "space-y-1",
                                    h2 { class: "text-lg font-bold", "Set Up Your 12-Word Funds Recovery Phrase" }
                                    p { class: "text-xs text-muted-foreground",
                                        "One standard BIP-39 phrase deterministically recovers your Cashu ecash wallet (NUT-13 + P2PK nutzaps) and Mostro P2P trades — even when signing in with a browser extension, bunker, or Amber."
                                    }
                                }

                                div { class: "flex gap-2 p-1 rounded-lg bg-muted",
                                    button {
                                        r#type: "button",
                                        class: if *funds_mode.read() == "generate" {
                                            "flex-1 py-2 text-xs font-semibold rounded-md bg-background text-foreground shadow-sm"
                                        } else {
                                            "flex-1 py-2 text-xs font-medium rounded-md text-muted-foreground"
                                        },
                                        onclick: move |_| {
                                            funds_mode.set("generate");
                                            funds_error.set(None);
                                        },
                                        "Generate New 12 Words"
                                    }
                                    button {
                                        r#type: "button",
                                        class: if *funds_mode.read() == "import" {
                                            "flex-1 py-2 text-xs font-semibold rounded-md bg-background text-foreground shadow-sm"
                                        } else {
                                            "flex-1 py-2 text-xs font-medium rounded-md text-muted-foreground"
                                        },
                                        onclick: move |_| {
                                            funds_mode.set("import");
                                            funds_error.set(None);
                                        },
                                        "Import 12 / 24 Words"
                                    }
                                }

                                if *funds_mode.read() == "generate" {
                                    div { class: "space-y-3",
                                        div { class: "grid grid-cols-3 gap-2 p-3 rounded-xl bg-accent/35 border border-border font-mono text-xs",
                                            for (idx, word) in words.iter().enumerate() {
                                                div {
                                                    key: "{idx}",
                                                    class: "flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg bg-background border border-border/60",
                                                    span { class: "text-muted-foreground select-none", "{idx + 1}." }
                                                    span { class: "font-semibold", "{word}" }
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-2",
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent",
                                                onclick: move |_| {
                                                    let p = generated_funds_phrase.read().clone();
                                                    spawn(async move {
                                                        if crate::platform::clipboard::copy_to_clipboard(&p).await.is_ok() {
                                                            funds_copied.set(true);
                                                            crate::platform::timer::sleep_ms(2000).await;
                                                            funds_copied.set(false);
                                                        }
                                                    });
                                                },
                                                if *funds_copied.read() { "Copied!" } else { "Copy 12 Words" }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent",
                                                onclick: move |_| {
                                                    if let Ok(fresh) = onboarding::generate_funds_mnemonic() {
                                                        generated_funds_phrase.set(fresh.0.clone());
                                                        funds_backup_checked.set(false);
                                                    }
                                                },
                                                "Regenerate"
                                            }
                                        }
                                        label { class: "flex items-start gap-2 text-xs text-muted-foreground cursor-pointer",
                                            input {
                                                r#type: "checkbox",
                                                "data-testid": "welcome-funds-confirm-checkbox",
                                                class: "mt-0.5 rounded border-border",
                                                checked: *funds_backup_checked.read(),
                                                onchange: move |evt| funds_backup_checked.set(evt.checked()),
                                            }
                                            span { "I have safely backed up my 12-word Funds Recovery Phrase." }
                                        }
                                    }
                                } else {
                                    textarea {
                                        class: "w-full h-24 p-3 text-xs font-mono rounded-lg border border-border bg-background resize-none",
                                        placeholder: "Enter your existing 12 or 24 BIP-39 words separated by spaces...",
                                        value: "{import_funds_input}",
                                        oninput: move |evt| import_funds_input.set(evt.value()),
                                    }
                                }

                                if let Some(err) = funds_error.read().as_ref() {
                                    div { class: "p-3 rounded-lg bg-destructive/10 border border-destructive/30 text-destructive text-xs",
                                        "{err}"
                                    }
                                }

                                div { class: "flex items-center justify-between pt-2",
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-2 text-xs text-muted-foreground hover:text-foreground",
                                        onclick: move |_| skip_to_next(),
                                        "Skip for now"
                                    }
                                    button {
                                        r#type: "button",
                                        "data-testid": "welcome-funds-continue-btn",
                                        class: "px-5 py-2.5 text-sm font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50",
                                        disabled: *funds_busy.read(),
                                        onclick: move |_| {
                                            let phrase = if *funds_mode.read() == "generate" {
                                                if !*funds_backup_checked.read() {
                                                    funds_error.set(Some("Please confirm you backed up your 12 words.".to_string()));
                                                    return;
                                                }
                                                generated_funds_phrase.read().clone()
                                            } else {
                                                import_funds_input.read().clone()
                                            };
                                            funds_busy.set(true);
                                            funds_error.set(None);
                                            spawn(async move {
                                                match onboarding::store_funds_mnemonic(&phrase) {
                                                    Ok(()) => {
                                                        onboarding::set_funds_schema_version(FUNDS_SCHEMA_V2);
                                                        dioxus_core::spawn_forever(async move {
                                                            let _ = crate::stores::user_prefs::sidecar::publish_main_now().await;
                                                        });
                                                        funds_busy.set(false);
                                                        if discovery.peek().follow_count == 0 {
                                                            step.set(WelcomeStep::FollowPacks);
                                                        } else {
                                                            step.set(WelcomeStep::FeatureHubs);
                                                        }
                                                    }
                                                    Err(e) => {
                                                        funds_error.set(Some(e));
                                                        funds_busy.set(false);
                                                    }
                                                }
                                            });
                                        },
                                        if *funds_busy.read() { "Saving..." } else { "Save & Continue →" }
                                    }
                                }
                            }
                        }
                    }

                    // ── STEP 4: Find People via Follow Packs (Kind 39089) ──
                    WelcomeStep::FollowPacks => {
                        let q = pack_search.read().trim().to_ascii_lowercase();
                        let cat_id = active_category.read().clone();
                        let cat_keywords: Option<&[&str]> = CURATED_PACK_CATEGORIES
                            .iter()
                            .find(|c| c.id == cat_id)
                            .map(|c| c.keywords);
                        let filtered_packs: Vec<StarterPack> = packs
                            .read()
                            .iter()
                            .filter(|p| {
                                let hay = format!(
                                    "{} {}",
                                    p.name.to_ascii_lowercase(),
                                    p.description.as_deref().unwrap_or("").to_ascii_lowercase()
                                );
                                let matches_q = q.is_empty() || hay.contains(&q);
                                let matches_cat = match cat_keywords {
                                    None => true,
                                    Some(kws) => kws.iter().any(|kw| hay.contains(kw)),
                                };
                                matches_q && matches_cat
                            })
                            .cloned()
                            .collect();
                        let selected_count = selected_follows.read().len();

                        rsx! {
                            div { class: "rounded-2xl border border-border bg-card p-6 space-y-4",
                                div { class: "space-y-1",
                                    h2 { class: "text-lg font-bold", "Find People with Follow Packs" }
                                    p { class: "text-xs text-muted-foreground",
                                        "Pick starter packs or individual people below. We'll publish one single follow batch and warm up your Home feed immediately."
                                    }
                                }

                                // Category pills
                                div { class: "flex flex-wrap gap-1.5",
                                    button {
                                        r#type: "button",
                                        class: if *active_category.read() == "all" {
                                            "px-3 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground"
                                        } else {
                                            "px-3 py-1 text-xs rounded-full bg-muted text-muted-foreground hover:text-foreground"
                                        },
                                        onclick: move |_| active_category.set("all".to_string()),
                                        "All Topics"
                                    }
                                    for cat in CURATED_PACK_CATEGORIES.iter() {
                                        button {
                                            key: "{cat.id}",
                                            r#type: "button",
                                            title: "{cat.description}",
                                            class: if *active_category.read() == cat.id {
                                                "px-3 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground"
                                            } else {
                                                "px-3 py-1 text-xs rounded-full bg-muted text-muted-foreground hover:text-foreground"
                                            },
                                            onclick: move |_| active_category.set(cat.id.to_string()),
                                            "{cat.label}"
                                        }
                                    }
                                }

                                // Search + paste naddr1...
                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                    input {
                                        class: "px-3 py-2 text-xs rounded-lg border border-border bg-background",
                                        placeholder: "Filter packs by keyword...",
                                        value: "{pack_search}",
                                        oninput: move |evt| pack_search.set(evt.value()),
                                    }
                                    div { class: "flex gap-1.5",
                                        input {
                                            class: "flex-1 px-3 py-2 text-xs rounded-lg border border-border bg-background",
                                            placeholder: "Paste pack naddr1...",
                                            value: "{naddr_input}",
                                            oninput: move |evt| naddr_input.set(evt.value()),
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-2 text-xs font-medium rounded-lg border border-border hover:bg-accent",
                                            onclick: move |_| {
                                                let raw = naddr_input.read().trim().to_string();
                                                if raw.is_empty() {
                                                    return;
                                                }
                                                naddr_error.set(None);
                                                spawn(async move {
                                                    match packs_store::fetch_pack_by_naddr(&raw).await {
                                                        Ok(Some(pack)) => {
                                                            let mut cur = packs.write();
                                                            if !cur.iter().any(|p| p.naddr == pack.naddr) {
                                                                cur.insert(0, pack);
                                                            }
                                                            naddr_input.set(String::new());
                                                        }
                                                        Ok(None) => naddr_error.set(Some("Pack not found on relays.".to_string())),
                                                        Err(e) => naddr_error.set(Some(e)),
                                                    }
                                                });
                                            },
                                            "Load"
                                        }
                                    }
                                }
                                if let Some(err) = naddr_error.read().as_ref() {
                                    p { class: "text-xs text-destructive", "{err}" }
                                }

                                // Pack list
                                if *packs_loading.read() {
                                    p { class: "text-xs text-muted-foreground py-6 text-center",
                                        "Discovering starter packs from Nostr relays..."
                                    }
                                } else if filtered_packs.is_empty() {
                                    div { class: "py-6 text-center space-y-1",
                                        p { class: "text-sm font-medium", "No starter packs matched right now" }
                                        p { class: "text-xs text-muted-foreground",
                                            "Paste any NIP-51 Follow Pack naddr1... above, or continue and browse /packs anytime."
                                        }
                                    }
                                } else {
                                    div { class: "space-y-2.5 max-h-80 overflow-y-auto pr-1",
                                        for pack in filtered_packs.iter() {
                                            {
                                                let pack_naddr = pack.naddr.clone();
                                                let pack_members = pack.members.clone();
                                                let member_count = pack_members.len();
                                                let all_selected = !pack_members.is_empty()
                                                    && pack_members
                                                        .iter()
                                                        .all(|m| selected_follows.read().contains_key(&m.pubkey));
                                                let is_expanded = expanded_pack.read().as_deref() == Some(pack_naddr.as_str());
                                                let members_for_toggle = pack_members.clone();
                                                let members_for_expand = pack_members.clone();
                                                let naddr_for_expand = pack_naddr.clone();
                                                rsx! {
                                                    div {
                                                        key: "{pack_naddr}",
                                                        class: "rounded-xl border border-border bg-background p-3.5 space-y-2",
                                                        div { class: "flex items-start justify-between gap-3",
                                                            div { class: "min-w-0",
                                                                h3 { class: "text-sm font-semibold truncate", "{pack.name}" }
                                                                if let Some(desc) = &pack.description {
                                                                    p { class: "text-xs text-muted-foreground line-clamp-2", "{desc}" }
                                                                }
                                                                p { class: "text-[11px] text-muted-foreground mt-1",
                                                                    "{member_count} people"
                                                                }
                                                            }
                                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                                button {
                                                                    r#type: "button",
                                                                    class: "px-2.5 py-1 text-xs rounded-lg border border-border hover:bg-accent",
                                                                    onclick: move |_| {
                                                                        if is_expanded {
                                                                            expanded_pack.set(None);
                                                                        } else {
                                                                            expanded_pack.set(Some(naddr_for_expand.clone()));
                                                                            for m in members_for_expand.iter().take(24) {
                                                                                profiles::queue_profile_request(m.pubkey.clone());
                                                                            }
                                                                        }
                                                                    },
                                                                    if is_expanded { "Hide" } else { "Preview" }
                                                                }
                                                                button {
                                                                    r#type: "button",
                                                                    class: if all_selected {
                                                                        "px-3 py-1 text-xs font-semibold rounded-lg bg-emerald-600 text-white"
                                                                    } else {
                                                                        "px-3 py-1 text-xs font-semibold rounded-lg bg-primary text-primary-foreground"
                                                                    },
                                                                    onclick: move |_| {
                                                                        let mut map = selected_follows.write();
                                                                        if all_selected {
                                                                            for m in &members_for_toggle {
                                                                                map.remove(&m.pubkey);
                                                                            }
                                                                        } else {
                                                                            for m in &members_for_toggle {
                                                                                map.entry(m.pubkey.clone())
                                                                                    .or_insert_with(|| m.relay_hint.clone());
                                                                            }
                                                                        }
                                                                    },
                                                                    if all_selected { "Selected ✓" } else { "Select Pack" }
                                                                }
                                                            }
                                                        }
                                                        if is_expanded {
                                                            div { class: "pt-2 border-t border-border/60 grid grid-cols-1 sm:grid-cols-2 gap-1.5 max-h-44 overflow-y-auto",
                                                                for member in pack_members.iter() {
                                                                    {
                                                                        let pk = member.pubkey.clone();
                                                                        let hint = member.relay_hint.clone();
                                                                        let checked = selected_follows.read().contains_key(&pk);
                                                                        let display = profiles::get_cached_profile(&pk)
                                                                            .map(|p| p.get_display_name())
                                                                            .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&pk));
                                                                        rsx! {
                                                                            label {
                                                                                key: "{pk}",
                                                                                class: "flex items-center gap-2 px-2 py-1 rounded hover:bg-accent/40 text-xs cursor-pointer",
                                                                                input {
                                                                                    r#type: "checkbox",
                                                                                    checked,
                                                                                    onchange: move |evt| {
                                                                                        let mut map = selected_follows.write();
                                                                                        if evt.checked() {
                                                                                            map.insert(pk.clone(), hint.clone());
                                                                                        } else {
                                                                                            map.remove(&pk);
                                                                                        }
                                                                                    },
                                                                                }
                                                                                span { class: "truncate", "{display}" }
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

                                if let Some(err) = follow_error.read().as_ref() {
                                    p { class: "text-xs text-destructive", "{err}" }
                                }

                                div { class: "flex items-center justify-between pt-2",
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-2 text-xs text-muted-foreground hover:text-foreground",
                                        onclick: move |_| step.set(WelcomeStep::FeatureHubs),
                                        "Skip for now"
                                    }
                                    button {
                                        r#type: "button",
                                        "data-testid": "welcome-follows-continue-btn",
                                        class: "px-5 py-2.5 text-sm font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50",
                                        disabled: *follow_busy.read(),
                                        onclick: move |_| {
                                            let targets: Vec<(String, Option<String>)> = selected_follows
                                                .read()
                                                .iter()
                                                .map(|(pk, hint)| (pk.clone(), hint.clone()))
                                                .collect();
                                            if targets.is_empty() {
                                                step.set(WelcomeStep::FeatureHubs);
                                                return;
                                            }
                                            follow_busy.set(true);
                                            follow_error.set(None);
                                            spawn(async move {
                                                let pubkeys: HashSet<nostr::key::PublicKey> = targets
                                                    .iter()
                                                    .filter_map(|(pk, _)| nostr::key::PublicKey::parse(pk).ok())
                                                    .collect();
                                                match nostr_client::follow_users_batch_with_hints(targets).await {
                                                    Ok(_) => {
                                                        // Warm profiles + outbox relays in background for first Home paint.
                                                        dioxus_core::spawn_forever(async move {
                                                            let _ = profiles::fetch_profiles_batch_native(pubkeys).await;
                                                        });
                                                        follow_busy.set(false);
                                                        step.set(WelcomeStep::FeatureHubs);
                                                    }
                                                    Err(e) => {
                                                        follow_error.set(Some(e));
                                                        follow_busy.set(false);
                                                    }
                                                }
                                            });
                                        },
                                        if *follow_busy.read() {
                                            "Following..."
                                        } else if selected_count > 0 {
                                            "Follow {selected_count} & Continue →"
                                        } else {
                                            "Continue →"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // ── STEP 5: Feature Hubs & Network Defaults ──
                    WelcomeStep::FeatureHubs => {
                        let d = discovery.read().clone();
                        let needs_network_defaults =
                            !d.has_nip65_relays || !d.has_dm_relays || !d.has_blossom_servers;
                        rsx! {
                            div { class: "rounded-2xl border border-border bg-card p-6 space-y-5",
                                div { class: "space-y-1",
                                    h2 { class: "text-lg font-bold", "Customize Your Feature Hubs" }
                                    p { class: "text-xs text-muted-foreground",
                                        "Choose which areas appear first in your sidebar. Every feature remains accessible anytime."
                                    }
                                }

                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                                    for preset in FEATURE_HUB_PRESETS.iter() {
                                        {
                                            let id = preset.id.to_string();
                                            let active = enabled_hubs.read().contains(&id);
                                            rsx! {
                                                label {
                                                    key: "{preset.id}",
                                                    class: if active {
                                                        "p-3 rounded-xl border border-primary bg-primary/5 cursor-pointer flex items-start gap-2.5"
                                                    } else {
                                                        "p-3 rounded-xl border border-border bg-background cursor-pointer flex items-start gap-2.5"
                                                    },
                                                    input {
                                                        r#type: "checkbox",
                                                        class: "mt-0.5 rounded border-border",
                                                        checked: active,
                                                        onchange: move |evt| {
                                                            let mut set = enabled_hubs.write();
                                                            if evt.checked() {
                                                                set.insert(id.clone());
                                                            } else {
                                                                set.remove(&id);
                                                            }
                                                        },
                                                    }
                                                    div {
                                                        p { class: "text-xs font-semibold text-foreground", "{preset.title}" }
                                                        p { class: "text-[11px] text-muted-foreground", "{preset.description}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                if needs_network_defaults {
                                    div { class: "p-3.5 rounded-xl border border-border bg-accent/30 space-y-1.5",
                                        label { class: "flex items-start gap-2 text-xs text-foreground cursor-pointer",
                                            input {
                                                r#type: "checkbox",
                                                class: "mt-0.5 rounded border-border",
                                                checked: *publish_missing_defaults.read(),
                                                onchange: move |evt| publish_missing_defaults.set(evt.checked()),
                                            }
                                            span {
                                                strong { "Publish recommended defaults for missing lists" }
                                                " (NIP-65 relays, NIP-17 DM inbox relays, and Blossom media server — never overwrites existing lists)."
                                            }
                                        }
                                    }
                                }

                                if let Some(err) = finish_error.read().as_ref() {
                                    p { class: "text-xs text-destructive", "{err}" }
                                }

                                div { class: "flex justify-end pt-2",
                                    button {
                                        r#type: "button",
                                        "data-testid": "welcome-finish-btn",
                                        class: "px-6 py-2.5 text-sm font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50",
                                        disabled: *finish_busy.read(),
                                        onclick: move |_| {
                                            finish_busy.set(true);
                                            finish_error.set(None);
                                            let chosen = enabled_hubs.read().clone();
                                            let publish_defaults = *publish_missing_defaults.read();
                                            let disc = discovery.read().clone();
                                            spawn(async move {
                                                // Build prioritized sidebar order from selected hubs.
                                                let mut ordered: Vec<SidebarItem> = Vec::new();
                                                for preset in FEATURE_HUB_PRESETS {
                                                    if chosen.contains(preset.id) {
                                                        for &item in preset.items {
                                                            if !ordered.contains(&item) {
                                                                ordered.push(item);
                                                            }
                                                        }
                                                    }
                                                }
                                                for required in [SidebarItem::Home, SidebarItem::Profile, SidebarItem::Settings] {
                                                    if !ordered.contains(&required) {
                                                        ordered.push(required);
                                                    }
                                                }
                                                let slot_count = *sidebar_store::SIDEBAR_SLOT_COUNT.peek();
                                                let _ = sidebar_store::save_sidebar_preferences(ordered, slot_count).await;

                                                // Publish missing default network lists & unified prefs in background
                                                // so navigating into Home is instant (never overwrites remote lists).
                                                dioxus_core::spawn_forever(async move {
                                                    if publish_defaults {
                                                        if let Some(client) = nostr_client::get_client() {
                                                            if !disc.has_nip65_relays {
                                                                let defaults = relay::default_relays();
                                                                let _ = relay::publish_relay_list(defaults, client.clone()).await;
                                                            }
                                                            if !disc.has_dm_relays {
                                                                let dm_defaults = relay::default_dm_relays();
                                                                let _ = relay::publish_dm_relay_list(dm_defaults, client).await;
                                                            }
                                                        }
                                                        if !disc.has_blossom_servers {
                                                            let _ = blossom_store::publish_user_servers().await;
                                                        }
                                                    }
                                                    let _ = crate::stores::user_prefs::sidecar::publish_main_now().await;
                                                });
                                                finish_busy.set(false);
                                                navigator.push(Route::Home { list: String::new() });
                                            });
                                        },
                                        if *finish_busy.read() { "Finishing Setup..." } else { "Finish & Open nostr.blue →" }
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
