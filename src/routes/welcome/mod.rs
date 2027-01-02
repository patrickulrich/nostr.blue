//! Unified 6-Step Welcome & Onboarding Flow (`/welcome`)
//!
//! 1. **Welcome / Sign In or Sign Up** ([`AuthSignInCard`]):
//!    - Signer-first ordering (Android NIP-55, Web NIP-07, NIP-46 `bunker://` + QR `nostrconnect://`,
//!      Sign in with Google Drive backup/restore, Create New Account, `nsec` login, read-only `npub`)
//!    - Unified App-Wide Terms checkbox + feature-aware expandable policy summary
//!    - Pre-connect Tor/SOCKS5 proxy toggle on native builds (`desktop` / `mobile`)
//!    - Prominent **"Browse as Guest"** escape hatch to `/explore`
//! 2. **Silent Returning-User Hydration** ([`step_discovery`]):
//!    - Checks `UserPrefsBlob`, `kind 0`, `kind 3`, `kind 10002`, `kind 10050`, `kind 10063`, `kind 17375`
//!    - Never overwrites remote state; returning users see a 4-tile Network Health summary
//!      (Profile, Relays, Blossom, Follows) with a 1-click **"Fix Missing Setup"** path
//! 3. **Payments & Unified 24-Word BIP-39 Funds Recovery Phrase** ([`step_funds`], [`funds_phrase_card`]):
//!    - Strictly feature-gated (`cashu`, `scruple`, `bch`, `spark`, `web` WebLN, `external_payment_uris`);
//!      never forces a BIP-39 phrase on `playstore` / non-wallet builds
//! 4. **Find People via NIP-51 Follow Packs (`kind 39089`)** ([`step_follows`]):
//!    - Category pills + curated batch fetch + live discovery + keyword search + `naddr1...` paste +
//!      expandable member preview
//! 5. **Feature Hubs, Blossom Media Server Setup (`kind 10063`), Quick Profile (`kind 0`) & Defaults**
//!    ([`step_hubs`]):
//!    - Feature-gated sidebar hub presets preserving existing `FastPass` / pinned NIP-5A/5D nsites
//!    - Inline `BlossomServerManager` in draft mode + optional non-blocking quick `kind 0` profile
//! 6. **Interactive `+` Fold-Out Tour & Customization Guide** ([`step_tour`])

mod funds_phrase_card;
mod state;
mod step_discovery;
mod step_follows;
mod step_funds;
mod step_hubs;
mod step_tour;

use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use nostrblue_protocol::wallet_keys::PaymentAssetKind;

use crate::components::login_section::{AuthCompleted, AuthSignInCard};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::onboarding::{self, OnboardingDiscovery, CURATED_STARTER_PACK_NADDRS};
use crate::stores::social::packs_store::{self, StarterPack};
use crate::stores::ui::i18n::tr;
use crate::stores::ui::settings_store::{self, FaithTradition};
use crate::stores::{auth_store, blossom_store};
use crate::utils::zeroize_string::ZeroizeString;

use state::{
    default_enabled_hubs, default_welcome_selected_rails, WelcomeFlowState, WelcomeStep,
};
use step_discovery::{WelcomeBackStep, WelcomeDiscoveringStep};
use step_follows::WelcomeFollowPacksStep;
use step_funds::WelcomeFundsStep;
use step_hubs::WelcomeFeatureHubsStep;
use step_tour::WelcomeControlsTourStep;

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
    let mut welcome_selected_rails = use_signal(default_welcome_selected_rails);
    let mut welcome_payments_hydrated = use_signal(|| false);
    let welcome_asset_memory = use_signal(HashMap::<PaymentAssetKind, Vec<String>>::new);
    let mut funds_mode = use_signal(|| "generate"); // "generate" | "import"
    let mut generated_funds_phrase =
        use_signal(|| onboarding::generate_funds_mnemonic().unwrap_or_default());
    let mut import_funds_input = use_signal(ZeroizeString::default);
    let mut revealed_saved_phrase = use_signal(ZeroizeString::default);
    let funds_vault_flush_pending = use_signal(|| false);
    let mut funds_backup_checked = use_signal(|| false);
    let funds_unverified_override = use_signal(|| false);
    let funds_backup_retrying = use_signal(|| false);
    #[cfg(feature = "bch")]
    let mut welcome_publish_bch_address = use_signal(|| true);

    // Step 4 follow packs state
    let mut packs = use_signal(Vec::<StarterPack>::new);
    let mut packs_loading = use_signal(|| false);
    let mut packs_loaded = use_signal(|| false);
    let packs_guard = use_stale_guard();
    let active_category = use_signal(|| "all".to_string());
    let pack_search = use_signal(String::new);
    let naddr_input = use_signal(String::new);
    let naddr_error = use_signal(|| Option::<String>::None);
    let expanded_pack = use_signal(|| Option::<String>::None);
    let selected_follows = use_signal(HashMap::<String, Option<String>>::new);

    // Step 5 feature hubs, Marmot opt-in, Blossom draft servers, quick profile, and network defaults
    #[cfg_attr(not(feature = "bch"), allow(unused_mut))]
    let mut enabled_hubs = use_signal(default_enabled_hubs);
    let mut welcome_marmot_enabled = use_signal(|| {
        crate::stores::dms::is_feed_enabled_peek(
            nostrblue_protocol::messaging_types::ChatFeedType::Marmot,
        )
    });
    let selected_faith_traditions = use_signal(|| {
        let cur = &settings_store::SETTINGS.peek().faith;
        if cur.traditions.is_empty() {
            vec![FaithTradition::Bible]
        } else {
            cur.traditions.clone()
        }
    });
    let publish_missing_defaults = use_signal(|| true);
    let mut draft_blossom_servers = use_signal(|| {
        blossom_store::RECOMMENDED_DEFAULT_SERVERS
            .iter()
            .map(|s| (*s).to_string())
            .collect::<Vec<String>>()
    });
    let mut blossom_draft_seeded = use_signal(|| false);
    let quick_profile_name = use_signal(String::new);
    let quick_profile_bio = use_signal(String::new);
    let quick_profile_picture = use_signal(String::new);
    #[cfg(feature = "bch")]
    let quick_profile_bch_address = use_signal(String::new);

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
                *rev = ZeroizeString::default();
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
                *g = ZeroizeString::default();
            }
            if let Ok(mut imp) = import_funds_input.try_write() {
                *imp = ZeroizeString::default();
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
            *g = ZeroizeString::default();
        }
        if let Ok(mut imp) = import_funds_input.try_write() {
            *imp = ZeroizeString::default();
        }
        if let Ok(mut rev) = revealed_saved_phrase.try_write() {
            *rev = ZeroizeString::default();
        }
    });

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
            welcome_marmot_enabled.set(info.marmot_enabled);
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
            step.set(WelcomeStep::route_returning_user(&info));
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

    let flow_state = WelcomeFlowState {
        step,
        was_new_signup,
        discovery,
        welcome_payments_enabled,
        welcome_selected_rails,
        welcome_payments_hydrated,
        welcome_asset_memory,
        funds_mode,
        generated_funds_phrase,
        import_funds_input,
        revealed_saved_phrase,
        funds_vault_flush_pending,
        funds_backup_checked,
        funds_unverified_override,
        funds_backup_retrying,
        #[cfg(feature = "bch")]
        welcome_publish_bch_address,
        packs,
        packs_loading,
        active_category,
        pack_search,
        naddr_input,
        naddr_error,
        expanded_pack,
        selected_follows,
        enabled_hubs,
        welcome_marmot_enabled,
        selected_faith_traditions,
        publish_missing_defaults,
        draft_blossom_servers,
        quick_profile_name,
        quick_profile_bio,
        quick_profile_picture,
        #[cfg(feature = "bch")]
        quick_profile_bch_address,
    };

    let has_session = {
        let auth = auth_store::AUTH_STATE.read();
        auth.is_authenticated || auth.pubkey.is_some()
    };

    let current_step = *step.read();
    let step_num = current_step.step_number();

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
                            h1 { class: "text-xl font-bold tracking-tight truncate", "{tr(\"welcome.title\")}" }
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

                match current_step {
                    WelcomeStep::Auth => rsx! {
                        div { class: "space-y-3",
                            p { class: "text-xs text-muted-foreground",
                                "{tr(\"welcome.get_started\")} · {tr(\"welcome.create_account\")} · {tr(\"welcome.sign_in_existing\")}"
                            }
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
                        }
                    },
                    WelcomeStep::Discovering => rsx! { WelcomeDiscoveringStep {} },
                    WelcomeStep::WelcomeBack => rsx! { WelcomeBackStep { state: flow_state } },
                    WelcomeStep::FundsKey => rsx! { WelcomeFundsStep { state: flow_state } },
                    WelcomeStep::FollowPacks => rsx! { WelcomeFollowPacksStep { state: flow_state } },
                    WelcomeStep::FeatureHubs => rsx! { WelcomeFeatureHubsStep { state: flow_state } },
                    WelcomeStep::ControlsTour => rsx! { WelcomeControlsTourStep { step } },
                }
            }
        }
    }
}
