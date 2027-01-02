//! Step 2 of `/welcome`: Silent Returning-User Discovery & Network Health summary.

use dioxus::prelude::*;

use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon, RefreshIcon, SparklesIcon};
use crate::routes::Route;
use crate::stores::onboarding;

use super::state::{WelcomeFlowState, WelcomeStep};

/// Step 2A: Non-destructive relay & encrypted backup discovery spinner.
#[component]
pub(super) fn WelcomeDiscoveringStep() -> Element {
    rsx! {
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
    }
}

/// Step 2B: Returning-user 4-tile Network Health summary with 1-click repair
/// and fail-closed encrypted backup retry.
#[component]
pub(super) fn WelcomeBackStep(state: WelcomeFlowState) -> Element {
    let navigator = use_navigator();
    let mut step = state.step;
    let mut discovery = state.discovery;
    let mut funds_backup_retrying = state.funds_backup_retrying;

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
                {
                    let marmot_missing = d.marmot_prerequisites_missing();
                    let (marmot_ready, marmot_status) = if d.marmot_enabled {
                        if marmot_missing.is_empty() {
                            (
                                true,
                                if d.marmot_has_pq_kp {
                                    "Ready (PQ + Classical)".to_string()
                                } else {
                                    "Ready".to_string()
                                },
                            )
                        } else {
                            (false, format!("Needs {}", marmot_missing[0]))
                        }
                    } else if d.has_marmot_key_packages {
                        (true, "Active on another device (Off here)".to_string())
                    } else {
                        (true, "Off (opt-in)".to_string())
                    };
                    rsx! {
                        HealthTile {
                            title: "Marmot (MLS)",
                            ready: marmot_ready,
                            status: marmot_status,
                        }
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
                            step.set(WelcomeStep::next_after_funds(d.follow_count));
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
