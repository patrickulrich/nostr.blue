//! Shared onboarding state, step routing helpers, feature hub presets, and
//! pure data transforms for the 6-step `/welcome` wizard.

use std::collections::{HashMap, HashSet};

#[cfg(feature = "scripture")]
use dioxus::prelude::ReadableExt;
use dioxus::prelude::Signal;
use nostrblue_protocol::wallet_keys::{rail_ids, PaymentAssetKind};

use crate::stores::onboarding::{DiscoveryStatus, OnboardingDiscovery, CURATED_PACK_CATEGORIES};
use crate::stores::social::packs_store::StarterPack;
use crate::stores::ui::settings_store::{FaithTradition, PaymentPreferences};
use crate::stores::ui::sidebar_store::{self, SidebarItem};
use crate::utils::zeroize_string::ZeroizeString;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WelcomeStep {
    Auth,
    Discovering,
    WelcomeBack,
    FundsKey,
    FollowPacks,
    FeatureHubs,
    ControlsTour,
}

impl WelcomeStep {
    /// 1-based visual step indicator shown in the `/welcome` header & progress bar.
    pub(super) const fn step_number(self) -> u8 {
        match self {
            Self::Auth => 1,
            Self::Discovering | Self::WelcomeBack => 2,
            Self::FundsKey => 3,
            Self::FollowPacks => 4,
            Self::FeatureHubs => 5,
            Self::ControlsTour => 6,
        }
    }

    /// Next step after completing or skipping Step 3 (Currencies & Funding Key).
    pub(super) const fn next_after_funds(follow_count: usize) -> Self {
        if follow_count == 0 {
            Self::FollowPacks
        } else {
            Self::FeatureHubs
        }
    }

    /// Determine the fail-closed landing step for a returning user after Step 2
    /// discovery completes.
    pub(super) fn route_returning_user(info: &OnboardingDiscovery) -> Self {
        if info.is_fully_set_up() {
            Self::WelcomeBack
        } else if cfg!(any(
            feature = "cashu",
            feature = "mostro",
            feature = "scruple",
            feature = "bch",
            feature = "spark"
        )) && info.funds_key_status.is_confirmed_absent()
        {
            Self::FundsKey
        } else if info.funds_key_status == DiscoveryStatus::FetchFailed
            && (info.has_profile || info.has_nip65_relays || info.follow_count > 0)
        {
            // Fail closed: do not push a duplicate 24-word generator when
            // encrypted backup verification timed out or failed.
            Self::WelcomeBack
        } else if info.follow_count == 0 {
            Self::FollowPacks
        } else {
            Self::FeatureHubs
        }
    }
}

/// Curated sidebar hub presets presented on Step 5.
pub(super) struct FeatureHubPreset {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub default_on: bool,
    pub items: &'static [SidebarItem],
}

pub(super) const FEATURE_HUB_PRESETS: &[FeatureHubPreset] = &[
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
        description: "NIP-17 private messages, NIP-29 relay groups, NIP-28 channels (optional Marmot MLS opt-in below)",
        default_on: true,
        items: &[
            SidebarItem::Messages,
            SidebarItem::Groups,
            SidebarItem::Chats,
        ],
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

/// Shared reactive state owned by [`super::Welcome`] and passed cheaply by
/// `Copy` into each step submodule so navigating Back/Next preserves edits and
/// unmount zeroization covers every secret phrase buffer.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct WelcomeFlowState {
    pub step: Signal<WelcomeStep>,
    pub was_new_signup: Signal<bool>,
    pub discovery: Signal<OnboardingDiscovery>,
    pub welcome_payments_enabled: Signal<bool>,
    pub welcome_selected_rails: Signal<Vec<String>>,
    pub welcome_payments_hydrated: Signal<bool>,
    pub welcome_asset_memory: Signal<HashMap<PaymentAssetKind, Vec<String>>>,
    pub funds_mode: Signal<&'static str>,
    pub generated_funds_phrase: Signal<ZeroizeString>,
    pub import_funds_input: Signal<ZeroizeString>,
    pub revealed_saved_phrase: Signal<ZeroizeString>,
    pub funds_vault_flush_pending: Signal<bool>,
    pub funds_backup_checked: Signal<bool>,
    pub funds_unverified_override: Signal<bool>,
    pub funds_backup_retrying: Signal<bool>,
    #[cfg(feature = "bch")]
    pub welcome_publish_bch_address: Signal<bool>,
    pub packs: Signal<Vec<StarterPack>>,
    pub packs_loading: Signal<bool>,
    pub active_category: Signal<String>,
    pub pack_search: Signal<String>,
    pub naddr_input: Signal<String>,
    pub naddr_error: Signal<Option<String>>,
    pub expanded_pack: Signal<Option<String>>,
    pub selected_follows: Signal<HashMap<String, Option<String>>>,
    pub enabled_hubs: Signal<HashSet<String>>,
    pub welcome_marmot_enabled: Signal<bool>,
    pub selected_faith_traditions: Signal<Vec<FaithTradition>>,
    pub publish_missing_defaults: Signal<bool>,
    pub draft_blossom_servers: Signal<Vec<String>>,
    pub quick_profile_name: Signal<String>,
    pub quick_profile_bio: Signal<String>,
    pub quick_profile_picture: Signal<String>,
    #[cfg(feature = "bch")]
    pub quick_profile_bch_address: Signal<String>,
}

/// Build the initial compile-feature-aware list of selected payment rails for Step 3.
pub(super) fn default_welcome_selected_rails() -> Vec<String> {
    #[cfg_attr(not(feature = "external_payment_uris"), allow(unused_mut))]
    let mut rails = PaymentPreferences::default_build_rails_for_asset(PaymentAssetKind::BtcSats);
    #[cfg(feature = "external_payment_uris")]
    {
        rails.push(rail_ids::NIP_A3_PAYTO.to_string());
    }
    rails
}

/// Build the initial set of enabled Feature Hub preset IDs for Step 5.
pub(super) fn default_enabled_hubs() -> HashSet<String> {
    #[allow(unused_mut)]
    let mut hubs: HashSet<String> = FEATURE_HUB_PRESETS
        .iter()
        .filter(|h| h.default_on)
        .map(|h| h.id.to_string())
        .collect();
    #[cfg(feature = "scripture")]
    if dioxus::core::Runtime::try_current().is_some()
        && crate::stores::settings_store::SETTINGS.peek().faith.is_active()
    {
        hubs.insert("faith".to_string());
    }
    hubs
}

/// Format the badge summary describing which self-custodial rails are backed by
/// the unified 24-word Funding Key.
pub(super) fn funding_key_targets_label(selected_rails: &[String]) -> String {
    let mut parts: Vec<&'static str> = Vec::new();
    if selected_rails.iter().any(|r| r == rail_ids::SPARK) {
        parts.push("Bitcoin (Spark Lightning)");
    }
    if selected_rails
        .iter()
        .any(|r| r == rail_ids::CASHU_DIRECT || r == rail_ids::CASHU_LIGHTNING)
    {
        parts.push("Bitcoin (Cashu)");
    }
    if selected_rails
        .iter()
        .any(|r| r == rail_ids::SCRUPLE_ECASH || r == rail_ids::SCRUPLE_ONCHAIN)
    {
        parts.push("Scruple");
    }
    if selected_rails.iter().any(|r| r == rail_ids::BCH_ONCHAIN) {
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
}

/// Filter starter packs on Step 4 by case-insensitive keyword query and topic pill.
pub(super) fn filter_starter_packs(
    packs: &[StarterPack],
    query: &str,
    category_id: &str,
) -> Vec<StarterPack> {
    let q = query.trim().to_ascii_lowercase();
    let cat_keywords: Option<&[&str]> = CURATED_PACK_CATEGORIES
        .iter()
        .find(|c| c.id == category_id)
        .map(|c| c.keywords);
    packs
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
        .collect()
}

/// Build prioritized sidebar ordering and initial Fast Pass slot items from the
/// user's chosen Step 5 Feature Hub presets and explicit Marmot opt-in choice.
///
/// `SidebarItem::Messages` (`/dms`) is ALWAYS pinned in the top 4 core slots;
/// `SidebarItem::Marmot` is included ONLY when `marmot_enabled` is true.
pub(super) fn build_sidebar_and_fast_pass(
    chosen_hubs: &HashSet<String>,
    marmot_enabled: bool,
) -> (Vec<SidebarItem>, Vec<SidebarItem>) {
    let mut ordered: Vec<SidebarItem> = vec![
        SidebarItem::Home,
        SidebarItem::Explore,
        SidebarItem::Notifications,
        SidebarItem::Messages,
    ];
    let mut fast_pass_seed: Vec<SidebarItem> = Vec::new();
    if marmot_enabled {
        ordered.push(SidebarItem::Marmot);
        if SidebarItem::Marmot.is_feature_enabled()
            && fast_pass_seed.len() < sidebar_store::DEFAULT_FAST_PASS_SLOTS
        {
            fast_pass_seed.push(SidebarItem::Marmot);
        }
    }
    for preset in FEATURE_HUB_PRESETS {
        if chosen_hubs.contains(preset.id) {
            for &item in preset.items {
                if item == SidebarItem::Marmot && !marmot_enabled {
                    continue;
                }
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
                    && fast_pass_seed.len() < sidebar_store::DEFAULT_FAST_PASS_SLOTS
                {
                    fast_pass_seed.push(item);
                }
            }
        }
    }
    for raw_id in sidebar_store::default_fast_pass_ids() {
        if fast_pass_seed.len() >= sidebar_store::DEFAULT_FAST_PASS_SLOTS {
            break;
        }
        if let Some(item) = SidebarItem::from_id(&raw_id)
            && (item != SidebarItem::Marmot || marmot_enabled)
            && item.is_feature_enabled()
            && !fast_pass_seed.contains(&item)
        {
            fast_pass_seed.push(item);
        }
    }
    (ordered, fast_pass_seed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn welcome_step_numbers_match_six_step_progress_bar() {
        assert_eq!(WelcomeStep::Auth.step_number(), 1);
        assert_eq!(WelcomeStep::Discovering.step_number(), 2);
        assert_eq!(WelcomeStep::WelcomeBack.step_number(), 2);
        assert_eq!(WelcomeStep::FundsKey.step_number(), 3);
        assert_eq!(WelcomeStep::FollowPacks.step_number(), 4);
        assert_eq!(WelcomeStep::FeatureHubs.step_number(), 5);
        assert_eq!(WelcomeStep::ControlsTour.step_number(), 6);
    }

    #[test]
    fn route_returning_user_fails_closed_when_funds_backup_verification_failed() {
        let info = OnboardingDiscovery {
            has_profile: true,
            funds_key_status: DiscoveryStatus::FetchFailed,
            ..OnboardingDiscovery::default()
        };
        assert_eq!(
            WelcomeStep::route_returning_user(&info),
            WelcomeStep::WelcomeBack
        );

        let follow_missing = OnboardingDiscovery {
            funds_key_status: DiscoveryStatus::Present,
            follow_count: 0,
            ..OnboardingDiscovery::default()
        };
        assert_eq!(
            WelcomeStep::route_returning_user(&follow_missing),
            WelcomeStep::FollowPacks
        );
    }

    #[test]
    fn funding_key_targets_label_formats_counts_cleanly() {
        assert_eq!(
            funding_key_targets_label(&[]),
            "Built-in self-custodial wallets"
        );
        assert_eq!(
            funding_key_targets_label(&[rail_ids::SPARK.to_string()]),
            "Recovers: Bitcoin (Spark Lightning)"
        );
        assert_eq!(
            funding_key_targets_label(&[
                rail_ids::SPARK.to_string(),
                rail_ids::CASHU_DIRECT.to_string(),
            ]),
            "Recovers: Bitcoin (Spark Lightning) & Bitcoin (Cashu)"
        );
        assert_eq!(
            funding_key_targets_label(&[
                rail_ids::SPARK.to_string(),
                rail_ids::CASHU_DIRECT.to_string(),
                rail_ids::BCH_ONCHAIN.to_string(),
            ]),
            "Recovers: Bitcoin (Spark Lightning), Bitcoin (Cashu), & Bitcoin Cash"
        );
    }

    #[test]
    fn build_sidebar_and_fast_pass_caps_fast_pass_and_keeps_core_first() {
        let chosen: HashSet<String> = ["social", "messaging", "games_sites", "media"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let (ordered_off, fast_pass_off) = build_sidebar_and_fast_pass(&chosen, false);
        assert_eq!(
            &ordered_off[..4],
            &[
                SidebarItem::Home,
                SidebarItem::Explore,
                SidebarItem::Notifications,
                SidebarItem::Messages
            ]
        );
        assert!(!ordered_off.contains(&SidebarItem::Marmot));
        assert!(!fast_pass_off.contains(&SidebarItem::Marmot));
        assert!(fast_pass_off.len() <= sidebar_store::DEFAULT_FAST_PASS_SLOTS);
        assert!(!fast_pass_off.contains(&SidebarItem::Home));
        assert!(!fast_pass_off.contains(&SidebarItem::Settings));

        let (ordered_on, _) = build_sidebar_and_fast_pass(&chosen, true);
        assert!(ordered_on.contains(&SidebarItem::Messages));
        assert!(ordered_on.contains(&SidebarItem::Marmot));
    }
}
