//! Unified 6-Step Welcome & Onboarding Flow (`/welcome`)
//!
//! 1. **Welcome / Sign In or Sign Up**:
//!    - Signer-first ordering (Android NIP-55, Web NIP-07, NIP-46 `bunker://` + QR `nostrconnect://`,
//!      Sign in with Google Drive backup/restore, Create New Account, `nsec` login, read-only `npub`)
//!    - Unified App-Wide Terms checkbox + feature-aware expandable policy summary
//!    - Pre-connect Tor/SOCKS5 proxy toggle on native builds (`desktop` / `mobile`)
//!    - Prominent **"Browse as Guest"** escape hatch to `/explore`
//! 2. **Silent Returning-User Hydration**:
//!    - Checks `UserPrefsBlob`, `kind 0`, `kind 3`, `kind 10002`, `kind 10050`, `kind 10063`, `kind 17375`
//!    - Never overwrites remote state; returning users see a 4-tile Network Health summary
//!      (Profile, Relays, Blossom, Follows) with a 1-click **"Fix Missing Setup"** path
//! 3. **Payments & Unified 12-Word BIP-39 Funds Recovery Phrase**:
//!    - Strictly feature-gated (`cashu`, `web` WebLN, `external_payment_uris`); never forces a
//!      BIP-39 phrase on `playstore` / non-`cashu` builds
//! 4. **Find People via NIP-51 Follow Packs (`kind 39089`)**:
//!    - Category pills (including Gaming & Builders) + curated batch fetch + live discovery +
//!      keyword search + `naddr1...` paste + expandable member preview
//! 5. **Feature Hubs, Blossom Media Server Setup (`kind 10063`), Quick Profile (`kind 0`) & Defaults**:
//!    - Feature-gated sidebar hub presets (including Games, Sites & Media Storage)
//!    - Preserves existing `FastPass` / pinned NIP-5A/5D nsites on save
//!    - Inline `BlossomServerManager` in draft mode so users configure & publish `kind 10063`
//!    - Optional non-blocking quick `kind 0` profile (display name, bio, Blossom avatar upload)
//! 6. **Interactive `+` Fold-Out Tour & Customization Guide**

use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;

use crate::components::BlossomServerManager;
#[cfg(feature = "bch")]
use crate::components::icons::BchIcon;
#[cfg(feature = "scruple")]
use crate::components::icons::ScrupleIcon;
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, BitcoinIcon, CheckCircleIcon, CheckIcon, CloudIcon,
    GlobeIcon, KeyIcon, RefreshIcon, SettingsIcon, SparklesIcon, SpinnerIcon, UploadIcon, UserIcon,
};
use crate::components::login_section::{AuthCompleted, AuthSignInCard};
use crate::hooks::use_file_picker::{use_file_picker, FileSpec};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::onboarding::{
    self, OnboardingDiscovery, CURATED_PACK_CATEGORIES, CURATED_STARTER_PACK_NADDRS,
};
use crate::stores::social::packs_store::{self, StarterPack};
use crate::stores::ui::settings_store::{self, FaithTradition, PaymentPreferences};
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
    ControlsTour,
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
        items: &[SidebarItem::Messages, SidebarItem::Marmot, SidebarItem::Groups, SidebarItem::Chats],
    },
    FeatureHubPreset {
        id: "games_sites",
        title: "Games, Sites & Media Storage",
        description: "Nostr Games arcade, sandboxed NIP-5A/5D sites & napplets, Blossom vault",
        default_on: true,
        items: &[SidebarItem::Games, SidebarItem::Sites, SidebarItem::Blossom],
    },
    #[cfg(any(
        feature = "cashu",
        feature = "scruple",
        feature = "bch",
        feature = "spark"
    ))]
    FeatureHubPreset {
        id: "wallet",
        title: "Multi-Currency Wallet",
        description: "Unified /wallet hub for Bitcoin (Spark, Cashu, NWC, CLINK), Bitcoin Cash, and Scruple",
        default_on: true,
        items: &[SidebarItem::WalletHub],
    },
    #[cfg(feature = "mostro")]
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
    #[cfg(feature = "code_hosting")]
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
    #[cfg(feature = "marketplace")]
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
    #[cfg(feature = "scripture")]
    FeatureHubPreset {
        id: "faith",
        title: "Faith & Scripture",
        description: "Bible & Quran readers, study tools, Verse of the Day, and NIP-84 highlights",
        default_on: false,
        items: &[SidebarItem::Faith],
    },
];

#[component]
pub fn Welcome() -> Element {
    let navigator = use_navigator();
    let mut step = use_signal(|| WelcomeStep::Auth);

    // Step 1 → Step 2 handoff state
    let mut was_new_signup = use_signal(|| false);

    // Step 2 discovery state
    let mut discovery = use_signal(OnboardingDiscovery::default);
    let discovery_guard = use_stale_guard();

    // Step 3 payments & unified funds key state
    let mut welcome_payments_enabled = use_signal(|| true);
    let mut welcome_selected_rails = use_signal(|| {
        use nostrblue_protocol::wallet_keys::PaymentAssetKind;
        #[cfg_attr(not(feature = "external_payment_uris"), allow(unused_mut))]
        let mut rails = PaymentPreferences::default_build_rails_for_asset(PaymentAssetKind::BtcSats);
        #[cfg(feature = "external_payment_uris")]
        {
            rails.push(nostrblue_protocol::wallet_keys::rail_ids::NIP_A3_PAYTO.to_string());
        }
        rails
    });
    let mut welcome_payments_hydrated = use_signal(|| false);
    let welcome_asset_memory =
        use_signal(HashMap::<nostrblue_protocol::wallet_keys::PaymentAssetKind, Vec<String>>::new);
    let mut show_welcome_nwc_modal = use_signal(|| false);
    let mut funds_mode = use_signal(|| "generate"); // "generate" | "import"
    let mut generated_funds_phrase = use_signal(|| {
        onboarding::generate_funds_mnemonic().unwrap_or_default()
    });
    let mut import_funds_input = use_signal(crate::utils::zeroize_string::ZeroizeString::default);
    let mut revealed_saved_phrase =
        use_signal(crate::utils::zeroize_string::ZeroizeString::default);
    let mut funds_vault_flush_pending = use_signal(|| false);
    let mut funds_backup_checked = use_signal(|| false);
    let mut funds_unverified_override = use_signal(|| false);
    let mut funds_backup_retrying = use_signal(|| false);
    let mut funds_copied = use_signal(|| false);
    let mut funds_busy = use_signal(|| false);
    let mut funds_error = use_signal(|| Option::<String>::None);
    #[cfg(feature = "bch")]
    let mut welcome_publish_bch_address = use_signal(|| true);

    // Top-level reactive guard watching `FUNDS_KEY_READY` & `USER_PREFS_STATE`:
    // if a returning user's synced Funding Key finishes decrypting while they are
    // on Step 3, zeroize the unused generated phrase and keep the restored key.
    // On Step 3 revisits where no Funding Key is stored yet, re-hydrate/regenerate
    // the phrase buffer if it was previously zeroized so the word grid is never empty.
    use_effect(move || {
        let on_funds_step = *step.read() == WelcomeStep::FundsKey;
        let is_signup = *was_new_signup.read();
        let key_ready = *onboarding::FUNDS_KEY_READY.read();
        let prefs_state = crate::stores::user_prefs::USER_PREFS_STATE.read().clone();
        if !on_funds_step {
            if let Ok(mut rev) = revealed_saved_phrase.try_write()
                && !rev.is_empty()
            {
                *rev = crate::utils::zeroize_string::ZeroizeString::default();
            }
            return;
        }
        // Hydrate Step 3 from synced returning-user preferences once before manual edits.
        if !*welcome_payments_hydrated.peek() {
            let settings_snap = settings_store::SETTINGS.peek().clone();
            if settings_snap.payments.configured {
                welcome_payments_enabled.set(settings_snap.payments.enabled);
                welcome_selected_rails.set(
                    settings_snap
                        .payments
                        .effective_ordered_rails(&settings_snap),
                );
                welcome_payments_hydrated.set(true);
            }
        }
        if key_ready {
            if let Ok(mut g) = generated_funds_phrase.try_write() {
                *g = crate::utils::zeroize_string::ZeroizeString::default();
            }
            if let Ok(mut imp) = import_funds_input.try_write() {
                *imp = crate::utils::zeroize_string::ZeroizeString::default();
            }
            if !*funds_vault_flush_pending.peek() {
                funds_error.set(None);
            }
        } else {
            let phrase_empty = generated_funds_phrase.peek().trim().is_empty();
            if phrase_empty {
                if matches!(onboarding::try_load_funds_mnemonic(), Ok(Some(_))) {
                    onboarding::init_for_active_account();
                } else if let Ok(fresh) = onboarding::generate_funds_mnemonic() {
                    generated_funds_phrase.set(fresh);
                    funds_backup_checked.set(false);
                }
            }
            if !is_signup
                && !matches!(
                    prefs_state,
                    crate::stores::ui::sidebar_store::Nip78LoadState::Loaded
                        | crate::stores::ui::sidebar_store::Nip78LoadState::LoadedDefaults
                )
                && !*funds_unverified_override.peek()
                && *funds_mode.peek() == "generate"
            {
                funds_mode.set("import");
            }
        }
    });

    use_drop(move || {
        if let Ok(mut g) = generated_funds_phrase.try_write() {
            *g = crate::utils::zeroize_string::ZeroizeString::default();
        }
        if let Ok(mut imp) = import_funds_input.try_write() {
            *imp = crate::utils::zeroize_string::ZeroizeString::default();
        }
        if let Ok(mut rev) = revealed_saved_phrase.try_write() {
            *rev = crate::utils::zeroize_string::ZeroizeString::default();
        }
    });

    // Step 4 follow packs state
    let mut packs = use_signal(Vec::<StarterPack>::new);
    let mut packs_loading = use_signal(|| false);
    let mut packs_loaded = use_signal(|| false);
    let packs_guard = use_stale_guard();
    let mut active_category = use_signal(|| "all".to_string());
    let mut pack_search = use_signal(String::new);
    let mut naddr_input = use_signal(String::new);
    let mut naddr_error = use_signal(|| Option::<String>::None);
    let mut expanded_pack = use_signal(|| Option::<String>::None);
    // pubkey_hex -> optional relay_hint
    let mut selected_follows = use_signal(HashMap::<String, Option<String>>::new);
    let mut follow_busy = use_signal(|| false);
    let mut follow_error = use_signal(|| Option::<String>::None);

    // Step 5 feature hubs, Blossom draft servers, quick profile, and network defaults
    let mut enabled_hubs = use_signal(|| {
        #[allow(unused_mut)]
        let mut hubs: HashSet<String> = FEATURE_HUB_PRESETS
            .iter()
            .filter(|h| h.default_on)
            .map(|h| h.id.to_string())
            .collect();
        #[cfg(feature = "scripture")]
        if crate::stores::settings_store::SETTINGS.peek().faith.is_active() {
            hubs.insert("faith".to_string());
        }
        hubs
    });
    let mut selected_faith_traditions = use_signal(|| {
        let cur = &crate::stores::settings_store::SETTINGS.peek().faith;
        if cur.traditions.is_empty() {
            vec![FaithTradition::Bible]
        } else {
            cur.traditions.clone()
        }
    });
    let mut publish_missing_defaults = use_signal(|| true);
    let mut draft_blossom_servers = use_signal(|| {
        blossom_store::RECOMMENDED_DEFAULT_SERVERS
            .iter()
            .map(|s| (*s).to_string())
            .collect::<Vec<String>>()
    });
    let mut blossom_draft_seeded = use_signal(|| false);
    let mut quick_profile_name = use_signal(String::new);
    let mut quick_profile_bio = use_signal(String::new);
    let mut quick_profile_picture = use_signal(String::new);
    #[cfg(feature = "bch")]
    let mut quick_profile_bch_address = use_signal(String::new);
    let avatar_uploading = use_signal(|| false);
    let avatar_error = use_signal(|| Option::<String>::None);
    let avatar_picker = use_file_picker();
    let mut finish_busy = use_signal(|| false);
    let mut finish_error = use_signal(|| Option::<String>::None);

    // Run Step 2 discovery whenever we enter `WelcomeStep::Discovering`
    use_effect(move || {
        if *step.read() != WelcomeStep::Discovering {
            return;
        }
        let is_signup = *was_new_signup.peek();
        let stamp = discovery_guard.bump();
        spawn(async move {
            if is_signup {
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "welcome_accept_terms",
                    async move {
                        let _ = onboarding::accept_app_terms_and_sync().await;
                    },
                );
                discovery.set(OnboardingDiscovery::for_new_signup());
                step.set(WelcomeStep::FundsKey);
                return;
            }
            let info = onboarding::discover_returning_user_state().await;
            if discovery_guard.is_stale(stamp) {
                return;
            }
            // Only publish terms to `kind 30078` when the returning user's synced
            // blob didn't already carry them (avoids unsolicited NIP-55/NIP-46
            // signing prompts on every returning login).
            if onboarding::has_accepted_app_terms() {
                onboarding::accept_app_terms_local(None);
            } else {
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "welcome_accept_terms",
                    async move {
                        let _ = onboarding::accept_app_terms_and_sync().await;
                    },
                );
            }
            discovery.set(info.clone());
            #[cfg(feature = "bch")]
            if info.has_bch_address {
                // D7 non-clobbering: preserve discovered remote BCH address by default.
                welcome_publish_bch_address.set(false);
                if !settings_store::SETTINGS.peek().payments.configured {
                    let bch_id = nostrblue_protocol::wallet_keys::rail_ids::BCH_ONCHAIN;
                    let mut list = welcome_selected_rails.write();
                    if !list.iter().any(|r| r == bch_id) {
                        list.push(bch_id.to_string());
                    }
                    enabled_hubs.write().insert("wallet".to_string());
                }
            }
            if info.is_fully_set_up() {
                step.set(WelcomeStep::WelcomeBack);
            } else if cfg!(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "spark"))
                && info.funds_key_status.is_confirmed_absent()
            {
                step.set(WelcomeStep::FundsKey);
            } else if info.funds_key_status == onboarding::DiscoveryStatus::FetchFailed
                && (info.has_profile || info.has_nip65_relays || info.follow_count > 0)
            {
                // Fail closed: do not push a duplicate 24-word generator when
                // encrypted backup verification timed out or failed.
                step.set(WelcomeStep::WelcomeBack);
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
        let stamp = packs_guard.bump();
        spawn(async move {
            let mut combined: Vec<StarterPack> = Vec::new();
            let mut seen_naddrs: HashSet<String> = HashSet::new();
            if !CURATED_STARTER_PACK_NADDRS.is_empty()
                && let Ok(curated) =
                    packs_store::fetch_packs_by_naddrs(CURATED_STARTER_PACK_NADDRS).await
            {
                for p in curated {
                    if seen_naddrs.insert(p.naddr.clone()) {
                        combined.push(p);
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
            if !packs_guard.is_stale(stamp) {
                packs.set(combined);
                packs_loading.set(false);
            }
        });
    });

    // Seed draft Blossom server list once when entering Step 5
    use_effect(move || {
        if *step.read() != WelcomeStep::FeatureHubs || *blossom_draft_seeded.peek() {
            return;
        }
        blossom_draft_seeded.set(true);
        if discovery.peek().has_blossom_servers {
            let existing = blossom_store::get_servers();
            if !existing.is_empty() {
                draft_blossom_servers.set(existing);
            }
        }
    });

    let has_session = {
        let auth = auth_store::AUTH_STATE.read();
        auth.is_authenticated || auth.pubkey.is_some()
    };

    let step_num = match *step.read() {
        WelcomeStep::Auth => 1,
        WelcomeStep::Discovering | WelcomeStep::WelcomeBack => 2,
        WelcomeStep::FundsKey => 3,
        WelcomeStep::FollowPacks => 4,
        WelcomeStep::FeatureHubs => 5,
        WelcomeStep::ControlsTour => 6,
    };

    let upload_avatar_bytes = move |bytes: Vec<u8>, mime_type: String| {
        let mut uploading_sig = avatar_uploading;
        let mut error_sig = avatar_error;
        let mut pic_sig = quick_profile_picture;
        uploading_sig.set(true);
        error_sig.set(None);
        let draft_servers = draft_blossom_servers.peek().clone();
        spawn(async move {
            // Apply staged Blossom server list first so the avatar uploads to the user's chosen server.
            if !draft_servers.is_empty() {
                blossom_store::set_servers(draft_servers);
            }
            match blossom_store::upload_image_with_meta(bytes, mime_type, 85, None).await {
                Ok(meta) => {
                    pic_sig.set(meta.url);
                }
                Err(e) => {
                    error_sig.set(Some(format!("Avatar upload failed: {e}")));
                }
            }
            uploading_sig.set(false);
        });
    };

    rsx! {
        div { class: "min-h-screen bg-background text-foreground pt-[calc(var(--safe-area-top)+1.5rem)] pb-6 px-3 sm:px-4 flex justify-center",
            div { class: "w-full max-w-2xl min-w-0 space-y-6",
                // Header + Step indicator
                div { class: "flex items-center justify-between gap-3",
                    div { class: "flex items-center gap-3 min-w-0",
                        div { class: "w-10 h-10 shrink-0 rounded-xl bg-gradient-to-br from-blue-500 to-indigo-600 flex items-center justify-center text-white font-bold text-xl shadow-sm",
                            "N"
                        }
                        div { class: "min-w-0",
                            h1 { class: "text-xl font-bold tracking-tight truncate", "Welcome to nostr.blue" }
                            p { class: "text-xs text-muted-foreground", "Step {step_num} of 6" }
                        }
                    }
                    if has_session {
                        Link {
                            to: Route::Home { list: String::new() },
                            class: "shrink-0 px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent text-muted-foreground hover:text-foreground transition",
                            "Back to Home"
                        }
                    } else {
                        Link {
                            to: Route::Explore { dvm: None },
                            class: "shrink-0 px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent text-muted-foreground hover:text-foreground transition",
                            "Browse as Guest"
                        }
                    }
                }

                // Step progress bar
                div { class: "grid grid-cols-6 gap-1.5",
                    for idx in 1..=6 {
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
                        AuthSignInCard {
                            on_authenticated: move |done: AuthCompleted| {
                                if done.is_read_only {
                                    navigator.push(Route::Home { list: String::new() });
                                } else {
                                    was_new_signup.set(done.is_new_signup);
                                    step.set(WelcomeStep::Discovering);
                                }
                            },
                        }
                    },

                    // ── STEP 2: Silent Returning-User Hydration ──
                    WelcomeStep::Discovering => rsx! {
                        div { class: "rounded-2xl border border-border bg-card p-8 text-center space-y-3",
                            div { class: "w-12 h-12 rounded-2xl bg-primary/10 text-primary flex items-center justify-center mx-auto",
                                RefreshIcon { class: "w-6 h-6 animate-spin".to_string() }
                            }
                            h2 { class: "text-lg font-bold", "Checking your Nostr relays & encrypted backups..." }
                            p { class: "text-sm text-muted-foreground",
                                if cfg!(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "spark")) {
                                    "We're checking for existing profile, relays, Blossom media servers, contacts, and your encrypted Funding Key backup (approve any signer decryption prompt if shown) so we never overwrite anything."
                                } else {
                                    "We're checking for existing profile, relays, Blossom media servers, and contacts (approve any signer decryption prompt if shown) so we never overwrite anything."
                                }
                            }
                        }
                    },

                    WelcomeStep::WelcomeBack => {
                        let d = discovery.read().clone();
                        let missing_health = d.has_missing_network_health();
                        rsx! {
                            div { class: "rounded-2xl border border-border bg-card p-6 space-y-5",
                                div { class: "flex items-center gap-3",
                                    div { class: "w-11 h-11 rounded-2xl bg-primary/12 text-primary flex items-center justify-center shrink-0",
                                        SparklesIcon { class: "w-6 h-6".to_string() }
                                    }
                                    div {
                                        h2 { class: "text-lg font-bold", "Welcome back!" }
                                        p { class: "text-xs text-muted-foreground",
                                            "We checked your Nostr network health without modifying any remote lists."
                                        }
                                    }
                                }

                                // 4-Tile Network Health Grid: Profile, Relays, Blossom, Follows
                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5 text-xs",
                                    HealthTile {
                                        title: "Profile (kind 0)",
                                        ready: d.has_profile,
                                        status: if d.has_profile {
                                            "Profile found".to_string()
                                        } else if d.profile_status.is_confirmed_absent() {
                                            "Not set yet".to_string()
                                        } else {
                                            "Unverified (kept unchanged)".to_string()
                                        },
                                    }
                                    HealthTile {
                                        title: "Relays (NIP-65 & DM)",
                                        ready: d.has_nip65_relays && d.has_dm_relays,
                                        status: match (d.nip65_relays_status, d.dm_relays_status) {
                                            (onboarding::DiscoveryStatus::Present, onboarding::DiscoveryStatus::Present) => {
                                                "Outbox & DM relays synced".to_string()
                                            }
                                            (onboarding::DiscoveryStatus::Present, onboarding::DiscoveryStatus::ConfirmedAbsent) => {
                                                "DM inbox relays missing".to_string()
                                            }
                                            (onboarding::DiscoveryStatus::ConfirmedAbsent, onboarding::DiscoveryStatus::Present) => {
                                                "Outbox relays missing".to_string()
                                            }
                                            (onboarding::DiscoveryStatus::ConfirmedAbsent, onboarding::DiscoveryStatus::ConfirmedAbsent) => {
                                                "No relay list published".to_string()
                                            }
                                            _ => "Could not verify all relay lists (kept unchanged)".to_string(),
                                        },
                                    }
                                    HealthTile {
                                        title: "Blossom Media (10063)",
                                        ready: d.has_blossom_servers,
                                        status: if d.has_blossom_servers {
                                            "Media server list synced".to_string()
                                        } else if d.blossom_servers_status.is_confirmed_absent() {
                                            "No Blossom list published".to_string()
                                        } else {
                                            "Unverified (kept unchanged)".to_string()
                                        },
                                    }
                                    HealthTile {
                                        title: "Following (kind 3)",
                                        ready: d.follow_count > 0,
                                        status: if d.follow_count > 0 {
                                            format!("{} accounts", d.follow_count)
                                        } else if d.contacts_status.is_confirmed_absent() {
                                            "0 accounts".to_string()
                                        } else {
                                            "Unverified".to_string()
                                        },
                                    }
                                    if cfg!(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "spark")) {
                                        HealthTile {
                                            title: "Funding Key Backup",
                                            ready: *onboarding::FUNDS_KEY_READY.read()
                                                || d.funds_key_status == onboarding::DiscoveryStatus::Present,
                                            status: if *onboarding::FUNDS_KEY_READY.read() {
                                                format!(
                                                    "{}-word key synced",
                                                    onboarding::funds_mnemonic_word_count().unwrap_or(24)
                                                )
                                            } else if d.funds_key_status == onboarding::DiscoveryStatus::Present {
                                                "Existing wallet detected".to_string()
                                            } else if d.funds_key_status.is_confirmed_absent() {
                                                "Not configured yet".to_string()
                                            } else {
                                                "Encrypted backup not yet verified".to_string()
                                            },
                                        }
                                    }
                                    if cfg!(feature = "bch") {
                                        HealthTile {
                                            title: "Bitcoin Cash (BCH)",
                                            ready: d.has_bch_address,
                                            status: if d.has_bch_address {
                                                "Tip address synced".to_string()
                                            } else {
                                                "Not configured".to_string()
                                            },
                                        }
                                    }
                                }

                                if cfg!(feature = "bch") && d.has_legacy_bch_wallet_event {
                                    div { class: "p-3.5 rounded-xl border border-emerald-500/30 bg-emerald-500/10 flex items-start gap-2 text-xs text-emerald-700 dark:text-emerald-300",
                                        SparklesIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                        span {
                                            "An encrypted legacy BCH tip-wallet backup was spotted on your Nostr relays. You can inspect or sweep it anytime inside Wallet → Bitcoin Cash."
                                        }
                                    }
                                }

                                if cfg!(any(feature = "cashu", feature = "mostro", feature = "scruple", feature = "bch", feature = "spark"))
                                    && !*onboarding::FUNDS_KEY_READY.read()
                                    && d.funds_key_status == onboarding::DiscoveryStatus::FetchFailed
                                {
                                    div { class: "p-3.5 rounded-xl border border-amber-500/30 bg-amber-500/10 flex flex-wrap items-center justify-between gap-3",
                                        div { class: "flex items-start gap-2 text-xs text-amber-700 dark:text-amber-300",
                                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                            span {
                                                "Your encrypted Nostr backup couldn't be verified yet. Retry syncing before creating a new Funding Key so you don't end up with a duplicate."
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: *funds_backup_retrying.read(),
                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-amber-600 text-white text-xs font-semibold hover:bg-amber-700 disabled:opacity-50 transition cursor-pointer shrink-0",
                                            onclick: move |_| {
                                                funds_backup_retrying.set(true);
                                                spawn(async move {
                                                    crate::stores::user_prefs::migration::load_preferences().await;
                                                    let refreshed = onboarding::discover_returning_user_state().await;
                                                    discovery.set(refreshed);
                                                    funds_backup_retrying.set(false);
                                                });
                                            },
                                            RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                            if *funds_backup_retrying.read() { "Checking..." } else { "Retry Backup Sync" }
                                        }
                                    }
                                }

                                if missing_health {
                                    div { class: "p-3.5 rounded-xl border border-amber-500/30 bg-amber-500/10 flex flex-wrap items-center justify-between gap-3",
                                        div { class: "flex items-start gap-2 text-xs text-amber-700 dark:text-amber-300",
                                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                            span { "Some recommended Nostr lists (like Blossom media servers or DM relays) are missing." }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 rounded-lg bg-amber-500 text-white text-xs font-semibold hover:bg-amber-600 transition cursor-pointer shrink-0",
                                            onclick: move |_| {
                                                if d.follow_count == 0 {
                                                    step.set(WelcomeStep::FollowPacks);
                                                } else {
                                                    step.set(WelcomeStep::FeatureHubs);
                                                }
                                            },
                                            "Fix Missing Setup"
                                        }
                                    }
                                }

                                div { class: "flex flex-wrap justify-between items-center gap-2 pt-2",
                                    div { class: "flex items-center gap-2",
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-2 text-xs rounded-lg border border-border hover:bg-accent cursor-pointer",
                                            onclick: move |_| step.set(WelcomeStep::FollowPacks),
                                            "Explore Follow Packs"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-2 text-xs rounded-lg border border-border hover:bg-accent cursor-pointer",
                                            onclick: move |_| step.set(WelcomeStep::FeatureHubs),
                                            "Blossom & Hubs"
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-5 py-2.5 text-sm font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 cursor-pointer",
                                        onclick: move |_| {
                                            navigator.push(Route::Home { list: String::new() });
                                        },
                                        "Enter App →"
                                    }
                                }
                            }
                        }
                    }

                    // ── STEP 3: Asset-First Currencies, Providers & 24-Word Funding Key ──
                    WelcomeStep::FundsKey => {
                        use nostrblue_protocol::wallet_keys::{
                            any_rail_requires_funding_key, asset_for_rail, rail_ids,
                            PaymentAssetKind,
                        };
                        let words: Vec<String> = generated_funds_phrase
                            .read()
                            .split_whitespace()
                            .map(str::to_string)
                            .collect();
                        let payments_on = *welcome_payments_enabled.read();
                        let selected_rails_snap = welcome_selected_rails.read().clone();
                        // Strictly tied to selected rails (never forces a dead BIP-39 phrase on playstore/non-cashu builds)
                        let needs_funding_key =
                            payments_on && any_rail_requires_funding_key(&selected_rails_snap);
                        let funds_key_already_ready = *onboarding::FUNDS_KEY_READY.read();
                        let existing_word_count = if funds_key_already_ready {
                            onboarding::funds_mnemonic_word_count().unwrap_or(24)
                        } else {
                            24
                        };
                        let prefs_state = crate::stores::user_prefs::USER_PREFS_STATE.read().clone();
                        let returning_prefs_unverified = !*was_new_signup.read()
                            && !funds_key_already_ready
                            && !matches!(
                                prefs_state,
                                crate::stores::ui::sidebar_store::Nip78LoadState::Loaded
                                    | crate::stores::ui::sidebar_store::Nip78LoadState::LoadedDefaults
                            );
                        let nwc_connected = crate::stores::nwc_store::is_connected();

                        let selected_btc_rails: Vec<String> = selected_rails_snap
                            .iter()
                            .filter(|r| asset_for_rail(r) == Some(PaymentAssetKind::BtcSats))
                            .cloned()
                            .collect();
                        let btc_on = !selected_btc_rails.is_empty();
                        #[cfg(feature = "scruple")]
                        let selected_scruple_rails: Vec<String> = selected_rails_snap
                            .iter()
                            .filter(|r| asset_for_rail(r) == Some(PaymentAssetKind::ScrupleGrains))
                            .cloned()
                            .collect();
                        #[cfg(feature = "scruple")]
                        let scruple_on = !selected_scruple_rails.is_empty();
                        #[cfg(feature = "bch")]
                        let selected_bch_rails: Vec<String> = selected_rails_snap
                            .iter()
                            .filter(|r| asset_for_rail(r) == Some(PaymentAssetKind::BchSats))
                            .cloned()
                            .collect();
                        #[cfg(feature = "bch")]
                        let bch_on = !selected_bch_rails.is_empty();

                        let funding_key_targets = {
                            let mut parts: Vec<&'static str> = Vec::new();
                            if selected_rails_snap.iter().any(|r| r == rail_ids::SPARK) {
                                parts.push("Bitcoin (Spark Lightning)");
                            }
                            if selected_rails_snap.iter().any(|r| {
                                r == rail_ids::CASHU_DIRECT || r == rail_ids::CASHU_LIGHTNING
                            }) {
                                parts.push("Bitcoin (Cashu)");
                            }
                            if selected_rails_snap.iter().any(|r| {
                                r == rail_ids::SCRUPLE_ECASH || r == rail_ids::SCRUPLE_ONCHAIN
                            }) {
                                parts.push("Scruple");
                            }
                            if selected_rails_snap.iter().any(|r| r == rail_ids::BCH_ONCHAIN) {
                                parts.push("Bitcoin Cash");
                            }
                            match parts.len() {
                                0 => "Built-in self-custodial wallets".to_string(),
                                1 => format!("Recovers: {}", parts[0]),
                                2 => format!("Recovers: {} & {}", parts[0], parts[1]),
                                _ => {
                                    let last = parts.pop().unwrap_or_default();
                                    format!("Recovers: {}, & {}", parts.join(", "), last)
                                }
                            }
                        };

                        let toggle_welcome_rail = move |rail: &'static str| {
                            let mut hydrated = welcome_payments_hydrated;
                            hydrated.set(true);
                            let mut sig = welcome_selected_rails;
                            let mut list = sig.write();
                            if list.iter().any(|r| r == rail) {
                                list.retain(|r| r != rail);
                            } else {
                                list.push(rail.to_string());
                            }
                        };
                        let toggle_welcome_asset = move |asset: PaymentAssetKind, turn_on: bool| {
                            let mut hydrated = welcome_payments_hydrated;
                            hydrated.set(true);
                            let mut mem = welcome_asset_memory;
                            let mut sig = welcome_selected_rails;
                            let mut list = sig.write();
                            if !turn_on {
                                let current: Vec<String> = list
                                    .iter()
                                    .filter(|r| asset_for_rail(r) == Some(asset))
                                    .cloned()
                                    .collect();
                                if !current.is_empty() {
                                    mem.write().insert(asset, current);
                                }
                                list.retain(|r| asset_for_rail(r) != Some(asset));
                            } else {
                                let saved = mem.peek().get(&asset).cloned().unwrap_or_default();
                                let restore = if saved.is_empty() {
                                    PaymentPreferences::default_build_rails_for_asset(asset)
                                } else {
                                    saved
                                };
                                for id in restore {
                                    if !list.contains(&id) {
                                        list.push(id);
                                    }
                                }
                            }
                        };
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
                                div { class: "flex items-start justify-between gap-3",
                                    div { class: "space-y-1",
                                        h2 { class: "text-lg font-bold",
                                            "Currencies & Payment Providers"
                                        }
                                        p { class: "text-xs text-muted-foreground",
                                            if cfg!(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark")) {
                                                "Choose which currencies to use and how you want to send and receive payments. Enable any combination of providers or turn payments off."
                                            } else {
                                                "Choose how you want to send Bitcoin Lightning zaps (connect NWC, use QR/copy invoices, or turn payments off)."
                                            }
                                        }
                                    }
                                    label { class: "inline-flex items-center gap-2 text-xs font-semibold shrink-0 cursor-pointer pt-0.5",
                                        input {
                                            r#type: "checkbox",
                                            class: "rounded border-border",
                                            checked: payments_on,
                                            onchange: move |evt| {
                                                welcome_payments_hydrated.set(true);
                                                welcome_payments_enabled.set(evt.checked());
                                                funds_error.set(None);
                                            },
                                        }
                                        span { if payments_on { "Payments On" } else { "Payments Off" } }
                                    }
                                }

                                // Asset-First Currencies -> Nested Providers
                                if payments_on {
                                    div { class: "space-y-3",
                                        // ── Bitcoin Asset Container ──
                                        div {
                                            class: if btc_on {
                                                "rounded-xl border border-orange-500/35 bg-muted/15 p-4 space-y-3"
                                            } else {
                                                "rounded-xl border border-border bg-background/60 p-4 space-y-2.5"
                                            },
                                            div { class: "flex items-start justify-between gap-3",
                                                div { class: "flex items-start gap-2.5 min-w-0",
                                                    div { class: "w-9 h-9 rounded-xl bg-orange-500/12 border border-orange-500/25 flex items-center justify-center shrink-0",
                                                        BitcoinIcon { class: "w-4.5 h-4.5 text-orange-500" }
                                                    }
                                                    div { class: "min-w-0",
                                                        div { class: "flex flex-wrap items-center gap-2",
                                                            span { class: "text-sm font-bold text-foreground", "Bitcoin" }
                                                            span { class: "text-[10px] font-semibold px-2 py-0.5 rounded-full bg-orange-500/12 text-orange-700 dark:text-orange-300",
                                                                "BTC · sats"
                                                            }
                                                            span { class: "text-[10px] font-medium text-muted-foreground",
                                                                if btc_on {
                                                                    "{selected_btc_rails.len()} active"
                                                                } else {
                                                                    "Off"
                                                                }
                                                            }
                                                        }
                                                        p { class: "text-[11px] text-muted-foreground mt-0.5",
                                                            "Send zaps, pay Lightning invoices, and shop on Marketplace. Choose how you want to interact with Bitcoin:"
                                                        }
                                                    }
                                                }
                                                label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                                                    input {
                                                        r#type: "checkbox",
                                                        class: "sr-only peer",
                                                        checked: btc_on,
                                                        onchange: move |evt| {
                                                            toggle_welcome_asset(PaymentAssetKind::BtcSats, evt.checked());
                                                        },
                                                    }
                                                    div { class: "w-9 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary" }
                                                }
                                            }

                                            if btc_on {
                                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2 pt-1",
                                                    {
                                                        #[cfg(feature = "spark")]
                                                        {
                                                            let spark_on = selected_rails_snap.iter().any(|r| r == rail_ids::SPARK);
                                                            rsx! {
                                                                button {
                                                                    r#type: "button",
                                                                    class: if spark_on {
                                                                        "text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                                                    } else {
                                                                        "text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                                                    },
                                                                    onclick: move |_| toggle_welcome_rail(rail_ids::SPARK),
                                                                    div { class: "flex items-center justify-between gap-2",
                                                                        span { class: "text-xs font-semibold text-foreground", "Spark Lightning" }
                                                                        span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-orange-500/12 text-orange-700 dark:text-orange-300",
                                                                            if spark_on { "24-word key" } else { "Off" }
                                                                        }
                                                                    }
                                                                    p { class: "text-[11px] text-muted-foreground", "Self-custodial Lightning, hosted address & BTC L1 (import your own key anytime in Wallet → Bitcoin → Spark)" }
                                                                }
                                                            }
                                                        }
                                                        #[cfg(not(feature = "spark"))]
                                                        {
                                                            rsx! {}
                                                        }
                                                    }
                                                    {
                                                        #[cfg(feature = "cashu")]
                                                        {
                                                            let cashu_on = selected_rails_snap.iter().any(|r| {
                                                                r == rail_ids::CASHU_DIRECT || r == rail_ids::CASHU_LIGHTNING
                                                            });
                                                            rsx! {
                                                                button {
                                                                    r#type: "button",
                                                                    class: if cashu_on {
                                                                        "text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                                                    } else {
                                                                        "text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                                                    },
                                                                    onclick: move |_| {
                                                                        welcome_payments_hydrated.set(true);
                                                                        let mut list = welcome_selected_rails.write();
                                                                        if cashu_on {
                                                                            list.retain(|r| {
                                                                                r != rail_ids::CASHU_DIRECT
                                                                                    && r != rail_ids::CASHU_LIGHTNING
                                                                            });
                                                                        } else {
                                                                            if !list.iter().any(|r| r == rail_ids::CASHU_DIRECT) {
                                                                                list.push(rail_ids::CASHU_DIRECT.to_string());
                                                                            }
                                                                            if !list.iter().any(|r| r == rail_ids::CASHU_LIGHTNING) {
                                                                                list.push(rail_ids::CASHU_LIGHTNING.to_string());
                                                                            }
                                                                        }
                                                                    },
                                                                    div { class: "flex items-center justify-between gap-2",
                                                                        span { class: "text-xs font-semibold text-foreground", "Cashu eCash" }
                                                                        span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                                            if cashu_on { "24-word key" } else { "Off" }
                                                                        }
                                                                    }
                                                                    p { class: "text-[11px] text-muted-foreground", "Direct ecash, nutzaps & Lightning melt" }
                                                                }
                                                            }
                                                        }
                                                        #[cfg(not(feature = "cashu"))]
                                                        {
                                                            rsx! {}
                                                        }
                                                    }
                                                    {
                                                        let nwc_on = selected_rails_snap.iter().any(|r| r == rail_ids::NWC);
                                                        rsx! {
                                                            div {
                                                                class: if nwc_on {
                                                                    "p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition"
                                                                } else {
                                                                    "p-3 rounded-xl border border-border bg-background space-y-1 transition"
                                                                },
                                                                div { class: "flex items-center justify-between gap-2",
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "text-left text-xs font-semibold text-foreground flex-1 cursor-pointer",
                                                                        onclick: move |_| toggle_welcome_rail(rail_ids::NWC),
                                                                        "Nostr Wallet Connect (NIP-47)"
                                                                    }
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "text-[10px] font-semibold px-2 py-0.5 rounded bg-muted hover:bg-accent text-foreground cursor-pointer",
                                                                        onclick: move |_| show_welcome_nwc_modal.set(true),
                                                                        if nwc_connected { "Connected" } else { "Connect" }
                                                                    }
                                                                }
                                                                p { class: "text-[11px] text-muted-foreground", "Connect Alby, Coinos, Primal, Zeus, or your node" }
                                                            }
                                                        }
                                                    }
                                                    {
                                                        #[cfg(feature = "web")]
                                                        {
                                                            let webln_on = selected_rails_snap.iter().any(|r| r == rail_ids::WEBLN);
                                                            rsx! {
                                                                button {
                                                                    r#type: "button",
                                                                    class: if webln_on {
                                                                        "text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                                                    } else {
                                                                        "text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                                                    },
                                                                    onclick: move |_| toggle_welcome_rail(rail_ids::WEBLN),
                                                                    div { class: "flex items-center justify-between gap-2",
                                                                        span { class: "text-xs font-semibold text-foreground", "WebLN Extension" }
                                                                        span { class: "text-[10px] font-medium text-primary",
                                                                            if webln_on { "Enabled" } else { "Off" }
                                                                        }
                                                                    }
                                                                    p { class: "text-[11px] text-muted-foreground", "Pay via browser wallet extension" }
                                                                }
                                                            }
                                                        }
                                                        #[cfg(not(feature = "web"))]
                                                        {
                                                            rsx! {}
                                                        }
                                                    }
                                                    {
                                                        let qr_on = selected_rails_snap.iter().any(|r| r == rail_ids::EXTERNAL_QR);
                                                        rsx! {
                                                            button {
                                                                r#type: "button",
                                                                class: if qr_on {
                                                                    "text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                                                } else {
                                                                    "text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                                                },
                                                                onclick: move |_| toggle_welcome_rail(rail_ids::EXTERNAL_QR),
                                                                div { class: "flex items-center justify-between gap-2",
                                                                    span { class: "text-xs font-semibold text-foreground", "External Wallet (QR / Copy)" }
                                                                    span { class: "text-[10px] font-medium text-primary",
                                                                        if qr_on { "Enabled" } else { "Off" }
                                                                    }
                                                                }
                                                                p { class: "text-[11px] text-muted-foreground",
                                                                    if cfg!(feature = "external_payment_uris") {
                                                                        "Scan QR, copy BOLT11 invoice, or open wallet app"
                                                                    } else {
                                                                        "Scan QR code or copy BOLT11 invoice manually"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // ── Scruple Asset Container (Opt-in; omitted on Play Store) ──
                                        {
                                            #[cfg(feature = "scruple")]
                                            {
                                                let ecash_on = selected_rails_snap.iter().any(|r| r == rail_ids::SCRUPLE_ECASH);
                                                let onchain_on = selected_rails_snap.iter().any(|r| r == rail_ids::SCRUPLE_ONCHAIN);
                                                rsx! {
                                                    div {
                                                        class: if scruple_on {
                                                            "rounded-xl border border-teal-500/35 bg-muted/15 p-4 space-y-3"
                                                        } else {
                                                            "rounded-xl border border-border bg-background/60 p-4 space-y-2.5"
                                                        },
                                                        div { class: "flex items-start justify-between gap-3",
                                                            div { class: "flex items-start gap-2.5 min-w-0",
                                                                div { class: "w-9 h-9 rounded-xl bg-teal-500/12 border border-teal-500/25 flex items-center justify-center shrink-0",
                                                                    ScrupleIcon { class: "w-4.5 h-4.5 text-teal-600 dark:text-teal-400" }
                                                                }
                                                                div { class: "min-w-0",
                                                                    div { class: "flex flex-wrap items-center gap-2",
                                                                        span { class: "text-sm font-bold text-foreground", "Scruple" }
                                                                        span { class: "text-[10px] font-semibold px-2 py-0.5 rounded-full bg-teal-500/12 text-teal-700 dark:text-teal-300",
                                                                            "XSL · ℈"
                                                                        }
                                                                        span { class: "text-[10px] font-medium text-muted-foreground",
                                                                            if scruple_on {
                                                                                "{selected_scruple_rails.len()} active"
                                                                            } else {
                                                                                "Opt-in"
                                                                            }
                                                                        }
                                                                    }
                                                                    p { class: "text-[11px] text-muted-foreground mt-0.5",
                                                                        "Opt-in post-quantum currency. Enable to configure Scruple eCash & L1 on-chain:"
                                                                    }
                                                                }
                                                            }
                                                            label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                                                                input {
                                                                    r#type: "checkbox",
                                                                    class: "sr-only peer",
                                                                    checked: scruple_on,
                                                                    onchange: move |evt| {
                                                                        toggle_welcome_asset(PaymentAssetKind::ScrupleGrains, evt.checked());
                                                                    },
                                                                }
                                                                div { class: "w-9 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary" }
                                                            }
                                                        }

                                                        if scruple_on {
                                                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2 pt-1",
                                                                button {
                                                                    r#type: "button",
                                                                    class: if ecash_on {
                                                                        "text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                                                    } else {
                                                                        "text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                                                    },
                                                                    onclick: move |_| toggle_welcome_rail(rail_ids::SCRUPLE_ECASH),
                                                                    div { class: "flex items-center justify-between gap-2",
                                                                        span { class: "text-xs font-semibold text-foreground", "Scruple eCash (SIP-0002)" }
                                                                        span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-teal-500/12 text-teal-700 dark:text-teal-300",
                                                                            if ecash_on { "24-word key" } else { "Off" }
                                                                        }
                                                                    }
                                                                    p { class: "text-[11px] text-muted-foreground", "Instant private tips & Marketplace checkout" }
                                                                }
                                                                button {
                                                                    r#type: "button",
                                                                    class: if onchain_on {
                                                                        "text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                                                    } else {
                                                                        "text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                                                    },
                                                                    onclick: move |_| toggle_welcome_rail(rail_ids::SCRUPLE_ONCHAIN),
                                                                    div { class: "flex items-center justify-between gap-2",
                                                                        span { class: "text-xs font-semibold text-foreground", "Scruple On-Chain (L1)" }
                                                                        span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-teal-500/12 text-teal-700 dark:text-teal-300",
                                                                            if onchain_on { "24-word key" } else { "Off" }
                                                                        }
                                                                    }
                                                                    p { class: "text-[11px] text-muted-foreground", "Self-custodial post-quantum L1 wallet" }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            #[cfg(not(feature = "scruple"))]
                                            {
                                                rsx! {}
                                            }
                                        }

                                        // ── Bitcoin Cash Asset Container (Opt-in; omitted on Play Store) ──
                                        {
                                            #[cfg(feature = "bch")]
                                            {
                                                let bch_onchain_on = selected_rails_snap.iter().any(|r| r == rail_ids::BCH_ONCHAIN);
                                                let disc_bch = discovery.read().discovered_bch_address.clone();
                                                let publish_bch_checked = *welcome_publish_bch_address.read();
                                                rsx! {
                                                    div {
                                                        class: if bch_on {
                                                            "rounded-xl border border-emerald-500/35 bg-muted/15 p-4 space-y-3"
                                                        } else {
                                                            "rounded-xl border border-border bg-background/60 p-4 space-y-2.5"
                                                        },
                                                        div { class: "flex items-start justify-between gap-3",
                                                            div { class: "flex items-start gap-2.5 min-w-0",
                                                                div { class: "w-9 h-9 rounded-xl bg-emerald-500/12 border border-emerald-500/25 flex items-center justify-center shrink-0",
                                                                    BchIcon { class: "w-4.5 h-4.5 text-emerald-600 dark:text-emerald-400" }
                                                                }
                                                                div { class: "min-w-0",
                                                                    div { class: "flex flex-wrap items-center gap-2",
                                                                        span { class: "text-sm font-bold text-foreground", "Bitcoin Cash" }
                                                                        span { class: "text-[10px] font-semibold px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                                            "BCH · sats"
                                                                        }
                                                                        span { class: "text-[10px] font-medium text-muted-foreground",
                                                                            if bch_on {
                                                                                "{selected_bch_rails.len()} active"
                                                                            } else {
                                                                                "Opt-in"
                                                                            }
                                                                        }
                                                                    }
                                                                    p { class: "text-[11px] text-muted-foreground mt-0.5",
                                                                        "Opt-in peer-to-peer L1 electronic cash. Enable for self-custodial Bitcoin Cash in /wallet & sub-cent Nostr tips:"
                                                                    }
                                                                }
                                                            }
                                                            label { class: "relative inline-flex items-center cursor-pointer shrink-0 mt-0.5",
                                                                input {
                                                                    r#type: "checkbox",
                                                                    class: "sr-only peer",
                                                                    checked: bch_on,
                                                                    onchange: move |evt| {
                                                                        toggle_welcome_asset(PaymentAssetKind::BchSats, evt.checked());
                                                                    },
                                                                }
                                                                div { class: "w-9 h-5 bg-muted rounded-full peer peer-checked:after:translate-x-full after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-background after:border after:border-border after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:bg-primary" }
                                                            }
                                                        }

                                                        if bch_on {
                                                            div { class: "space-y-2.5 pt-1",
                                                                button {
                                                                    r#type: "button",
                                                                    class: if bch_onchain_on {
                                                                        "w-full text-left p-3 rounded-xl border-2 border-primary bg-primary/5 space-y-1 transition cursor-pointer"
                                                                    } else {
                                                                        "w-full text-left p-3 rounded-xl border border-border bg-background hover:bg-accent/40 space-y-1 transition cursor-pointer"
                                                                    },
                                                                    onclick: move |_| toggle_welcome_rail(rail_ids::BCH_ONCHAIN),
                                                                    div { class: "flex items-center justify-between gap-2",
                                                                        span { class: "text-xs font-semibold text-foreground", "Bitcoin Cash Wallet (L1)" }
                                                                        span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                                            if bch_onchain_on { "12 / 24-word key" } else { "Off" }
                                                                        }
                                                                    }
                                                                    p { class: "text-[11px] text-muted-foreground", "Self-custodial BIP-44 L1 wallet & sub-cent Nostr tips" }
                                                                }
                                                                if let Some(ref existing_addr) = disc_bch {
                                                                    div { class: "p-2.5 rounded-lg border border-emerald-500/25 bg-emerald-500/5 space-y-1.5 text-[11px]",
                                                                        p { class: "text-emerald-700 dark:text-emerald-300 font-medium truncate",
                                                                            "Keeping existing BCH address: {existing_addr}"
                                                                        }
                                                                        label { class: "flex items-center gap-2 text-muted-foreground cursor-pointer",
                                                                            input {
                                                                                r#type: "checkbox",
                                                                                class: "rounded border-border",
                                                                                checked: publish_bch_checked,
                                                                                onchange: move |evt| welcome_publish_bch_address.set(evt.checked()),
                                                                            }
                                                                            span { "Replace with my new BCH wallet address on Step 5" }
                                                                        }
                                                                    }
                                                                } else {
                                                                    label { class: "flex items-start gap-2 px-2.5 py-2 rounded-lg border border-border/70 bg-background/70 text-[11px] text-foreground cursor-pointer",
                                                                        input {
                                                                            r#type: "checkbox",
                                                                            class: "mt-0.5 rounded border-border shrink-0",
                                                                            checked: publish_bch_checked,
                                                                            onchange: move |evt| welcome_publish_bch_address.set(evt.checked()),
                                                                        }
                                                                        span {
                                                                            "Publish my BCH receiving address so others can tip me right away (NIP-A3 + legacy kind:30078 & kind:0)"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            #[cfg(not(feature = "bch"))]
                                            {
                                                rsx! {}
                                            }
                                        }

                                        // ── Cross-Asset Multi-Asset PayTo Row ──
                                        {
                                            let payto_on = selected_rails_snap.iter().any(|r| r == rail_ids::NIP_A3_PAYTO);
                                            rsx! {
                                                label { class: "flex items-center justify-between gap-3 px-3.5 py-2.5 rounded-xl border border-border/80 bg-background/60 cursor-pointer",
                                                    div { class: "flex items-center gap-2.5 min-w-0",
                                                        GlobeIcon { class: "w-4 h-4 text-sky-500 shrink-0" }
                                                        div { class: "min-w-0",
                                                            span { class: "text-xs font-semibold text-foreground block",
                                                                "Multi-Asset Payment Targets (NIP-A3 PayTo)"
                                                            }
                                                            span { class: "text-[11px] text-muted-foreground block",
                                                                if cfg!(any(feature = "bch", feature = "scruple")) {
                                                                    "Display merchants' published Lightning, Bitcoin, Bitcoin Cash, Scruple & BIP-353 payto targets."
                                                                } else {
                                                                    "Display merchants' published Lightning, Bitcoin & BIP-353 payment targets."
                                                                }
                                                            }
                                                        }
                                                    }
                                                    input {
                                                        r#type: "checkbox",
                                                        class: "rounded border-border shrink-0",
                                                        checked: payto_on,
                                                        onchange: move |_| toggle_welcome_rail(rail_ids::NIP_A3_PAYTO),
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                if needs_funding_key {
                                    div { class: "rounded-xl border border-border bg-muted/20 p-4 space-y-3",
                                        div { class: "flex flex-wrap items-center justify-between gap-2",
                                            div { class: "flex items-center gap-2",
                                                KeyIcon { class: "w-4 h-4 text-primary shrink-0" }
                                                h3 { class: "text-sm font-bold text-foreground",
                                                    "24-Word Funds Recovery Phrase"
                                                }
                                            }
                                            span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-primary/10 text-primary",
                                                "{funding_key_targets}"
                                            }
                                        }
                                        if funds_key_already_ready {
                                            {
                                                let saved_words: Vec<String> = revealed_saved_phrase
                                                    .read()
                                                    .split_whitespace()
                                                    .map(str::to_string)
                                                    .collect();
                                                let is_saved_revealed = !saved_words.is_empty();
                                                rsx! {
                                                    div { class: "space-y-3",
                                                        div { class: "p-3.5 rounded-xl bg-emerald-500/10 border border-emerald-500/30 flex items-start justify-between gap-2.5 text-xs text-emerald-700 dark:text-emerald-300",
                                                            div { class: "flex items-start gap-2.5",
                                                                CheckCircleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                                                div { class: "space-y-0.5",
                                                                    p { class: "font-semibold",
                                                                        "Existing {existing_word_count}-word Funding Key saved for your account"
                                                                    }
                                                                    p { class: "text-emerald-700/85 dark:text-emerald-300/85",
                                                                        "Your recovery phrase is safely stored — no new phrase needs to be generated."
                                                                    }
                                                                }
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "shrink-0 px-2.5 py-1 rounded-lg border border-emerald-500/35 bg-background/80 hover:bg-background text-foreground font-medium cursor-pointer",
                                                                onclick: move |_| {
                                                                    let has_revealed = !revealed_saved_phrase.peek().is_empty();
                                                                    if has_revealed {
                                                                        revealed_saved_phrase.set(
                                                                            crate::utils::zeroize_string::ZeroizeString::default(),
                                                                        );
                                                                    } else if let Some(stored) = onboarding::load_funds_mnemonic() {
                                                                        revealed_saved_phrase.set(stored);
                                                                    } else {
                                                                        funds_error.set(Some(
                                                                            "Unable to read saved Funding Key from secure storage."
                                                                                .to_string(),
                                                                        ));
                                                                    }
                                                                },
                                                                if is_saved_revealed { "Hide Phrase" } else { "Reveal Phrase" }
                                                            }
                                                        }
                                                        if is_saved_revealed {
                                                            div { class: "space-y-2.5",
                                                                div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 gap-2 p-3 rounded-xl bg-accent/35 border border-border font-mono text-xs",
                                                                    for (idx, word) in saved_words.iter().enumerate() {
                                                                        div {
                                                                            key: "saved-{idx}",
                                                                            class: "flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg bg-background border border-border/60",
                                                                            span { class: "text-muted-foreground select-none w-5 text-right", "{idx + 1}." }
                                                                            span { class: "font-semibold", "{word}" }
                                                                        }
                                                                    }
                                                                }
                                                                div { class: "flex items-center gap-2",
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent cursor-pointer",
                                                                        onclick: move |_| {
                                                                            let p = revealed_saved_phrase.peek().clone();
                                                                            if !p.is_empty() {
                                                                                spawn(async move {
                                                                                    if crate::platform::clipboard::copy_to_clipboard(&p).await.is_ok() {
                                                                                        funds_copied.set(true);
                                                                                        crate::platform::timer::sleep_ms(2000).await;
                                                                                        funds_copied.set(false);
                                                                                    }
                                                                                });
                                                                            }
                                                                        },
                                                                        if *funds_copied.read() { "Copied!" } else { "Copy {existing_word_count} Words" }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        } else {
                                            if returning_prefs_unverified {
                                                div { class: "p-3.5 rounded-xl bg-amber-500/10 border border-amber-500/30 space-y-2 text-xs",
                                                    div { class: "flex items-start gap-2 text-amber-700 dark:text-amber-300",
                                                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                                        span {
                                                            "Your encrypted Nostr backup hasn't been verified yet. Check for an existing backup or import your 12/24 words before generating a new phrase."
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        disabled: *funds_backup_retrying.read(),
                                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-amber-600 hover:bg-amber-700 text-white font-semibold disabled:opacity-50 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            funds_backup_retrying.set(true);
                                                            funds_error.set(None);
                                                            spawn(async move {
                                                                crate::stores::user_prefs::migration::load_preferences().await;
                                                                onboarding::init_for_active_account();
                                                                funds_backup_retrying.set(false);
                                                            });
                                                        },
                                                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                                        if *funds_backup_retrying.read() { "Checking..." } else { "Check Encrypted Backup" }
                                                    }
                                                }
                                            }
                                            div { class: "flex gap-2 p-1 rounded-lg bg-muted",
                                                button {
                                                    r#type: "button",
                                                    class: if *funds_mode.read() == "generate" {
                                                        "flex-1 py-2 text-xs font-semibold rounded-md bg-background text-foreground shadow-sm cursor-pointer"
                                                    } else {
                                                        "flex-1 py-2 text-xs font-medium rounded-md text-muted-foreground cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        funds_mode.set("generate");
                                                        funds_error.set(None);
                                                        let phrase_empty =
                                                            generated_funds_phrase.peek().trim().is_empty();
                                                        if phrase_empty
                                                            && !matches!(onboarding::try_load_funds_mnemonic(), Ok(Some(_)))
                                                            && let Ok(fresh) = onboarding::generate_funds_mnemonic()
                                                        {
                                                            generated_funds_phrase.set(fresh);
                                                            funds_backup_checked.set(false);
                                                        }
                                                    },
                                                    "Generate New 24 Words"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: if *funds_mode.read() == "import" {
                                                        "flex-1 py-2 text-xs font-semibold rounded-md bg-background text-foreground shadow-sm cursor-pointer"
                                                    } else {
                                                        "flex-1 py-2 text-xs font-medium rounded-md text-muted-foreground cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        funds_mode.set("import");
                                                        funds_error.set(None);
                                                    },
                                                    "Import 12 / 24 Words"
                                                }
                                            }

                                            if *funds_mode.read() == "generate" {
                                                if returning_prefs_unverified && !*funds_unverified_override.read() {
                                                    label { class: "flex items-start gap-2 p-3 rounded-xl bg-muted/40 border border-border text-xs text-foreground cursor-pointer",
                                                        input {
                                                            r#type: "checkbox",
                                                            class: "mt-0.5 rounded border-border",
                                                            checked: *funds_unverified_override.read(),
                                                            onchange: move |evt| funds_unverified_override.set(evt.checked()),
                                                        }
                                                        span {
                                                            "I'm sure I don't have an existing Funding Key on another device and want to generate a brand-new 24-word phrase."
                                                        }
                                                    }
                                                } else {
                                                    div { class: "space-y-3",
                                                        div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 gap-2 p-3 rounded-xl bg-accent/35 border border-border font-mono text-xs",
                                                            for (idx, word) in words.iter().enumerate() {
                                                                div {
                                                                    key: "{idx}",
                                                                    class: "flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg bg-background border border-border/60",
                                                                    span { class: "text-muted-foreground select-none w-5 text-right", "{idx + 1}." }
                                                                    span { class: "font-semibold", "{word}" }
                                                                }
                                                            }
                                                        }
                                                        div { class: "flex items-center gap-2",
                                                            button {
                                                                r#type: "button",
                                                                class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent cursor-pointer",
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
                                                                if *funds_copied.read() { "Copied!" } else { "Copy 24 Words" }
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border hover:bg-accent cursor-pointer",
                                                                onclick: move |_| {
                                                                    if let Ok(fresh) = onboarding::generate_funds_mnemonic() {
                                                                        generated_funds_phrase.set(fresh);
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
                                                            span { "I have safely backed up my 24-word Funds Recovery Phrase." }
                                                        }
                                                    }
                                                }
                                            } else {
                                                textarea {
                                                    class: "w-full h-24 p-3 text-xs font-mono rounded-lg border border-border bg-background resize-none",
                                                    placeholder: "Enter your existing 12 or 24 BIP-39 words separated by spaces...",
                                                    value: "{import_funds_input}",
                                                    oninput: move |evt| import_funds_input.set(crate::utils::zeroize_string::ZeroizeString(evt.value())),
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    div { class: "p-3 rounded-xl bg-muted/40 border border-border/70 text-xs text-muted-foreground",
                                        if cfg!(any(
                                            feature = "cashu",
                                            feature = "scruple",
                                            feature = "bch",
                                            feature = "spark"
                                        )) {
                                            if payments_on {
                                                "External / BYO providers don't require a built-in recovery phrase. You can adjust currencies and providers anytime in Settings → Payments & Wallets."
                                            } else {
                                                "Payments are off. You can browse freely and enable Bitcoin or Scruple providers anytime in Settings → Payments & Wallets."
                                            }
                                        } else if payments_on {
                                            "External NWC connections and QR codes don't store funds in the app. You can adjust payment preferences anytime in Settings → Payments."
                                        } else {
                                            "Payments are off. You can browse freely and configure NWC or QR payment options anytime in Settings → Payments."
                                        }
                                    }
                                }

                                if let Some(err) = funds_error.read().as_ref() {
                                    div { class: "p-3 rounded-lg bg-destructive/10 border border-destructive/30 text-destructive text-xs",
                                        "{err}"
                                    }
                                }

                                div { class: "flex items-center justify-between pt-2",
                                    div { class: "flex items-center gap-2",
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1 px-3 py-2 text-xs rounded-lg border border-border text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                                            onclick: move |_| step.set(WelcomeStep::Auth),
                                            ArrowLeftIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Back"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-2 text-xs text-muted-foreground hover:text-foreground cursor-pointer",
                                            onclick: move |_| skip_to_next(),
                                            "Skip for now"
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        "data-testid": "welcome-funds-continue-btn",
                                        class: "px-5 py-2.5 text-sm font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                        disabled: *funds_busy.read(),
                                        onclick: move |_| {
                                            let rails_to_save = welcome_selected_rails.read().clone();
                                            let pay_on = *welcome_payments_enabled.read();
                                            let already_ready = *onboarding::FUNDS_KEY_READY.peek();
                                            let flush_pending = *funds_vault_flush_pending.peek();
                                            let must_save_key = needs_funding_key && !already_ready;
                                            let phrase = if must_save_key {
                                                if *funds_mode.read() == "generate" {
                                                    if returning_prefs_unverified && !*funds_unverified_override.read() {
                                                        funds_error.set(Some(
                                                            "Check your encrypted backup, import your existing words, or confirm generating a new phrase."
                                                                .to_string(),
                                                        ));
                                                        return;
                                                    }
                                                    let phrase_empty =
                                                        generated_funds_phrase.peek().trim().is_empty();
                                                    if phrase_empty {
                                                        if let Ok(fresh) = onboarding::generate_funds_mnemonic() {
                                                            generated_funds_phrase.set(fresh);
                                                            funds_backup_checked.set(false);
                                                        }
                                                        funds_error.set(Some(
                                                            "A fresh 24-word phrase was generated — please back it up and confirm before continuing."
                                                                .to_string(),
                                                        ));
                                                        return;
                                                    }
                                                    if !*funds_backup_checked.peek() {
                                                        funds_error.set(Some("Please confirm you backed up your 24 words.".to_string()));
                                                        return;
                                                    }
                                                    Some(generated_funds_phrase.peek().clone())
                                                } else {
                                                    Some(import_funds_input.peek().clone())
                                                }
                                            } else {
                                                None
                                            };
                                            funds_busy.set(true);
                                            funds_error.set(None);
                                            spawn(async move {
                                                let had_phrase = phrase.is_some();
                                                let mut need_vault_flush = flush_pending;
                                                if let Some(phrase) = phrase {
                                                    // Guard against a concurrent `UserPrefsBlob` restore landing
                                                    // in the same tick before overwriting local secure storage,
                                                    // and fail closed on storage read errors.
                                                    match onboarding::try_load_funds_mnemonic() {
                                                        Ok(Some(_)) => {
                                                            onboarding::init_for_active_account();
                                                        }
                                                        Ok(None) => {
                                                            if let Err(e) = onboarding::store_funds_mnemonic(&phrase) {
                                                                funds_error.set(Some(e));
                                                                funds_busy.set(false);
                                                                return;
                                                            }
                                                            let target_schema = onboarding::schema_version_for_phrase(&phrase);
                                                            onboarding::set_funds_schema_version(target_schema);
                                                            funds_vault_flush_pending.set(true);
                                                            need_vault_flush = true;
                                                        }
                                                        Err(e) => {
                                                            funds_error.set(Some(format!(
                                                                "Could not verify Funding Key storage ({e}). Please retry before continuing."
                                                            )));
                                                            funds_busy.set(false);
                                                            return;
                                                        }
                                                    }
                                                }
                                                if need_vault_flush {
                                                    if let Err(e) = crate::platform::secure_storage::flush_web_vault().await {
                                                        log::error!("Welcome Step 3: web vault flush failed: {e}");
                                                        funds_error.set(Some(format!(
                                                            "Failed to persist your Funding Key to secure vault ({e}). Please retry before continuing."
                                                        )));
                                                        funds_busy.set(false);
                                                        return;
                                                    }
                                                    funds_vault_flush_pending.set(false);
                                                }
                                                if had_phrase {
                                                    generated_funds_phrase.set(crate::utils::zeroize_string::ZeroizeString::default());
                                                    import_funds_input.set(crate::utils::zeroize_string::ZeroizeString::default());
                                                }
                                                let has_revealed = !revealed_saved_phrase.peek().is_empty();
                                                if has_revealed {
                                                    revealed_saved_phrase.set(crate::utils::zeroize_string::ZeroizeString::default());
                                                }
                                                // Sync Step 5 Feature Hubs to match Step 3 provider selections.
                                                {
                                                    #[cfg(any(feature = "cashu", feature = "scruple", feature = "bch", feature = "spark"))]
                                                    {
                                                        let mut hubs = enabled_hubs.write();
                                                        let has_any_wallet_rail = pay_on
                                                            && rails_to_save.iter().any(|r| {
                                                                r == rail_ids::SPARK
                                                                    || r == rail_ids::CASHU_DIRECT
                                                                    || r == rail_ids::CASHU_LIGHTNING
                                                                    || r == rail_ids::SCRUPLE_ECASH
                                                                    || r == rail_ids::SCRUPLE_ONCHAIN
                                                                    || r == rail_ids::BCH_ONCHAIN
                                                            });
                                                        if has_any_wallet_rail {
                                                            hubs.insert("wallet".to_string());
                                                        } else {
                                                            hubs.remove("wallet");
                                                        }
                                                    }
                                                    #[cfg(feature = "bch")]
                                                    {
                                                        let has_bch = pay_on
                                                            && rails_to_save
                                                                .iter()
                                                                .any(|r| r == rail_ids::BCH_ONCHAIN);
                                                        if has_bch
                                                            && *welcome_publish_bch_address.peek()
                                                            && quick_profile_bch_address.peek().trim().is_empty()
                                                            && let Some(active_phrase) = onboarding::load_funds_mnemonic()
                                                            && let Ok(first_addr) = nostrblue_protocol::bch_types::derive_first_receive_address(
                                                                &active_phrase,
                                                                nostrblue_protocol::bch_types::BchNetwork::Mainnet,
                                                            )
                                                        {
                                                            quick_profile_bch_address.set(first_addr);
                                                        }
                                                    }
                                                }
                                                settings_store::merge_welcome_payment_selection(
                                                    pay_on,
                                                    rails_to_save,
                                                )
                                                .await;
                                                crate::platform::spawn::spawn_forever_catch_unwind(
                                                    "welcome_publish_payments",
                                                    async move {
                                                        let _ = crate::stores::user_prefs::sidecar::publish_main_now().await;
                                                    },
                                                );
                                                funds_busy.set(false);
                                                if discovery.peek().follow_count == 0 {
                                                    step.set(WelcomeStep::FollowPacks);
                                                } else {
                                                    step.set(WelcomeStep::FeatureHubs);
                                                }
                                            });
                                        },
                                        if *funds_busy.read() { "Saving..." } else { "Save & Continue →" }
                                    }
                                }
                            }
                            if *show_welcome_nwc_modal.read() {
                                crate::components::NwcSetupModal {
                                    on_close: move |_| show_welcome_nwc_modal.set(false),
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
                                            "px-3 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground cursor-pointer"
                                        } else {
                                            "px-3 py-1 text-xs rounded-full bg-muted text-muted-foreground hover:text-foreground cursor-pointer"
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
                                                "px-3 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground cursor-pointer"
                                            } else {
                                                "px-3 py-1 text-xs rounded-full bg-muted text-muted-foreground hover:text-foreground cursor-pointer"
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
                                            class: "px-3 py-2 text-xs font-medium rounded-lg border border-border hover:bg-accent cursor-pointer",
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
                                    div { class: "space-y-2.5 max-h-80 overflow-y-auto scrollbar-styled pr-1",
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
                                                                    class: "px-2.5 py-1 text-xs rounded-lg border border-border hover:bg-accent cursor-pointer",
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
                                                                        "inline-flex items-center gap-1 px-3 py-1 text-xs font-semibold rounded-lg bg-emerald-600 text-white cursor-pointer"
                                                                    } else {
                                                                        "px-3 py-1 text-xs font-semibold rounded-lg bg-primary text-primary-foreground cursor-pointer"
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
                                                                    if all_selected {
                                                                        CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                                                        "Selected"
                                                                    } else {
                                                                        "Select Pack"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        if is_expanded {
                                                            div { class: "pt-2 border-t border-border/60 grid grid-cols-1 sm:grid-cols-2 gap-1.5 max-h-44 overflow-y-auto scrollbar-styled",
                                                                for member in pack_members.iter() {
                                                                    {
                                                                        let pk = member.pubkey.clone();
                                                                        let hint = member.relay_hint.clone();
                                                                        let checked = selected_follows.read().contains_key(&pk);
                                                                        let display = profiles::get_cached_profile_tracked(&pk)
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
                                    div { class: "flex items-center gap-2",
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1 px-3 py-2 text-xs rounded-lg border border-border text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                                            onclick: move |_| step.set(WelcomeStep::FundsKey),
                                            ArrowLeftIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Back"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-2 text-xs text-muted-foreground hover:text-foreground cursor-pointer",
                                            onclick: move |_| step.set(WelcomeStep::FeatureHubs),
                                            "Skip for now"
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        "data-testid": "welcome-follows-continue-btn",
                                        class: "px-5 py-2.5 text-sm font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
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
                                                        crate::platform::spawn::spawn_forever_catch_unwind(
                                                            "welcome_warm_profiles",
                                                            async move {
                                                                let _ = profiles::fetch_profiles_batch_native(pubkeys).await;
                                                            },
                                                        );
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

                    // ── STEP 5: Feature Hubs, Blossom Media Storage, Quick Profile & Defaults ──
                    WelcomeStep::FeatureHubs => {
                        let d = discovery.read().clone();
                        let needs_network_defaults = d.nip65_relays_status.is_confirmed_absent()
                            || d.dm_relays_status.is_confirmed_absent()
                            || d.blossom_servers_status.is_confirmed_absent();
                        rsx! {
                            div { class: "rounded-2xl border border-border bg-card p-6 space-y-5",
                                div { class: "space-y-1",
                                    h2 { class: "text-lg font-bold", "Customize Your Feature Hubs" }
                                    p { class: "text-xs text-muted-foreground",
                                        "Choose which areas appear first in your sidebar, configure Blossom media storage, and optionally set up your profile."
                                    }
                                }

                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2.5",
                                    for preset in FEATURE_HUB_PRESETS.iter() {
                                        {
                                            let id = preset.id.to_string();
                                            let is_faith = preset.id == "faith";
                                            let active = enabled_hubs.read().contains(&id);
                                            rsx! {
                                                div {
                                                    key: "{preset.id}",
                                                    class: if active {
                                                        "p-3 rounded-xl border border-primary bg-primary/5 space-y-2.5"
                                                    } else {
                                                        "p-3 rounded-xl border border-border bg-background space-y-2.5"
                                                    },
                                                    label {
                                                        class: "cursor-pointer flex items-start gap-2.5",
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
                                                    if is_faith && active {
                                                        div { class: "pl-6 pt-1 border-t border-border/60 space-y-1.5",
                                                            p { class: "text-[11px] font-medium text-muted-foreground",
                                                                "Choose your scripture(s) — adapts the sidebar and reading experience:"
                                                            }
                                                            div { class: "flex flex-wrap gap-1.5",
                                                                for trad in FaithTradition::ALL.iter().copied() {
                                                                    {
                                                                        let checked = selected_faith_traditions.read().contains(&trad);
                                                                        rsx! {
                                                                            button {
                                                                                key: "{trad.id()}",
                                                                                r#type: "button",
                                                                                class: if checked {
                                                                                    "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-semibold rounded-lg bg-primary text-primary-foreground transition cursor-pointer"
                                                                                } else {
                                                                                    "px-2.5 py-1 text-xs font-medium rounded-lg border border-border bg-background text-muted-foreground hover:text-foreground transition cursor-pointer"
                                                                                },
                                                                                onclick: move |_| {
                                                                                    let mut list = selected_faith_traditions.write();
                                                                                    if let Some(pos) = list.iter().position(|t| *t == trad) {
                                                                                        if list.len() > 1 {
                                                                                            list.remove(pos);
                                                                                        }
                                                                                    } else {
                                                                                        list.push(trad);
                                                                                    }
                                                                                },
                                                                                if checked {
                                                                                    CheckIcon { class: "w-3 h-3".to_string() }
                                                                                }
                                                                                "{trad.display_name()}"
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

                                // Inline Blossom Media Server Setup (BUD-03 `kind 10063`)
                                div {
                                    class: "rounded-xl border border-border bg-background/60 p-4 space-y-3",
                                    "data-testid": "welcome-blossom-setup",
                                    div { class: "flex items-center justify-between gap-2",
                                        div { class: "flex items-center gap-2",
                                            CloudIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                            h3 { class: "text-xs font-bold text-foreground",
                                                "Blossom Media Storage (kind 10063)"
                                            }
                                        }
                                        span {
                                            class: if d.has_blossom_servers {
                                                "text-[10px] font-semibold px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400"
                                            } else {
                                                "text-[10px] font-semibold px-2 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400"
                                            },
                                            if d.has_blossom_servers { "Synced" } else { "Recommended" }
                                        }
                                    }
                                    p { class: "text-[11px] text-muted-foreground",
                                        "Pick the Blossom servers where your photos, videos, avatars, and NIP-5A sites are uploaded and mirrored."
                                    }
                                    BlossomServerManager {
                                        draft_servers: Some(draft_blossom_servers),
                                        compact: true,
                                        show_publish: false,
                                        show_local_cache_card: true,
                                    }
                                }

                                // Optional non-blocking quick profile card (`kind 0`) when profile is missing
                                if !d.has_profile {
                                    div { class: "rounded-xl border border-border bg-background/60 p-4 space-y-3",
                                        div { class: "flex items-center gap-2",
                                            UserIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                            h3 { class: "text-xs font-bold text-foreground",
                                                "Quick Profile Setup (Optional)"
                                            }
                                        }
                                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                            input {
                                                r#type: "text",
                                                value: "{quick_profile_name}",
                                                oninput: move |e| quick_profile_name.set(e.value()),
                                                placeholder: "Display name (e.g. Alice)",
                                                class: "px-3 py-2 text-xs rounded-lg border border-border bg-background text-foreground",
                                            }
                                            div { class: "flex items-center gap-2",
                                                input {
                                                    r#type: "url",
                                                    value: "{quick_profile_picture}",
                                                    oninput: move |e| quick_profile_picture.set(e.value()),
                                                    placeholder: "Avatar URL (or upload)",
                                                    class: "flex-1 min-w-0 px-3 py-2 text-xs rounded-lg border border-border bg-background text-foreground",
                                                }
                                                input {
                                                    id: "{avatar_picker.input_id()}",
                                                    r#type: "file",
                                                    accept: "image/*",
                                                    class: "hidden",
                                                    onchange: move |_| {
                                                        const AVATAR_SPEC: FileSpec = FileSpec {
                                                            accept: "image/*",
                                                            max_bytes: 10 * 1024 * 1024,
                                                        };
                                                        avatar_picker.take_input(AVATAR_SPEC, move |res| match res {
                                                            Ok(picked) => upload_avatar_bytes(picked.bytes, picked.mime_type),
                                                            Err(err) => {
                                                                let mut s = avatar_error;
                                                                s.set(Some(err));
                                                            }
                                                        });
                                                    },
                                                }
                                                button {
                                                    r#type: "button",
                                                    disabled: *avatar_uploading.read(),
                                                    class: "inline-flex items-center gap-1 px-2.5 py-2 text-xs font-medium rounded-lg border border-border bg-background hover:bg-accent shrink-0 cursor-pointer",
                                                    onclick: move |_| {
                                                        const AVATAR_SPEC: FileSpec = FileSpec {
                                                            accept: "image/*",
                                                            max_bytes: 10 * 1024 * 1024,
                                                        };
                                                        avatar_picker.pick(AVATAR_SPEC, move |res| match res {
                                                            Ok(picked) => upload_avatar_bytes(picked.bytes, picked.mime_type),
                                                            Err(err) => {
                                                                let mut s = avatar_error;
                                                                s.set(Some(err));
                                                            }
                                                        });
                                                    },
                                                    if *avatar_uploading.read() {
                                                        SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                                    } else {
                                                        UploadIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                    "Upload"
                                                }
                                            }
                                        }
                                        input {
                                            r#type: "text",
                                            value: "{quick_profile_bio}",
                                            oninput: move |e| quick_profile_bio.set(e.value()),
                                            placeholder: "Short bio (optional)",
                                            class: "w-full px-3 py-2 text-xs rounded-lg border border-border bg-background text-foreground",
                                        }
                                        {
                                            #[cfg(feature = "bch")]
                                            {
                                                let bch_raw = quick_profile_bch_address.read().clone();
                                                let bch_trimmed = bch_raw.trim();
                                                let bch_check = if bch_trimmed.is_empty() {
                                                    None
                                                } else {
                                                    Some(nostrblue_protocol::bch_tips::normalize_cashaddr(bch_trimmed))
                                                };
                                                let bch_selected = welcome_selected_rails
                                                    .read()
                                                    .iter()
                                                    .any(|r| r == nostrblue_protocol::wallet_keys::rail_ids::BCH_ONCHAIN);
                                                if bch_selected || !bch_trimmed.is_empty() {
                                                    rsx! {
                                                        div { class: "space-y-1.5 pt-1",
                                                            label { class: "inline-flex items-center gap-1.5 text-[11px] font-semibold text-foreground",
                                                                BchIcon { class: "w-3.5 h-3.5 text-emerald-600 dark:text-emerald-400" }
                                                                "BCH Tip Receiving Address (auto-derived or paste external CashAddr)"
                                                            }
                                                            input {
                                                                r#type: "text",
                                                                value: "{quick_profile_bch_address}",
                                                                oninput: move |e| quick_profile_bch_address.set(e.value()),
                                                                placeholder: "bitcoincash:q...",
                                                                class: "w-full px-3 py-2 text-xs font-mono rounded-lg border border-border bg-background text-foreground",
                                                            }
                                                            if let Some(ref res) = bch_check {
                                                                match res {
                                                                    Ok(canon) => rsx! {
                                                                        p { class: "text-[11px] text-emerald-600 dark:text-emerald-400 font-mono truncate",
                                                                            "Valid CashAddr: {canon}"
                                                                        }
                                                                    },
                                                                    Err(err) => rsx! {
                                                                        p { class: "text-[11px] text-destructive",
                                                                            "Invalid CashAddr: {err}"
                                                                        }
                                                                    },
                                                                }
                                                            }
                                                        }
                                                    }
                                                } else {
                                                    rsx! {}
                                                }
                                            }
                                            #[cfg(not(feature = "bch"))]
                                            {
                                                rsx! {}
                                            }
                                        }
                                        if let Some(ref err) = *avatar_error.read() {
                                            p { class: "text-[11px] text-destructive", "{err}" }
                                        }
                                    }
                                }
                                {
                                    #[cfg(feature = "bch")]
                                    {
                                        let bch_selected = welcome_selected_rails
                                            .read()
                                            .iter()
                                            .any(|r| r == nostrblue_protocol::wallet_keys::rail_ids::BCH_ONCHAIN);
                                        if d.has_profile
                                            && *welcome_publish_bch_address.read()
                                            && bch_selected
                                        {
                                            let bch_raw = quick_profile_bch_address.read().clone();
                                            let bch_trimmed = bch_raw.trim();
                                            let bch_check = if bch_trimmed.is_empty() {
                                                None
                                            } else {
                                                Some(nostrblue_protocol::bch_tips::normalize_cashaddr(bch_trimmed))
                                            };
                                            rsx! {
                                                div { class: "rounded-xl border border-emerald-500/30 bg-emerald-500/5 p-4 space-y-2",
                                                    div { class: "flex items-center gap-2",
                                                        BchIcon { class: "w-4 h-4 text-emerald-600 dark:text-emerald-400 shrink-0" }
                                                        h3 { class: "text-xs font-bold text-foreground",
                                                            "BCH Tip Receiving Address"
                                                        }
                                                    }
                                                    p { class: "text-[11px] text-muted-foreground",
                                                        "Pre-filled from your Funding Key (m/44'/145'/0'/0/0). Edit to paste an external wallet CashAddr instead, or clear to skip publishing."
                                                    }
                                                    input {
                                                        r#type: "text",
                                                        value: "{quick_profile_bch_address}",
                                                        oninput: move |e| quick_profile_bch_address.set(e.value()),
                                                        placeholder: "bitcoincash:q...",
                                                        class: "w-full px-3 py-2 text-xs font-mono rounded-lg border border-border bg-background text-foreground",
                                                    }
                                                    if let Some(ref res) = bch_check {
                                                        match res {
                                                            Ok(canon) => rsx! {
                                                                p { class: "text-[11px] text-emerald-600 dark:text-emerald-400 font-mono truncate",
                                                                    "Valid CashAddr: {canon}"
                                                                }
                                                            },
                                                            Err(err) => rsx! {
                                                                p { class: "text-[11px] text-destructive",
                                                                    "Invalid CashAddr: {err}"
                                                                }
                                                            },
                                                        }
                                                    }
                                                }
                                            }
                                        } else {
                                            rsx! {}
                                        }
                                    }
                                    #[cfg(not(feature = "bch"))]
                                    {
                                        rsx! {}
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
                                                " (NIP-65 relays, NIP-17 DM inbox relays, and your chosen Blossom servers — never overwrites existing lists)."
                                            }
                                        }
                                    }
                                }

                                if let Some(err) = finish_error.read().as_ref() {
                                    p { class: "text-xs text-destructive", "{err}" }
                                }

                                div { class: "flex items-center justify-between pt-2",
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-3 py-2 text-xs rounded-lg border border-border text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                                        onclick: move |_| step.set(WelcomeStep::FollowPacks),
                                        ArrowLeftIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Back"
                                    }
                                    button {
                                        r#type: "button",
                                        "data-testid": "welcome-hubs-continue-btn",
                                        class: "px-6 py-2.5 text-sm font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                        disabled: *finish_busy.read(),
                                        onclick: move |_| {
                                            finish_busy.set(true);
                                            finish_error.set(None);
                                            let chosen = enabled_hubs.read().clone();
                                            let faith_traditions = selected_faith_traditions.read().clone();
                                            let publish_defaults = *publish_missing_defaults.read();
                                            let disc = discovery.read().clone();
                                            let staged_blossom = draft_blossom_servers.read().clone();
                                            let prof_name = quick_profile_name.read().trim().to_string();
                                            let prof_bio = quick_profile_bio.read().trim().to_string();
                                            let prof_pic = quick_profile_picture.read().trim().to_string();
                                            #[cfg(feature = "bch")]
                                            let prof_bch_raw = quick_profile_bch_address.read().trim().to_string();
                                            #[cfg(feature = "bch")]
                                            let bch_hub_enabled = welcome_selected_rails
                                                .read()
                                                .iter()
                                                .any(|r| r == nostrblue_protocol::wallet_keys::rail_ids::BCH_ONCHAIN);
                                            #[cfg(feature = "bch")]
                                            let want_publish_bch = *welcome_publish_bch_address.read()
                                                && bch_hub_enabled;
                                            #[cfg(feature = "bch")]
                                            let prof_bch_valid = if want_publish_bch && !prof_bch_raw.is_empty() {
                                                match nostrblue_protocol::bch_tips::normalize_cashaddr(&prof_bch_raw) {
                                                    Ok(canon) => Some(canon),
                                                    Err(e) => {
                                                        finish_error.set(Some(format!(
                                                            "Invalid Bitcoin Cash address: {e}"
                                                        )));
                                                        finish_busy.set(false);
                                                        return;
                                                    }
                                                }
                                            } else {
                                                None
                                            };
                                            spawn(async move {
                                                // Persist Faith & Scripture preference from Step 5.
                                                #[cfg(feature = "scripture")]
                                                {
                                                    let mut faith = settings_store::SETTINGS.peek().faith.clone();
                                                    faith.enabled = chosen.contains("faith");
                                                    faith.configured = true;
                                                    if !faith_traditions.is_empty() {
                                                        faith.primary_tradition = faith_traditions.first().copied();
                                                        faith.traditions = faith_traditions;
                                                    }
                                                    settings_store::update_faith_settings(faith).await;
                                                }
                                                #[cfg(not(feature = "scripture"))]
                                                let _ = faith_traditions;

                                                // Build prioritized sidebar order and initial Fast Pass from selected hubs.
                                                let mut ordered: Vec<SidebarItem> = vec![
                                                    SidebarItem::Home,
                                                    SidebarItem::Explore,
                                                    SidebarItem::Notifications,
                                                    SidebarItem::Messages,
                                                ];
                                                let mut fast_pass_seed: Vec<SidebarItem> = Vec::new();
                                                for preset in FEATURE_HUB_PRESETS {
                                                    if chosen.contains(preset.id) {
                                                        for &item in preset.items {
                                                            if !ordered.contains(&item) {
                                                                ordered.push(item);
                                                            }
                                                            if !matches!(
                                                                item,
                                                                SidebarItem::Home
                                                                    | SidebarItem::Explore
                                                                    | SidebarItem::Notifications
                                                                    | SidebarItem::Messages
                                                                    | SidebarItem::Profile
                                                                    | SidebarItem::Settings
                                                            ) && item.is_feature_enabled()
                                                                && !fast_pass_seed.contains(&item)
                                                                && fast_pass_seed.len()
                                                                    < sidebar_store::DEFAULT_FAST_PASS_SLOTS
                                                            {
                                                                fast_pass_seed.push(item);
                                                            }
                                                        }
                                                    }
                                                }
                                                for raw_id in sidebar_store::default_fast_pass_ids() {
                                                    if fast_pass_seed.len()
                                                        >= sidebar_store::DEFAULT_FAST_PASS_SLOTS
                                                    {
                                                        break;
                                                    }
                                                    if let Some(item) = SidebarItem::from_id(&raw_id)
                                                        && item.is_feature_enabled()
                                                        && !fast_pass_seed.contains(&item)
                                                    {
                                                        fast_pass_seed.push(item);
                                                    }
                                                }
                                                let slot_count = *sidebar_store::SIDEBAR_SLOT_COUNT.peek();
                                                let _ = sidebar_store::save_sidebar_preferences(ordered, slot_count).await;

                                                // Preserve pinned nsites & cross-device items in Fast Pass!
                                                let existing_fp = sidebar_store::FAST_PASS_PREFS.peek().clone();
                                                let fp_prefs = sidebar_store::FastPassPreferencesData::from_edited_preserving_unavailable(
                                                    &existing_fp,
                                                    &fast_pass_seed,
                                                    sidebar_store::DEFAULT_FAST_PASS_SLOTS,
                                                );
                                                sidebar_store::save_fast_pass_preferences(fp_prefs).await;

                                                // Commit staged Blossom server list immediately before publishing.
                                                if !staged_blossom.is_empty() {
                                                    blossom_store::set_servers(staged_blossom);
                                                }

                                                // Publish missing default network lists ONLY when confirmed absent (`D7`),
                                                // optional quick profile, and unified prefs in background.
                                                crate::platform::spawn::spawn_forever_catch_unwind(
                                                    "welcome_publish_defaults",
                                                    async move {
                                                        if publish_defaults {
                                                            if let Some(client) = nostr_client::get_client() {
                                                                if disc.nip65_relays_status.is_confirmed_absent() {
                                                                    let defaults = relay::default_relays();
                                                                    let _ = relay::publish_relay_list(defaults, client.clone()).await;
                                                                }
                                                                if disc.dm_relays_status.is_confirmed_absent() {
                                                                    let dm_defaults = relay::default_dm_relays();
                                                                    let _ = relay::publish_dm_relay_list(dm_defaults, client).await;
                                                                }
                                                            }
                                                            if disc.blossom_servers_status.is_confirmed_absent() {
                                                                let _ = blossom_store::publish_user_servers().await;
                                                            }
                                                        }
                                                        #[cfg(feature = "bch")]
                                                        if bch_hub_enabled {
                                                            crate::stores::bch::update_bch_prefs(|p| {
                                                                p.auto_load = true;
                                                            });
                                                        }
                                                        #[cfg(feature = "bch")]
                                                        let has_prof_bch = prof_bch_valid.is_some();
                                                        #[cfg(not(feature = "bch"))]
                                                        let has_prof_bch = false;
                                                        if disc.profile_status.is_confirmed_absent()
                                                            && (!prof_name.is_empty()
                                                                || !prof_bio.is_empty()
                                                                || !prof_pic.is_empty()
                                                                || has_prof_bch)
                                                        {
                                                            let mut meta = nostr_sdk::prelude::Metadata::new();
                                                            if !prof_name.is_empty() {
                                                                meta = meta.display_name(&prof_name).name(&prof_name);
                                                            }
                                                            if !prof_bio.is_empty() {
                                                                meta = meta.about(&prof_bio);
                                                            }
                                                            if !prof_pic.is_empty()
                                                                && let Ok(url) = nostr_sdk::prelude::Url::parse(&prof_pic)
                                                            {
                                                                meta = meta.picture(url);
                                                            }
                                                            #[cfg(feature = "bch")]
                                                            if let Some(ref bch_canon) = prof_bch_valid
                                                                && let Ok(bare) = nostrblue_protocol::bch_tips::strip_cashaddr_prefix(bch_canon)
                                                            {
                                                                meta.custom.insert(
                                                                    "bch_address".to_string(),
                                                                    serde_json::Value::String(bare),
                                                                );
                                                            }
                                                            let _ = nostr_client::publish_metadata(meta).await;
                                                        }
                                                        #[cfg(feature = "bch")]
                                                        if let Some(ref bch_canon) = prof_bch_valid {
                                                            let _ = crate::stores::bch::publish_my_bch_address(
                                                                bch_canon,
                                                                Some(true),
                                                            )
                                                            .await;
                                                        }
                                                        let _ = crate::stores::user_prefs::sidecar::publish_main_now().await;
                                                    },
                                                );
                                                finish_busy.set(false);
                                                step.set(WelcomeStep::ControlsTour);
                                            });
                                        },
                                        if *finish_busy.read() { "Saving Setup..." } else { "Continue →" }
                                    }
                                }
                            }
                        }
                    }

                    // ── STEP 6: Interactive `+` Fold-Out Tour & Customization Guide ──
                    WelcomeStep::ControlsTour => rsx! {
                        div { class: "rounded-2xl border border-border bg-card p-6 space-y-5",
                            div { class: "text-center space-y-1",
                                h2 { class: "text-lg font-bold",
                                    "One "
                                    span { class: "text-blue-500", "+" }
                                    " Button to Create Anything"
                                }
                                p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                                    "Your post menu folds out from the blue + button anywhere in nostr.blue. Try tapping + or switching sections below."
                                }
                            }

                            crate::components::WelcomeCreateFoldoutDemo {}

                            div { class: "grid grid-cols-1 sm:grid-cols-3 gap-3",
                                div { class: "p-3.5 rounded-xl bg-background border border-border space-y-1.5",
                                    div { class: "text-xs font-bold text-blue-500",
                                        "+ Quick Double Arc"
                                    }
                                    p { class: "text-xs text-muted-foreground leading-relaxed",
                                        "Tap + from the bottom bar or sidebar to fan out Note, Photo, Story, Vert, Voice, and Poll in one quick motion."
                                    }
                                }
                                div { class: "p-3.5 rounded-xl bg-background border border-border space-y-1.5",
                                    div { class: "inline-flex items-center gap-1 text-xs font-bold text-blue-500",
                                        SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Smart Center & More"
                                    }
                                    p { class: "text-xs text-muted-foreground leading-relaxed",
                                        "The center orb adapts to whichever app you are browsing (like Sites, Games, or Recipes). Tap More for all creators."
                                    }
                                }
                                div { class: "p-3.5 rounded-xl bg-background border border-border space-y-1.5",
                                    div { class: "inline-flex items-center gap-1 text-xs font-bold text-blue-500",
                                        SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Edit Anytime in Settings"
                                    }
                                    p { class: "text-xs text-muted-foreground leading-relaxed",
                                        "Personalize your + menu, Fast Pass shortcuts, pinned NIP-5A/5D sites, and sidebar anytime — synced encrypted via NIP-78."
                                    }
                                }
                            }

                            div { class: "flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-border",
                                div { class: "flex items-center gap-2",
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-3 py-2 text-xs rounded-xl border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                        onclick: move |_| step.set(WelcomeStep::FeatureHubs),
                                        ArrowLeftIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Back"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3.5 py-2 text-xs font-medium rounded-xl border border-border hover:bg-accent text-foreground transition cursor-pointer",
                                        onclick: move |_| {
                                            *crate::stores::back_navigation::CREATE_MENU_CUSTOMIZER_OPEN.write() = true;
                                        },
                                        "Customize my + menu now"
                                    }
                                }
                                button {
                                    r#type: "button",
                                    "data-testid": "welcome-finish-btn",
                                    class: "px-6 py-2.5 text-sm font-semibold rounded-xl bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white shadow-md shadow-blue-500/30 transition cursor-pointer",
                                    onclick: move |_| {
                                        navigator.push(Route::Home { list: String::new() });
                                    },
                                    "Enter nostr.blue →"
                                }
                            }
                        }
                    },
                }
            }
        }
    }
}

#[component]
fn HealthTile(title: &'static str, ready: bool, status: String) -> Element {
    rsx! {
        div { class: "p-3 rounded-xl bg-accent/40 border border-border flex items-start gap-2.5",
            if ready {
                CheckCircleIcon { class: "w-4 h-4 text-emerald-500 shrink-0 mt-0.5".to_string() }
            } else {
                AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0 mt-0.5".to_string() }
            }
            div { class: "min-w-0",
                p { class: "text-muted-foreground font-medium", "{title}" }
                p { class: "text-sm font-bold text-foreground truncate", "{status}" }
            }
        }
    }
}
